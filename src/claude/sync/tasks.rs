//! Scheduled tasks of the desktop app, synced next to the chat lists.
//!
//! Each account keeps its tasks in `scheduled-tasks.json` beside its chat list. A task is the
//! schedule and where it runs; what it does is a file in `~/.claude/scheduled-tasks`, which
//! belongs to no account. So syncing a task means listing it for the other accounts too.
//!
//! A task counts as a chat with the key `task:ID` everywhere else in the sync: the same
//! record of what each account listed, the same decisions when one account deleted it.

use anyhow::{Context, Result};
use chrono::{DateTime, FixedOffset, SecondsFormat, Utc};
use regex::Regex;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::SystemTime;

use super::{Action, Kind, Profile, Step, differing};
use crate::engine::fsops::write_atomic;
use crate::engine::journal::Journal;

pub const FILE: &str = "scheduled-tasks.json";
const LIST: &str = "scheduledTasks";
const PREFIX: &str = "task:";

/// When the app opens a list, it starts one run a task missed in the last week. It looks for
/// one after the newest of the task's last scheduled run, its creation and this floor.
const FLOOR: &str = "missedRunScanFloor";
/// What belongs to one account: the chat a task reports to, and the floor of its missed runs.
/// A copy for another account gets the time of the copy as its floor, so the app there does
/// not run it at once for a time it was not listed yet.
const ACCOUNT_BOUND: [&str; 2] = ["notifySessionId", FLOOR];
/// When a task last ran. The newest time wins for every account, so a task that ran under
/// one account is not seen as missed by the next one.
const RUN_STATE: [&str; 2] = ["lastRunAt", "lastScheduledFor"];
/// The permission modes the app takes.
const PERMISSION_MODES: [&str; 6] = [
    "default",
    "acceptEdits",
    "plan",
    "bypassPermissions",
    "dontAsk",
    "auto",
];

/// A time as the app writes and reads it, e.g. `2026-11-27T11:09:30.230Z`.
fn time(value: &Value) -> Option<DateTime<FixedOffset>> {
    static SHAPE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?Z$").expect("a valid pattern")
    });
    let text = value.as_str()?;
    if !SHAPE.is_match(text) {
        return None;
    }
    DateTime::parse_from_rfc3339(text).ok()
}

/// The field of `task` the app would not take, if any. The app reads a list strictly: it
/// leaves out a task whose id it does not take, and any other wrong field empties the whole
/// list for it, which its next write saves. So such a task is never written to a list.
fn rejected(task: &Value) -> Option<&'static str> {
    let id = task.get("id").and_then(Value::as_str).unwrap_or_default();
    let plain =
        |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_-".contains(&byte);
    if id.is_empty() || !id.bytes().all(plain) {
        return Some("id");
    }
    wrong_field(task)
}

/// The field of `task`, other than its id, the app would not take: with such a task in it, the
/// app reads the whole list as empty.
fn wrong_field(task: &Value) -> Option<&'static str> {
    if !task.get("enabled").is_some_and(Value::is_boolean) {
        return Some("enabled");
    }
    if !task.get("filePath").is_some_and(Value::is_string) {
        return Some("filePath");
    }
    if !task.get("createdAt").is_some_and(Value::is_number) {
        return Some("createdAt");
    }
    let known_mode = |mode: &Value| {
        mode.as_str()
            .is_some_and(|mode| PERMISSION_MODES.contains(&mode))
    };
    if task
        .get("permissionMode")
        .is_some_and(|mode| !known_mode(mode))
    {
        return Some("permissionMode");
    }
    for key in RUN_STATE.into_iter().chain([FLOOR]) {
        if task.get(key).is_some_and(|at| time(at).is_none()) {
            return Some(key);
        }
    }
    if task
        .get("permissionModeCarried")
        .is_some_and(|carried| *carried != Value::Bool(true))
    {
        return Some("permissionModeCarried");
    }
    None
}

/// The key a task has among the chats of a profile.
pub fn key(id: &str) -> String {
    format!("{PREFIX}{id}")
}

fn id_of(key: &str) -> &str {
    key.strip_prefix(PREFIX).unwrap_or(key)
}

pub fn is_task(key: &str) -> bool {
    key.starts_with(PREFIX)
}

/// One account's task list as it is on disk.
struct TaskFile {
    account: String,
    path: PathBuf,
    tasks: BTreeMap<String, Value>,
    modified: SystemTime,
    /// The list holds a task the app rejects, so the app reads it as empty: which field of
    /// which task, in words for the report. Such a list is left alone.
    broken: Option<String>,
}

