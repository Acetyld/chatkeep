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

/// Put the store and the mirror file back as `backup` holds them.
pub(super) fn restore(backup: &Path, paths: &Paths) -> Result<()> {
    let manifest: Value = serde_json::from_slice(
        &fs::read(backup.join(MANIFEST))
            .with_context(|| format!("{} is not a complete backup", backup.display()))?,
    )
    .with_context(|| format!("{} has an unreadable manifest", backup.display()))?;

    // Build the old store next to the live one, then swap by rename: the live folder is
    // complete at every moment, either as it was or as the backup has it.
    let parent = paths
        .store
        .parent()
        .context("the store has no parent folder")?;
    let staged = parent.join(format!("leveldb.chatkeep-restore-{}", std::process::id()));
    let replaced = parent.join(format!("leveldb.chatkeep-replaced-{}", std::process::id()));
    fsops::remove_path(&staged)?;
    fsops::remove_path(&replaced)?;
    ldb::copy_store(&backup.join(STORE), &staged)?;
    if fsops::exists(&paths.store) {
        fs::rename(&paths.store, &replaced)
            .with_context(|| format!("failed to move {} aside", paths.store.display()))?;
    }
    if let Err(err) = fs::rename(&staged, &paths.store) {
        // Put the folder back that was there, so a failed restore loses nothing.
        fs::rename(&replaced, &paths.store).ok();
        fsops::remove_path(&staged).ok();
        return Err(err).with_context(|| format!("failed to restore {}", paths.store.display()));
    }
    fsops::remove_path(&replaced)?;

    if manifest.get("mirror").and_then(Value::as_bool) == Some(true) {
        let bytes = fs::read(backup.join(MIRROR))
            .with_context(|| format!("{} misses the mirror file", backup.display()))?;
        super::write_mirror(&paths.mirror, &bytes)?;
    } else {
        fsops::remove_path(&paths.mirror)?;
    }
    Ok(())
}
