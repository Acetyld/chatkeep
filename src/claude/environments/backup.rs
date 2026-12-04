//! Copies of the store and its mirror file, taken before a write and put back when the
//! write cannot be trusted.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

use super::{Paths, ldb};
use crate::engine::fsops;

/// How many backups stay; older ones go when a new one is made.
pub(super) const KEEP: usize = 10;

const STORE: &str = "leveldb";
const MIRROR: &str = "ccd-session-presets.json";
/// Written last. A folder without it is a copy that was cut short and is never restored.
const MANIFEST: &str = "backup.json";

/// Copy the store and the mirror file into a new folder under `root` and return it.
pub(super) fn create(root: &Path, paths: &Paths) -> Result<PathBuf> {
    fs::create_dir_all(root).with_context(|| format!("failed to create {}", root.display()))?;
    let dir = new_dir(root)?;
    ldb::copy_store(&paths.store, &dir.join(STORE))?;
    let has_mirror = fsops::exists(&paths.mirror);
    if has_mirror {
        fs::copy(&paths.mirror, dir.join(MIRROR))
            .with_context(|| format!("failed to copy {}", paths.mirror.display()))?;
    }
    // Whether there was a mirror file is recorded, so a restore can take away one that the
    // write created.
    let manifest = json!({"mirror": has_mirror});
    fsops::write_atomic(&dir.join(MANIFEST), manifest.to_string().as_bytes())?;
    Ok(dir)
}

/// A folder named after the current time. Names sort by age, and two backups in the same
/// millisecond must not share one, so a taken name waits for the next millisecond.
fn new_dir(root: &Path) -> Result<PathBuf> {
    for _ in 0..1000 {
        let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%.3fZ");
        let dir = root.join(stamp.to_string());
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            Err(err) => {
                return Err(err).with_context(|| format!("failed to create {}", dir.display()));
            }
        }
    }
    bail!("no free backup folder name under {}", root.display())
}

/// Backup folders, oldest first.
fn all(root: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(root)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    found
}

/// The newest complete backup.
pub(super) fn newest(root: &Path) -> Option<PathBuf> {
    all(root)
        .into_iter()
        .rev()
        .find(|dir| dir.join(MANIFEST).is_file())
}

/// Remove all but the newest [`KEEP`] backups. A backup that cannot be removed stays: that
/// costs disk space, never data.
pub(super) fn prune(root: &Path) {
    let found = all(root);
    let excess = found.len().saturating_sub(KEEP);
    for dir in &found[..excess] {
        fs::remove_dir_all(dir).ok();
    }
}

/// What names a backup: the name of its folder, the moment it was taken.
pub(super) fn id(backup: &Path) -> String {
    backup
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// When a backup was taken, from the name of its folder.
pub(super) fn taken_at(backup: &Path) -> Option<chrono::DateTime<chrono::Utc>> {
    let name = backup.file_name()?.to_str()?;
    chrono::NaiveDateTime::parse_from_str(name, "%Y%m%dT%H%M%S%.3fZ")
        .ok()
        .map(|at| at.and_utc())
}

/// The start of the name of the folder a restore builds the old store in, next to the live
/// one, and of the folder it moves the live one to until the old one is checked.
const STAGED: &str = "leveldb.chatkeep-restore-";
const REPLACED: &str = "leveldb.chatkeep-replaced-";

/// The folders a restore left next to the store whose names start with `prefix`.
fn leftovers(parent: &Path, prefix: &str) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(parent)
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().starts_with(prefix))
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    found
}

/// A restore swaps two folders, and chatkeep can be stopped between the two moves: the live
/// store is then gone, and the one that was there sits next to it under another name. This
/// puts it back under its own name, and says so. Nothing happens while a store is in place.
pub(super) fn mend(store: &Path) {
    let Some(parent) = store.parent() else {
        return;
    };
    if fsops::exists(store) {
        return;
    }
    // Had the app started since, it would have made a new store. So nobody uses this folder.
    let moved_aside = leftovers(parent, REPLACED)
        .into_iter()
        .filter(|dir| dir.join("CURRENT").is_file())
        .max_by_key(|dir| fs::metadata(dir).and_then(|meta| meta.modified()).ok());
    let Some(aside) = moved_aside else {
        return;
    };
    match fs::rename(&aside, store) {
        Ok(()) => crate::ui::warn(
            "chatkeep was stopped while it put a backup of the Claude app's storage back; the storage that was there is in place again",
        ),
        Err(err) => crate::ui::warn(&format!(
            "chatkeep was stopped while it put a backup of the Claude app's storage back, and the storage that was there could not be moved back ({err}); with the Claude app quit, rename {} to {}",
            aside.display(),
            store.display()
        )),
    }
}