/// Why an account's tasks are left alone this time, in words for the report.
fn read(account: &str, dir: &Path) -> std::result::Result<TaskFile, &'static str> {
    let path = dir.join(FILE);
    let Ok(raw) = fs::read_to_string(&path) else {
        return Err("has no scheduled task list yet");
    };
    // The app may be writing the list right now; the next sync picks it up.
    let Ok(doc) = serde_json::from_str::<Value>(&raw) else {
        return Err("has a scheduled task list that cannot be read right now");
    };
    let Some(list) = doc.get(LIST).and_then(Value::as_array) else {
        return Err("has a scheduled task list in a form chatkeep does not know");
    };
    // A list that names an id twice: the first one stands, as it is the one `write` changes.
    let mut tasks = BTreeMap::new();
    let mut broken = None;
    for task in list.iter().filter(|task| task.is_object()) {
        let id = task.get("id").and_then(Value::as_str);
        if broken.is_none()
            && let Some(field) = wrong_field(task)
        {
            broken = Some(format!("{field} of {}", title(task, id.unwrap_or("?"))));
        }
        if let Some(id) = id {
            tasks.entry(id.to_string()).or_insert_with(|| task.clone());
        }
    }
    let modified = fs::metadata(&path)
        .and_then(|meta| meta.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH);
    Ok(TaskFile {
        account: account.to_string(),
        path,
        tasks,
        modified,
        broken,
    })
}

/// What an account's task list holds now, as far as chatkeep can read it.
pub struct Listed {
    pub keys: BTreeSet<String>,
    /// The app cannot read the list: it holds a task the app rejects.
    pub broken: bool,
}

/// The task keys every account lists now. An account whose list cannot be read is left out,
/// so nothing is taken for deleted there.
pub fn listed(listings: &[(String, PathBuf)]) -> BTreeMap<String, Listed> {
    listings
        .iter()
        .filter_map(|(account, dir)| {
            let file = read(account, dir).ok()?;
            Some((
                account.clone(),
                Listed {
                    keys: file.tasks.keys().map(|id| key(id)).collect(),
                    broken: file.broken.is_some(),
                },
            ))
        })
        .collect()
}

pub struct TaskPlan {
    /// Additions and updates.
    pub steps: Vec<Step>,
    /// Tasks that were deleted in another account. They only go after a yes.
    pub removals: Vec<Step>,
    /// Per task in `removals`, the accounts that deleted it.
    pub deleted: BTreeMap<String, Vec<String>>,
    /// Accounts whose tasks were left alone, and why.
    pub notes: Vec<String>,
    /// Per task the app would not take as it would be written, why it is not copied.
    pub refused: BTreeMap<String, String>,
}

/// The newest of the times the copies in `holders` have under `key`, with the copy's own text.
/// A time the app would not read does not count.
fn newest(holders: &[&TaskFile], id: &str, key: &str) -> Option<(DateTime<FixedOffset>, Value)> {
    holders
        .iter()
        .filter_map(|file| {
            let value = file.tasks[id].get(key)?;
            Some((time(value)?, value.clone()))
        })
        .max_by_key(|(at, _)| *at)
}

fn title(task: &Value, id: &str) -> String {
    task.get("displayName")
        .and_then(Value::as_str)
        .unwrap_or(id)
        .to_string()
}

/// What every account has to agree on: the task without what belongs to one account and
/// without when it last ran.
fn shared(task: &Value) -> Value {
    let mut task = task.clone();
    if let Some(object) = task.as_object_mut() {
        for key in ACCOUNT_BOUND.iter().chain(&RUN_STATE) {
            object.shift_remove(*key);
        }
    }
    task
}

/// Per task, what each account that lists it holds now. An account whose list cannot be read,
/// by chatkeep or by the app, is left out: it takes no part in what the accounts agree on.
pub fn shared_now(listings: &[(String, PathBuf)]) -> BTreeMap<String, BTreeMap<String, Value>> {
    let mut found: BTreeMap<String, BTreeMap<String, Value>> = BTreeMap::new();
    for (account, dir) in listings {
        if let Ok(file) = read(account, dir)
            && file.broken.is_none()
        {
            for (id, task) in &file.tasks {
                found
                    .entry(key(id))
                    .or_default()
                    .insert(account.clone(), shared(task));
            }
        }
    }
    found
}

/// The task as another account lists it: the newest copy, the newest run times of all, and
/// what belongs to that account itself.
fn merged(winner: &Value, state: &BTreeMap<&str, Value>, own: Option<&Value>) -> Value {
    let mut task = winner.clone();
    if let Some(object) = task.as_object_mut() {
        for key in ACCOUNT_BOUND {
            object.shift_remove(key);
            if let Some(value) = own.and_then(|own| own.get(key)) {
                object.insert(key.to_string(), value.clone());
            }
        }
        for (key, value) in state {
            object.insert((*key).to_string(), value.clone());
        }
    }
    task
}

