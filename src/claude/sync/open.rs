//! Which organization the desktop app has open, read from the app's own log.
//!
//! The app holds the chat list and the task list of one organization at a time, and writes its
//! own copy back over any change to them. Its settings only name the account. Its log says
//! more: every time it loads an organization it writes
//!
//! ```text
//! 2026-12-02 17:22:29 [info] [LocalSessionManager] Initialization succeeded ... accountId=A, orgId=O, existingSessions=188
//! 2026-12-02 17:22:29 [info] Loaded 98 persisted sessions from .../claude-code-sessions/A/O (...)
//! 2026-12-02 17:22:29 [info] [CCDScheduledTasks] Initialized { accountId: 'A', orgId: 'O' }
//! ```
//!
//! and before a switch `[LocalSessionManager] Org changed from X to Y, reinitializing sessions`
//! and `[CCDScheduledTasks] Reset`. A log is only a trace, so it is believed only when all of
//! it fits; on any doubt the answer is "not known", and every list of the account waits as it
//! did before chatkeep read the log.

use regex::bytes::Regex;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use super::super::Layout;

/// The organization the app has open, of the account it is signed in with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Organization {
    pub id: String,
    /// The log also says the app loaded the task list of this organization, and of no other
    /// since.
    pub tasks: bool,
}

/// An account and one of its organizations, by their ids.
type Pair = (String, String);

/// One line of the log that says what the app holds.
#[derive(Debug, Clone, PartialEq, Eq)]
enum What {
    /// The app starts to load this account and organization. It first saves what it held.
    Loading(String, String),
    /// The app has read the chat list of this account and organization.
    Loaded(String, String),
    /// The app is about to let go of what it holds, or failed to load: nothing is sure.
    Unsettled,
    TasksReset,
    TasksLoaded(String, String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Event {
    /// Seconds since 1970.
    at: i64,
    what: What,
}

/// What one log file says, kept between two looks: the watcher looks every second, and a
/// log file is up to ten megabytes of which only the end is new.
#[derive(Debug, Clone, Default)]
struct Scan {
    /// How far the file is read: the end of its last whole line.
    read: u64,
    /// The start of the file, to notice that another file took its name.
    head: Vec<u8>,
    /// The time of the first line.
    first: Option<i64>,
    events: Vec<Event>,
}

static SCANS: LazyLock<Mutex<HashMap<PathBuf, Scan>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

const HEAD: usize = 64;
/// The app keeps a handful of older logs; more than this is not looked for.
const OLDER_LOGS: usize = 20;

static LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?m)^(\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}) \[[a-z]+\] (\[LocalSessionManager\] (?:Initialization succeeded|Org changed|loadSessions failed|Account logged out)|Loaded \d+ persisted sessions from |\[CCDScheduledTasks\] (?:Reset|Initialized))([^\n]*)",
    )
    .expect("the log line pattern is valid")
});
static STAMP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^(\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}) \[").expect("the time pattern is valid")
});
static SESSIONS_OF: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"accountId=([^,\s]+), orgId=([^,\s]+)").expect("the pattern is valid")
});
static FOLDER_OF: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"claude-code-sessions[/\\]([^/\\]+)[/\\]([^/\\\s]+)")
        .expect("the pattern is valid")
});
static TASKS_OF: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"accountId: '([^']+)', orgId: '([^']+)'").expect("the pattern is valid")
});

/// The log writes local time without a zone.
fn seconds(stamp: &[u8]) -> Option<i64> {
    use chrono::TimeZone;
    let text = std::str::from_utf8(stamp).ok()?;
    let naive = chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S").ok()?;
    chrono::Local
        .from_local_datetime(&naive)
        .earliest()
        .map(|at| at.timestamp())
}

fn pair(pattern: &regex::Regex, text: &str) -> Option<Pair> {
    let found = pattern.captures(text)?;
    Some((found[1].to_string(), found[2].to_string()))
}

/// The lines of `text` that say what the app holds, oldest first.
fn events(text: &[u8]) -> Vec<Event> {
    let mut found = Vec::new();
    for line in LINE.captures_iter(text) {
        let Some(at) = seconds(&line[1]) else {
            continue;
        };
        let kind = String::from_utf8_lossy(&line[2]);
        let rest = String::from_utf8_lossy(&line[3]);
        let what = if kind.ends_with("Initialization succeeded") {
            match pair(&SESSIONS_OF, &rest) {
                Some((account, organization)) => What::Loading(account, organization),
                None => What::Unsettled,
            }
        } else if kind.starts_with("Loaded ") {
            // The app has other lists too; only the chat list of the Code tab counts.
            match pair(&FOLDER_OF, &rest) {
                Some((account, organization)) => What::Loaded(account, organization),
                None => continue,
            }
        } else if kind.ends_with("Initialized") {
            match pair(&TASKS_OF, &rest) {
                Some((account, organization)) => What::TasksLoaded(account, organization),
                None => What::TasksReset,
            }
        } else if kind.ends_with("Reset") {
            What::TasksReset
        } else {
            What::Unsettled
        };
        found.push(Event { at, what });
    }
    found
}

