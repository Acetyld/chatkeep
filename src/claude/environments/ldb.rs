//! The LevelDB side: read a copy of the store, write one batch, read it back.

use anyhow::{Context, Result, anyhow, bail};
use rusty_leveldb::compressor::SnappyCompressor;
use rusty_leveldb::{CompressorId, DB, LdbIterator, Options, Status, StatusCode, WriteBatch};
use std::fs;
use std::path::Path;

use super::codec::Rows;

/// Chromium's settings: bytewise key order (the default here) and snappy blocks. Nothing is
/// ever created: a folder without a database is not a store.
fn options(paranoid: bool) -> Options {
    Options {
        create_if_missing: false,
        paranoid_checks: paranoid,
        compressor: SnappyCompressor::ID,
        ..Options::default()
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
    Ok(())
}

fn read_all(dir: &Path, paranoid: bool) -> Result<Rows> {
    let mut db = DB::open(dir, options(paranoid)).map_err(|err| status("open", err))?;
    let rows = rows_of(&mut db);
    db.close().map_err(|err| status("close", err))?;
    rows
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

pub(super) enum CommitError {
    /// Someone else has the database open. Nothing was written.
    Locked,
    Failed(anyhow::Error),
}

/// Write `puts` as one batch and close the database again.
pub(super) fn commit(store: &Path, puts: &Rows) -> Result<(), CommitError> {
    let mut db = DB::open(store, options(true)).map_err(|err| {
        if err.code == StatusCode::LockError {
            CommitError::Locked
        } else {
            CommitError::Failed(status("open", err))
        }
    })?;
    let mut batch = WriteBatch::default();
    for (key, value) in puts {
        batch.put(key, value);
    }
    let written = db
        .write(batch, true)
        .and_then(|()| db.close())
        .map_err(|err| CommitError::Failed(status("write", err)));
    drop(db);
    written?;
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
    let mut db = DB::open(store, options(true)).map_err(|err| status("reopen", err))?;
    let outcome = compare(&mut db, written, expected);
    let closed = db.close().map_err(|err| status("close", err));
    drop(db);
    outcome?;
    closed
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