/// Work out what brings the task lists of the profile in step. Nothing is written.
pub fn plan(
    listings: &[(String, PathBuf)],
    profile: &Profile,
    in_use: impl Fn(&str) -> bool,
    short: impl Fn(&str) -> &str,
) -> TaskPlan {
    let mut notes = Vec::new();
    let mut files = Vec::new();
    let mut unread: Vec<&str> = Vec::new();
    let empty = BTreeSet::new();
    let known = |account: &str| profile.known.get(account).unwrap_or(&empty);
    for (account, dir) in listings {
        match read(account, dir) {
            Ok(file) => {
                if let Some(why) = &file.broken {
                    notes.push(format!(
                        "scheduled tasks of {} left alone: the desktop app cannot read its task list ({why})",
                        short(account)
                    ));
                }
                files.push(file);
            }
            Err(why) => {
                unread.push(account);
                notes.push(format!(
                    "scheduled tasks of {} left alone: the account {why}",
                    short(account)
                ));
            }
        }
    }
    let ids: BTreeSet<&String> = files.iter().flat_map(|file| file.tasks.keys()).collect();
    // Nothing was held back when no account lists a task and no account that cannot be read
    // had one, so there is nothing to say then.
    let on_record = unread
        .iter()
        .any(|account| known(account).iter().any(|key| is_task(key)));
    if ids.is_empty() && !on_record {
        notes.clear();
    }
    let mut steps = Vec::new();
    let mut removals = Vec::new();
    let mut deleted = BTreeMap::new();
    let mut refused = BTreeMap::new();
    let now = Utc::now();
    for id in ids {
        let chat = key(id);
        let holders: Vec<&TaskFile> = files
            .iter()
            .filter(|file| file.tasks.contains_key(id))
            .collect();
        // The app could not read this list at the last sync, so the next time it wrote the
        // list it saved only what it had: a task on record that is gone from it was dropped by
        // the app, not deleted. It goes back like to an account that never had it, unless the
        // user chose to keep it out of this account.
        let dropped = |file: &TaskFile| {
            profile.task_unreadable.contains(&file.account)
                && !profile
                    .kept
                    .get(&chat)
                    .is_some_and(|accounts| accounts.contains(&file.account))
        };
        // A list the app cannot read misses tasks for that reason only: nothing counts as
        // deleted there.
        let deleted_in: Vec<&str> = files
            .iter()
            .filter(|file| {
                file.broken.is_none()
                    && !file.tasks.contains_key(id)
                    && known(&file.account).contains(&chat)
                    && !dropped(file)
            })
            .map(|file| file.account.as_str())
            .collect();
        // An account whose list cannot be read may hold this task or may have deleted it.
        // Until it can be read, the task is not handed to anyone.
        let unsure = unread.iter().any(|account| known(account).contains(&chat));
        if unsure {
            continue;
        }
        let kept = profile
            .kept
            .get(&chat)
            .is_some_and(|accounts| deleted_in.iter().all(|account| accounts.contains(*account)));
        if !deleted_in.is_empty() && !kept {
            deleted.insert(
                chat.clone(),
                deleted_in
                    .iter()
                    .map(|account| (*account).to_string())
                    .collect(),
            );
            // Nothing is taken out of a list the app cannot read.
            for file in holders.iter().filter(|file| file.broken.is_none()) {
                removals.push(Step {
                    kind: Kind::Task,
                    action: Action::Remove,
                    chat: chat.clone(),
                    title: title(&file.tasks[id], id),
                    account: file.account.clone(),
                    dest: file.path.clone(),
                    content: None,
                    task: None,
                    waits: in_use(&file.account),
                    changed: Vec::new(),
                });
            }
            continue;
        }
        // The copy that changed since the last sync wins. A list's time says nothing about one
        // task in it: the app rewrites the whole list each time any task runs. Only an account
        // that held the copy the profile last agreed on can have changed it since: one that
        // joined later, or whose copy still waits to be brought in step, holds an older copy.
        // That is no change, and it takes the profile's copy. Only without a record of the
        // last agreement, or when several copies changed, the newest list decides. A copy in
        // a list the app cannot read only counts when there is no other: then it is the one
        // to save.
        let readable: Vec<&TaskFile> = holders
            .iter()
            .copied()
            .filter(|file| file.broken.is_none())
            .collect();
        let pool = if readable.is_empty() {
            &holders
        } else {
            &readable
        };
        let base = profile.task_base.get(&chat);
        let agreed: Vec<&TaskFile> = match (base, profile.task_agreed.get(&chat)) {
            (Some(_), Some(accounts)) => pool
                .iter()
                .copied()
                .filter(|file| accounts.contains(&file.account))
                .collect(),
            _ => Vec::new(),
        };
        let changed: Vec<&TaskFile> = match base {
            Some(base) => agreed
                .iter()
                .copied()
                .filter(|file| shared(&file.tasks[id]) != *base)
                .collect(),
            None => Vec::new(),
        };
        let candidates = if !changed.is_empty() {
            &changed
        } else if !agreed.is_empty() {
            &agreed
        } else {
            pool
        };
        let Some(winner) = candidates.iter().max_by(|a, b| {
            a.modified
                .cmp(&b.modified)
                .then_with(|| b.account.cmp(&a.account))
        }) else {
            continue;
        };
        let mut state: BTreeMap<&str, Value> = BTreeMap::new();
        for key in RUN_STATE {
            if let Some((_, value)) = newest(pool, id, key) {
                state.insert(key, value);
            }
        }
        // A copy for another account counts missed runs from the time of the copy, or from a
        // later floor a copy already has.
        let floor = match newest(pool, id, FLOOR) {
            Some((at, value)) if at > now => value,
            _ => Value::String(now.to_rfc3339_opts(SecondsFormat::Millis, true)),
        };
        for file in &files {
            // Nothing is added to or changed in a list the app cannot read.
            if file.broken.is_some() || deleted_in.contains(&file.account.as_str()) {
                continue;
            }
            let own = file.tasks.get(id);
            let mut target = merged(&winner.tasks[id], &state, own);
            if own.is_none()
                && let Some(object) = target.as_object_mut()
            {
                object.insert(FLOOR.to_string(), floor.clone());
            }
            let (action, changed) = match own {
                Some(own) if *own == target => continue,
                Some(own) => (Action::Update, differing(own, &target)),
                None => (Action::Add, Vec::new()),
            };
            if let Some(field) = rejected(&target) {
                refused.entry(chat.clone()).or_insert_with(|| {
                    format!(
                        "scheduled task {} is not copied: the desktop app would not take its {field}",
                        title(&target, id)
                    )
                });
                continue;
            }
            steps.push(Step {
                kind: Kind::Task,
                action,
                chat: chat.clone(),
                title: title(&target, id),
                account: file.account.clone(),
                dest: file.path.clone(),
                content: None,
                task: Some((target, winner.modified)),
                // The app reads a list once, when it opens it, and writes its own copy back
                // over any change, so every change to a list it holds waits.
                waits: in_use(&file.account),
                changed,
            });
        }
    }
    TaskPlan {
        steps,
        removals,
        deleted,
        notes,
        refused,
    }
}

