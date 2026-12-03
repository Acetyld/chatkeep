//! What chatkeep remembers about the lists the desktop app has left while it runs.
//!
//! The app may still hold a chat of a list it left (see `open`), and then writes its own copy
//! of the entry back. Two things tell such a chat apart: it had a running process after the
//! app left the list, or its entry was written after that moment. Neither can be read from
//! the files alone at every moment:
//!
//! - a process that has stopped leaves no trace until the app saves the entry, a few seconds
//!   later, so a chat that was seen running has to be remembered;
//! - chatkeep writes entries too, with the time of the entry they were copied from, which may
//!   be after the app left; those writes have to be told from the app's.
//!
//! Both are kept here, per list and per stay away of the app. Once the app quits, starts
//! again, or opens the list again, what is on record about that list no longer counts.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::engine::fsops::write_atomic;

pub(super) fn path(home: &Path) -> PathBuf {
    home.join("sync-held.json")
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct List {
    /// The second the app left this list, as its log has it.
    left: i64,
    /// The chats that had a running process since.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    seen: BTreeSet<String>,
    /// The entry files chatkeep wrote since, by name, with the time it gave each of them in
    /// milliseconds since 1970.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    wrote: BTreeMap<String, i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Record {
    /// The start of the app this is about, in seconds since 1970.
    started: i64,
    #[serde(default)]
    lists: BTreeMap<String, List>,
    /// What the file held when it was read, to save it only when something changed.
    #[serde(skip)]
    saved: Option<Box<Record>>,
}

/// The time of a file in milliseconds since 1970.
pub(super) fn millis(time: SystemTime) -> i64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .map(|since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

impl Record {
    /// What is on record about the app that started at `started`. A record of another start,
    /// or one that cannot be read, counts for nothing: the files' own times still tell most.
    pub fn load(home: &Path, started: i64) -> Self {
        let mut record = fs::read_to_string(path(home))
            .ok()
            .and_then(|raw| serde_json::from_str::<Record>(&raw).ok())
            .filter(|record| record.started == started)
            .unwrap_or_else(|| Record {
                started,
                ..Record::default()
            });
        record.saved = Some(Box::new(record.clone()));
        record
    }

    /// What is on record about `list` for the stay away that began at `left`.
    fn list(&self, list: &str, left: i64) -> Option<&List> {
        self.lists.get(list).filter(|known| known.left == left)
    }

    fn list_mut(&mut self, list: &str, left: i64) -> &mut List {
        let known = self.lists.entry(list.to_string()).or_default();
        if known.left != left {
            *known = List {
                left,
                ..List::default()
            };
        }
        known
    }

    /// Whether `chat` was seen with a running process since the app left `list` at `left`.
    pub fn seen(&self, list: &str, left: i64, chat: &str) -> bool {
        self.list(list, left)
            .is_some_and(|known| known.seen.contains(chat))
    }

    /// Whether the entry file `name` of `list` still has the time chatkeep gave it.
    pub fn ours(&self, list: &str, left: i64, name: &str, modified: SystemTime) -> bool {
        self.list(list, left)
            .and_then(|known| known.wrote.get(name))
            .is_some_and(|wrote| *wrote == millis(modified))
    }

    /// Remember the chats that run now, for a list the app left at `left`.
    pub fn note_seen(&mut self, list: &str, left: i64, running: &HashSet<String>) {
        if running.is_empty() {
            return;
        }
        self.list_mut(list, left)
            .seen
            .extend(running.iter().cloned());
    }

    /// Remember that chatkeep wrote the entry file `name` of `list` with the time `modified`.
    pub fn note_wrote(&mut self, list: &str, left: i64, name: &str, modified: SystemTime) {
        self.list_mut(list, left)
            .wrote
            .insert(name.to_string(), millis(modified));
    }

    /// Drop what is on record about lists the app has not left now, and save when anything
    /// changed. `left` says for a list the second the app left it, if it has.
    pub fn save(&mut self, home: &Path, left: impl Fn(&str) -> Option<i64>) -> anyhow::Result<()> {
        self.lists
            .retain(|list, known| left(list) == Some(known.left));
        let unchanged = self
            .saved
            .as_ref()
            .is_some_and(|saved| saved.started == self.started && saved.lists == self.lists);
        if unchanged {
            return Ok(());
        }
        let file = path(home);
        if self.lists.is_empty() {
            // Nothing to remember: no file is better than an empty one.
            if file.is_file() {
                fs::remove_file(&file)?;
            }
        } else {
            fs::create_dir_all(home)?;
            write_atomic(&file, serde_json::to_string_pretty(self)?.as_bytes())?;
        }
        let mut saved = self.clone();
        saved.saved = None;
        self.saved = Some(Box::new(saved));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn the_record_counts_for_one_start_of_the_app_and_one_stay_away() {
        let home = tempfile::tempdir().unwrap();
        let wrote = SystemTime::UNIX_EPOCH + Duration::from_millis(5_000_123);
        let left = |list: &str| (list == "acct/org").then_some(50);
        let mut record = Record::load(home.path(), 10);
        record.note_seen("acct/org", 50, &HashSet::from(["chat".to_string()]));
        record.note_wrote("acct/org", 50, "local_one.json", wrote);
        record.save(home.path(), left).unwrap();

        let again = Record::load(home.path(), 10);
        assert!(again.seen("acct/org", 50, "chat"));
        assert!(!again.seen("acct/org", 50, "other"));
        assert!(again.ours("acct/org", 50, "local_one.json", wrote));
        // The app saved the entry since: another time, so no longer chatkeep's write.
        assert!(!again.ours(
            "acct/org",
            50,
            "local_one.json",
            wrote + Duration::from_millis(1)
        ));
        // The app came back to the list and left it again: a new stay away.
        assert!(!again.seen("acct/org", 90, "chat"));
        // Another start of the app: nothing counts.
        assert!(!Record::load(home.path(), 11).seen("acct/org", 50, "chat"));

        // The app is back in the list: the record of it goes, and so does the empty file.
        let mut back = Record::load(home.path(), 10);
        back.save(home.path(), |_| None).unwrap();
        assert!(!path(home.path()).exists());
    }

    #[test]
    fn a_record_that_cannot_be_read_counts_for_nothing() {
        let home = tempfile::tempdir().unwrap();
        fs::write(path(home.path()), "{ not json").unwrap();
        let record = Record::load(home.path(), 10);
        assert!(!record.seen("acct/org", 50, "chat"));
    }
}
