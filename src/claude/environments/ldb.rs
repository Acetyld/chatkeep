//! The LevelDB side: read a copy of the store, write one batch, read it back.

use anyhow::{Context, Result, anyhow, bail};
use rusty_leveldb::compressor::SnappyCompressor;
use rusty_leveldb::infolog::Logger;
use rusty_leveldb::{CompressorId, DB, LdbIterator, Options, Status, StatusCode, WriteBatch};
use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::rc::Rc;
use std::sync::Once;

use super::codec::Rows;
use super::lock;

/// Chromium's settings: bytewise key order (the default here) and snappy blocks. Nothing is
/// ever created: a folder without a database is not a store.
///
/// The library would move the store's `LOG` file to `LOG.old` and start a new one each time
/// it opens the folder, even when the open is then refused. Those two files are the app's
/// own record of what its database did, so the library gets a log that goes nowhere and
/// they stay as the app left them.
fn options(paranoid: bool) -> Options {
    Options {
        create_if_missing: false,
        paranoid_checks: paranoid,
        compressor: SnappyCompressor::ID,
        log: Some(Rc::new(RefCell::new(Logger(Box::new(std::io::sink()))))),
        ..Options::default()
    }
}

thread_local! {
    /// How many guarded calls into the library this thread is in.
    static GUARDED: Cell<usize> = const { Cell::new(0) };
}

/// Run `work`, which calls into the database library, and turn a panic in it into an error.
/// The library panics on a table file that is damaged or was copied while the app wrote it,
/// and such a file must never end the program: the caller reads again later, or puts its
/// backup back. The panic's own message is kept out of the terminal, as the error says it.
fn guarded<T>(action: &str, work: impl FnOnce() -> Result<T>) -> Result<T> {
    static QUIET: Once = Once::new();
    QUIET.call_once(|| {
        let shown = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if GUARDED.with(Cell::get) == 0 {
                shown(info);
            }
        }));
    });
    GUARDED.with(|depth| depth.set(depth.get() + 1));
    let outcome = panic::catch_unwind(AssertUnwindSafe(work));
    GUARDED.with(|depth| depth.set(depth.get() - 1));
    match outcome {
        Ok(result) => result,
        Err(payload) => {
            let why = payload
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| payload.downcast_ref::<&str>().copied())
                .unwrap_or("no reason given");
            Err(anyhow!(
                "{action}: a file of the database is damaged or half written ({why})"
            ))
        }
    }
}

fn status(action: &str, status: Status) -> anyhow::Error {
    anyhow!("{action}: {status}")
}

/// Every row of the store, read from a copy in a temp folder. Opening a LevelDB folder
/// rewrites files in it and takes its lock, so the live folder is never opened to read: the
/// app may be running.
pub(super) fn snapshot_rows(store: &Path) -> Result<Rows> {
    // The app can drop a file between the listing and the copy; a second look settles it.
    let mut last = None;
    for _ in 0..3 {
        let temp = tempfile::tempdir().context("failed to create a temp folder")?;
        let copy = temp.path().join("leveldb");
        match copy_store(store, &copy).and_then(|()| read_all(&copy, false)) {
            Ok(rows) => return Ok(rows),
            Err(err) => last = Some(err),
        }
    }
    Err(last
        .unwrap_or_else(|| anyhow!("no attempt was made"))
        .context("the page storage could not be read from a copy"))
}

/// Copy the files of a LevelDB folder. The `LOCK` file is made new and empty instead of
/// copied: it has no content, and the live one belongs to whoever holds it.
pub(super) fn copy_store(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to).with_context(|| format!("failed to create {}", to.display()))?;
    for entry in fs::read_dir(from).with_context(|| format!("failed to read {}", from.display()))? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let dest = to.join(entry.file_name());
        if entry.file_name() == "LOCK" {
            fs::File::create(&dest)
                .with_context(|| format!("failed to create {}", dest.display()))?;
            continue;
        }
        fs::copy(entry.path(), &dest)
            .with_context(|| format!("failed to copy {}", entry.path().display()))?;
    }
    keep_private(to, &BTreeSet::new())
}