/// Why a backup was not put back, and whether the store is still what it was before.
#[derive(Debug)]
pub(super) struct Unrestored {
    pub reason: anyhow::Error,
    pub intact: bool,
}

/// Put the store and the mirror file back as `backup` holds them.
///
/// The old store is built next to the live one and read before anything moves. Then the two
/// folders swap by rename, the store is read again in its place, and only when it holds what
/// the backup holds does the folder that was there go. Until then every failure moves that
/// folder back.
pub(super) fn restore(backup: &Path, paths: &Paths) -> Result<(), Unrestored> {
    let untouched = |reason: anyhow::Error| Unrestored {
        reason,
        intact: true,
    };
    let manifest: Value = fs::read(backup.join(MANIFEST))
        .with_context(|| format!("{} is not a complete backup", backup.display()))
        .and_then(|bytes| {
            serde_json::from_slice(&bytes)
                .with_context(|| format!("{} has an unreadable manifest", backup.display()))
        })
        .map_err(untouched)?;
    let mirror = if manifest.get("mirror").and_then(Value::as_bool) == Some(true) {
        Some(
            fs::read(backup.join(MIRROR))
                .with_context(|| format!("{} misses the mirror file", backup.display()))
                .map_err(untouched)?,
        )
    } else {
        None
    };
    let parent = paths
        .store
        .parent()
        .context("the store has no parent folder")
        .map_err(untouched)?;
    // What an earlier restore that was cut short left behind. A store is in place, so a
    // folder that was moved aside then is no longer the one in use.
    for old in leftovers(parent, STAGED)
        .into_iter()
        .chain(leftovers(parent, REPLACED))
    {
        fsops::remove_path(&old).map_err(untouched)?;
    }
    let staged = parent.join(format!("{STAGED}{}", std::process::id()));
    let replaced = parent.join(format!("{REPLACED}{}", std::process::id()));
    let staging = ldb::copy_store(&backup.join(STORE), &staged)
        .and_then(|()| ldb::snapshot_rows(&staged))
        .context("the backup cannot be read");
    let expected = match staging {
        Ok(rows) => rows,
        Err(err) => {
            fsops::remove_path(&staged).ok();
            return Err(untouched(err));
        }
    };
    let had_store = fsops::exists(&paths.store);
    if had_store && let Err(err) = fs::rename(&paths.store, &replaced) {
        fsops::remove_path(&staged).ok();
        return Err(untouched(anyhow::Error::new(err).context(format!(
            "failed to move {} aside",
            paths.store.display()
        ))));
    }
    // From here on the folder that was there comes back on every failure.
    let back = |reason: anyhow::Error| {
        let undone = fsops::remove_path(&paths.store)
            .and_then(|()| {
                if had_store {
                    fs::rename(&replaced, &paths.store)?;
                }
                Ok(())
            })
            .is_ok();
        fsops::remove_path(&staged).ok();
        Unrestored {
            reason,
            intact: undone,
        }
    };
    if let Err(err) = fs::rename(&staged, &paths.store) {
        return Err(back(
            anyhow::Error::new(err).context(format!("failed to restore {}", paths.store.display())),
        ));
    }
    match ldb::snapshot_rows(&paths.store) {
        Ok(found) if found == expected => {}
        Ok(_) => {
            return Err(back(anyhow::anyhow!(
                "the store does not hold what the backup holds once it is in place"
            )));
        }
        Err(err) => {
            return Err(back(
                err.context("the store cannot be read once it is in place"),
            ));
        }
    }
    // Only now the folder that was there goes. One that cannot be removed costs disk space
    // and is taken away by the next restore.
    fsops::remove_path(&replaced).ok();

    let mirrored = match mirror {
        Some(bytes) => super::write_mirror(&paths.mirror, &bytes),
        None => fsops::remove_path(&paths.mirror),
    };
    mirrored.map_err(|reason| Unrestored {
        reason: reason.context("the store is back, the file that mirrors it is not"),
        intact: false,
    })
}