/// What `path` says, reading only what was added since the last look.
fn scan(path: &Path) -> Option<Scan> {
    let mut file = fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let mut head = vec![0u8; HEAD.min(usize::try_from(len).ok()?)];
    file.read_exact(&mut head).ok()?;
    let mut scans = SCANS.lock().ok()?;
    let known = scans
        .get(path)
        .filter(|known| known.read <= len && head.starts_with(&known.head))
        .cloned();
    let mut scan = known.unwrap_or_default();
    if scan.head.len() < head.len() {
        scan.head = head;
    }
    file.seek(SeekFrom::Start(scan.read)).ok()?;
    let mut added = Vec::new();
    file.read_to_end(&mut added).ok()?;
    // A line the app is still writing is read at the next look.
    let whole = added
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |at| at + 1);
    let added = &added[..whole];
    if scan.first.is_none() {
        scan.first = STAMP.captures(added).and_then(|found| seconds(&found[1]));
    }
    scan.events.extend(events(added));
    scan.read += whole as u64;
    scans.insert(path.to_path_buf(), scan.clone());
    Some(scan)
}

/// The log files, newest first: `main.log`, then `main1.log` and up.
fn files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let newest = dir.join("main.log");
    if newest.is_file() {
        found.push(newest);
    }
    for number in 1..=OLDER_LOGS {
        let older = dir.join(format!("main{number}.log"));
        if !older.is_file() {
            break;
        }
        found.push(older);
    }
    found
}

/// Whether `events`, the newest part of the log, already settle both answers: what came
/// before the last time the app started to load, or let go of, its lists changes nothing.
fn settled(events: &[Event]) -> bool {
    let chats = events
        .iter()
        .any(|event| matches!(event.what, What::Loading(..) | What::Unsettled));
    let tasks = events
        .iter()
        .any(|event| matches!(event.what, What::TasksReset | What::TasksLoaded(..)));
    chats && tasks
}

/// What the app holds after `events`, oldest first: the account and organization of its chat
/// list, and of its task list.
fn held(events: &[Event]) -> (Option<Pair>, Option<Pair>) {
    let mut loading: Option<Pair> = None;
    let mut chats = None;
    let mut tasks = None;
    for event in events {
        match &event.what {
            What::Loading(account, organization) => {
                loading = Some((account.clone(), organization.clone()));
                chats = None;
            }
            What::Loaded(account, organization) => {
                let same = loading
                    .as_ref()
                    .is_some_and(|(a, o)| a == account && o == organization);
                if same {
                    chats = loading.clone();
                } else {
                    loading = None;
                    chats = None;
                }
            }
            What::Unsettled => {
                loading = None;
                chats = None;
            }
            What::TasksReset => tasks = None,
            What::TasksLoaded(account, organization) => {
                tasks = Some((account.clone(), organization.clone()));
            }
        }
    }
    (chats, tasks)
}

/// When the running app started, in seconds since 1970, from the note it keeps in its
/// settings while it runs. None when that note is not of a process in `app_pids`: then the
/// app that runs is not the one the note is about, and nothing is known.
fn started(layout: &Layout, app_pids: &[u32]) -> Option<i64> {
    let file = layout.desktop_dir.as_ref()?.join("config.json");
    let json: Value = serde_json::from_str(&fs::read_to_string(file).ok()?).ok()?;
    let instance = json.get("updaterRunningInstance")?;
    let pid = u32::try_from(instance.get("pid")?.as_u64()?).ok()?;
    if !app_pids.contains(&pid) {
        return None;
    }
    Some(instance.get("launchedEpochMs")?.as_i64()? / 1000)
}