/// The names of the files in a folder.
fn file_names(dir: &Path) -> Result<BTreeSet<OsString>> {
    let mut names = BTreeSet::new();
    for entry in fs::read_dir(dir).with_context(|| format!("failed to read {}", dir.display()))? {
        names.insert(entry?.file_name());
    }
    Ok(names)
}

/// Give the folder and every file in it that is not in `already` the modes the app gives
/// its own: the folder for its owner only, the files readable and writable by the owner
/// only. The store holds folder paths and whatever else the page keeps.
fn keep_private(dir: &Path, already: &BTreeSet<OsString>) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path, mode: u32| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode))
                .with_context(|| format!("failed to set the mode of {}", path.display()))
        };
        if already.is_empty() {
            mode(dir, 0o700)?;
        }
        for name in file_names(dir)? {
            let path = dir.join(&name);
            if !already.contains(&name) && path.is_file() {
                mode(&path, 0o600)?;
            }
        }
    }
    #[cfg(not(unix))]
    let _ = (dir, already);
    Ok(())
}

fn read_all(dir: &Path, paranoid: bool) -> Result<Rows> {
    guarded("read", || {
        let mut db = DB::open(dir, options(paranoid)).map_err(|err| status("open", err))?;
        let rows = rows_of(&mut db);
        db.close().map_err(|err| status("close", err))?;
        rows
    })
}

fn rows_of(db: &mut DB) -> Result<Rows> {
    let mut iter = db.new_iter().map_err(|err| status("iterate", err))?;
    let mut rows = Rows::new();
    let (mut key, mut value) = (Vec::new(), Vec::new());
    while iter.advance() {
        if !iter.current(&mut key, &mut value) {
            bail!("the database iterator stopped on a row it could not read");
        }
        rows.insert(key.clone(), value.clone());
    }
    Ok(rows)
}

#[derive(Debug)]
pub(super) enum CommitError {
    /// Someone else has the database open. Nothing was written.
    Locked,
    Failed(anyhow::Error),
}

/// Write `puts` as one batch and close the database again.
pub(super) fn commit(store: &Path, puts: &Rows) -> Result<(), CommitError> {
    // Asked again right before the folder is opened: the app may have started since the
    // first look, and the library's own lock does not see the app's on every system.
    if lock::CAN_PROBE {
        match lock::probe(&store.join("LOCK")) {
            Ok(lock::Holder::Free) => {}
            Ok(lock::Holder::Held(_)) => return Err(CommitError::Locked),
            Err(err) => {
                return Err(CommitError::Failed(
                    anyhow!(err).context("the store's lock could not be queried"),
                ));
            }
        }
    }
    let before = file_names(store).map_err(CommitError::Failed)?;
    let mut locked = false;
    let written = guarded("write", || {
        let mut db = match DB::open(store, options(true)) {
            Ok(db) => db,
            Err(err) if err.code == StatusCode::LockError => {
                locked = true;
                return Ok(());
            }
            Err(err) => return Err(status("open", err)),
        };
        let mut batch = WriteBatch::default();
        for (key, value) in puts {
            batch.put(key, value);
        }
        let written = db
            .write(batch, true)
            .and_then(|()| db.close())
            .map_err(|err| status("write", err));
        drop(db);
        written
    });
    if locked {
        return Err(CommitError::Locked);
    }
    written.map_err(CommitError::Failed)?;
    keep_private(store, &before).map_err(CommitError::Failed)?;
    sync_files(store).map_err(CommitError::Failed)
}

/// The library hands its log to the operating system but does not wait for the disk. Do that
/// here, so the batch survives a power cut before the app next starts.
fn sync_files(store: &Path) -> Result<()> {
    for entry in fs::read_dir(store)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            fs::File::open(entry.path())?.sync_all()?;
        }
    }
    // A folder cannot be opened as a file on Windows; there the files above are all there is.
    #[cfg(unix)]
    fs::File::open(store)?.sync_all()?;
    Ok(())
}

/// Open the store again and compare it with what it must hold now: each written value byte
/// for byte, then every row of the database.
pub(super) fn verify(store: &Path, written: &Rows, expected: &Rows) -> Result<()> {
    let before = file_names(store)?;
    guarded("check", || {
        let mut db = DB::open(store, options(true)).map_err(|err| status("reopen", err))?;
        let outcome = compare(&mut db, written, expected);
        let closed = db.close().map_err(|err| status("close", err));
        drop(db);
        outcome?;
        closed
    })?;
    keep_private(store, &before)
}