/// Make the task changes of `run`, one write per account's list. Each list keeps everything
/// else it holds, and the time of the copy that won, so the next sync does not take the
/// written list for a newer change.
pub fn write(journal: &mut Journal, run: &[&Step]) -> Result<()> {
    let mut by_file: BTreeMap<&Path, Vec<&Step>> = BTreeMap::new();
    for step in run {
        by_file.entry(step.dest.as_path()).or_default().push(step);
    }
    for (path, steps) in by_file {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        let mut doc: Value = serde_json::from_str(&raw)
            .with_context(|| format!("{} is not valid JSON", path.display()))?;
        let list = doc
            .get_mut(LIST)
            .and_then(Value::as_array_mut)
            .with_context(|| format!("{} holds no task list", path.display()))?;
        let mut newest = None;
        for step in steps {
            let id = id_of(&step.chat);
            let at = list
                .iter()
                .position(|task| task.get("id").and_then(Value::as_str) == Some(id));
            match (&step.action, &step.task, at) {
                (Action::Remove, _, Some(at)) => {
                    list.remove(at);
                }
                (_, Some((task, modified)), at) => {
                    match at {
                        Some(at) => list[at] = task.clone(),
                        None => list.push(task.clone()),
                    }
                    newest = newest.max(Some(*modified));
                }
                _ => {}
            }
        }
        let before = fs::metadata(path).ok();
        journal.save(path)?;
        write_atomic(path, serde_json::to_string_pretty(&doc)?.as_bytes())?;
        if let Some(permissions) = before.as_ref().map(|meta| meta.permissions()) {
            fs::set_permissions(path, permissions)?;
        }
        // The list keeps the time of the newest copy it took, and never an older time than it
        // had: a list that only lost a task, or took an older task, keeps its own.
        let own = before.and_then(|meta| meta.modified().ok());
        let keep = newest.max(own);
        if let Some(keep) = keep {
            fs::File::options()
                .write(true)
                .open(path)
                .and_then(|file| file.set_modified(keep))
                .with_context(|| format!("failed to set the time of {}", path.display()))?;
        }
    }
    Ok(())
}