/// The organization of `signed_in` the app has open, or None when its log does not say so
/// beyond doubt: no log, no line since the app started, a load that has not finished, a
/// switch that is under way, or another account than the one its settings name.
pub(super) fn organization(
    layout: &Layout,
    signed_in: &str,
    app_pids: &[u32],
) -> Option<Organization> {
    let since = started(layout, app_pids)?;
    let dir = layout.desktop_logs_dir.as_ref()?;
    // Newest file first, and only as far back as needed: the answer is in the last lines.
    let mut parts: Vec<Vec<Event>> = Vec::new();
    for file in files(dir) {
        // A log that is there and cannot be read may hold the line that matters.
        let scan = scan(&file)?;
        let fresh: Vec<Event> = scan
            .events
            .into_iter()
            .filter(|event| event.at >= since)
            .collect();
        let found = settled(&fresh);
        parts.push(fresh);
        // A file that begins before the app started ends the search: older files are older.
        if found || scan.first.is_some_and(|first| first < since) {
            break;
        }
    }
    let events: Vec<Event> = parts.into_iter().rev().flatten().collect();
    let (chats, tasks) = held(&events);
    let (account, id) = chats?;
    if account != signed_in {
        return None;
    }
    let tasks = tasks.is_some_and(|(a, o)| a == account && o == id);
    Some(Organization { id, tasks })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(lines: &[&str]) -> Vec<u8> {
        lines
            .iter()
            .map(|line| format!("2026-12-02 10:00:00 [info] {line}\n"))
            .collect::<String>()
            .into_bytes()
    }

    fn pair(account: &str, organization: &str) -> Option<Pair> {
        Some((account.to_string(), organization.to_string()))
    }

    #[test]
    fn a_finished_load_names_the_organization() {
        // The lines as the app writes them, dash and all.
        let text = log(&[
            "[LocalSessionManager] Initialization succeeded \u{2014} accountId=acct, orgId=org-a, existingSessions=0",
            "Loaded 0 persisted sessions from /Users/x/Library/Application Support/Claude/local-agent-mode-sessions/acct/org-a",
            "[ScheduledTasks] Initialized { accountId: 'acct', orgId: 'org-a' }",
            "[CCDScheduledTasks] Initialized { accountId: 'acct', orgId: 'org-a' }",
            "Loaded 94 persisted sessions from /Users/x/Library/Application Support/Claude/claude-code-sessions/acct/org-a (91 archived deferred, 91 of them unopened; hint used)",
        ]);
        assert_eq!(
            held(&events(&text)),
            (pair("acct", "org-a"), pair("acct", "org-a"))
        );
    }

    #[test]
    fn a_windows_path_names_the_organization_too() {
        let text = log(&[
            "[LocalSessionManager] Initialization succeeded \u{2014} accountId=acct, orgId=org-a, existingSessions=0",
            r"Loaded 3 persisted sessions from C:\Users\x\AppData\Roaming\Claude\claude-code-sessions\acct\org-a",
        ]);
        assert_eq!(held(&events(&text)).0, pair("acct", "org-a"));
    }

    #[test]
    fn a_load_that_has_not_finished_names_nothing() {
        let loading = "[LocalSessionManager] Initialization succeeded \u{2014} accountId=acct, orgId=org-b, existingSessions=4";
        let loaded = "Loaded 4 persisted sessions from /x/claude-code-sessions/acct/org-a";
        // The app said it loads org-b; the list of org-a it read before that says nothing now.
        assert_eq!(held(&events(&log(&[loaded, loading]))).0, None);
        // A list of another organization than the one it said it loads fits nothing.
        assert_eq!(held(&events(&log(&[loading, loaded]))).0, None);
    }

    #[test]
    fn a_switch_under_way_names_nothing_until_the_new_list_is_read() {
        let mut lines = vec![
            "[LocalSessionManager] Initialization succeeded \u{2014} accountId=acct, orgId=org-a, existingSessions=0",
            "Loaded 4 persisted sessions from /x/claude-code-sessions/acct/org-a",
            "[CCDScheduledTasks] Initialized { accountId: 'acct', orgId: 'org-a' }",
            "[LocalSessionManager] Org changed from org-a to org-b, reinitializing sessions",
            "[CCDScheduledTasks] Reset",
        ];
        assert_eq!(held(&events(&log(&lines))), (None, None));
        lines.extend([
            "[LocalSessionManager] Initialization succeeded \u{2014} accountId=acct, orgId=org-b, existingSessions=4",
            "[CCDScheduledTasks] Initialized { accountId: 'acct', orgId: 'org-b' }",
            "Loaded 2 persisted sessions from /x/claude-code-sessions/acct/org-b",
        ]);
        assert_eq!(
            held(&events(&log(&lines))),
            (pair("acct", "org-b"), pair("acct", "org-b"))
        );
    }

    #[test]
    fn signing_out_and_a_failed_load_name_nothing() {
        let loaded = [
            "[LocalSessionManager] Initialization succeeded \u{2014} accountId=acct, orgId=org-a, existingSessions=0",
            "Loaded 4 persisted sessions from /x/claude-code-sessions/acct/org-a",
        ];
        for line in [
            "[LocalSessionManager] Account logged out, marking for re-init on next login",
            "[LocalSessionManager] loadSessions failed during session reload",
        ] {
            let text = log(&[loaded[0], loaded[1], line]);
            assert_eq!(held(&events(&text)).0, None, "{line}");
        }
    }

    #[test]
    fn a_growing_file_is_read_on_from_where_the_last_look_ended() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("main.log");
        let first = log(&[
            "[LocalSessionManager] Initialization succeeded \u{2014} accountId=acct, orgId=org-a, existingSessions=0",
        ]);
        fs::write(&path, &first).unwrap();
        assert_eq!(scan(&path).unwrap().events.len(), 1);
        // Half a line more: it counts once it is whole.
        let mut grown = first.clone();
        grown
            .extend(b"2026-12-02 10:00:01 [info] Loaded 4 persisted sessions from /x/claude-code-");
        fs::write(&path, &grown).unwrap();
        assert_eq!(scan(&path).unwrap().events.len(), 1);
        grown.extend(b"sessions/acct/org-a\n");
        fs::write(&path, &grown).unwrap();
        let whole = scan(&path).unwrap();
        assert_eq!(held(&whole.events).0, pair("acct", "org-a"));
        // Another file under the same name is read from its start.
        fs::write(&path, log(&["[CCDScheduledTasks] Reset"])).unwrap();
        let replaced = scan(&path).unwrap();
        assert_eq!(replaced.events.len(), 1);
        assert_eq!(replaced.events[0].what, What::TasksReset);
    }
}