fn compare(db: &mut DB, written: &Rows, expected: &Rows) -> Result<()> {
    for (key, value) in written {
        if db.get(key).as_ref() != Some(value) {
            bail!("a written value does not read back as it was written");
        }
    }
    let found = rows_of(db)?;
    if found.len() != expected.len() {
        bail!(
            "the database holds {} rows after the write, {} were expected",
            found.len(),
            expected.len()
        );
    }
    if found != *expected {
        bail!("a row that was not written reads back differently after the write");
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::PermissionsExt;

    /// A small database with the two files the app keeps its own record in.
    fn store() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let mut db = DB::open(
            dir.path(),
            Options {
                create_if_missing: true,
                write_buffer_size: 4096,
                compressor: SnappyCompressor::ID,
                ..Options::default()
            },
        )
        .unwrap();
        // Large enough to leave the write buffer, so the database has a table file.
        db.put(b"filler", "lorem ipsum ".repeat(2000).as_bytes())
            .unwrap();
        db.put(b"key", b"value").unwrap();
        db.flush().unwrap();
        db.close().unwrap();
        drop(db);
        fs::write(dir.path().join("LOG"), "the app's log").unwrap();
        fs::write(dir.path().join("LOG.old"), "the app's older log").unwrap();
        for name in file_names(dir.path()).unwrap() {
            let mode = fs::Permissions::from_mode(0o600);
            fs::set_permissions(dir.path().join(name), mode).unwrap();
        }
        dir
    }

    fn files(dir: &Path) -> Vec<(OsString, Vec<u8>)> {
        file_names(dir)
            .unwrap()
            .into_iter()
            .map(|name| {
                let bytes = fs::read(dir.join(&name)).unwrap();
                (name, bytes)
            })
            .collect()
    }

    fn one_put() -> Rows {
        Rows::from([(b"other".to_vec(), b"written".to_vec())])
    }

    #[test]
    fn a_refused_open_leaves_every_file_as_it_was() {
        let dir = store();
        // Another open file holds the lock, as a second program with the folder open does.
        let holder = fs::File::options()
            .read(true)
            .write(true)
            .open(dir.path().join("LOCK"))
            .unwrap();
        // SAFETY: the descriptor is open for the whole call.
        let held = unsafe { libc::flock(holder.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        assert_eq!(held, 0, "{}", std::io::Error::last_os_error());
        let before = files(dir.path());
        assert!(matches!(
            commit(dir.path(), &one_put()),
            Err(CommitError::Locked)
        ));
        assert!(files(dir.path()) == before, "a refused open changed files");
    }

    #[test]
    fn a_write_keeps_the_logs_of_the_app_and_makes_private_files() {
        let dir = store();
        commit(dir.path(), &one_put()).unwrap();
        let mut all = snapshot_rows(dir.path()).unwrap();
        assert_eq!(all.len(), 3);
        all.extend(one_put());
        verify(dir.path(), &one_put(), &all).unwrap();
        let read = |name: &str| fs::read_to_string(dir.path().join(name)).unwrap();
        assert_eq!(read("LOG"), "the app's log");
        assert_eq!(read("LOG.old"), "the app's older log");
        for name in file_names(dir.path()).unwrap() {
            let mode = fs::metadata(dir.path().join(&name)).unwrap().permissions();
            assert_eq!(mode.mode() & 0o777, 0o600, "{name:?}");
        }
    }

    #[test]
    fn a_damaged_table_file_is_an_error_and_never_a_panic() {
        let dir = store();
        let table = file_names(dir.path())
            .unwrap()
            .into_iter()
            .find(|name| name.to_string_lossy().ends_with(".ldb"))
            .expect("the database has a table file");
        let path = dir.path().join(table);
        let whole = fs::read(&path).unwrap();
        for keep in [1, 7, whole.len() / 2, whole.len() - 8] {
            fs::write(&path, &whole[..keep]).unwrap();
            let read = snapshot_rows(dir.path());
            assert!(read.is_err(), "{keep} bytes of {} read fine", whole.len());
        }
    }
}
