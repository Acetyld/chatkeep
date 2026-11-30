//! Scheduled tasks of the desktop app, synced next to the chat lists.
//!
//! Each account keeps its tasks in `scheduled-tasks.json` beside its chat list. A task is the
//! schedule and where it runs; what it does is a file in `~/.claude/scheduled-tasks`, which
//! belongs to no account. So syncing a task means listing it for the other accounts too.
//!
//! A task counts as a chat with the key `task:ID` everywhere else in the sync: the same
//! record of what each account listed, the same decisions when one account deleted it.

use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::{Action, Kind, Profile, Step, differing};
use crate::engine::fsops::write_atomic;
use crate::engine::journal::Journal;

pub const FILE: &str = "scheduled-tasks.json";
const LIST: &str = "scheduledTasks";
const PREFIX: &str = "task:";

/// What belongs to one account: the chat a task reports to.
const ACCOUNT_BOUND: [&str; 1] = ["notifySessionId"];
/// When a task last ran. The newest time wins for every account, so a task that ran under
/// one account is not seen as missed by the next one.
const RUN_STATE: [&str; 2] = ["lastRunAt", "lastScheduledFor"];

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
    for task in list.iter().filter(|task| task.is_object()) {
        if let Some(id) = task.get("id").and_then(Value::as_str) {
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
    })
}

/// The task keys every account lists now. An account whose list cannot be read is left out,
/// so nothing is taken for deleted there.
pub fn listed(listings: &[(String, PathBuf)]) -> BTreeMap<String, BTreeSet<String>> {
    listings
        .iter()
        .filter_map(|(account, dir)| {
            let file = read(account, dir).ok()?;
            Some((
                account.clone(),
                file.tasks.keys().map(|id| key(id)).collect(),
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

/// Per task, what the accounts that list it hold now. An account whose list cannot be read is
/// left out.
pub fn shared_now(listings: &[(String, PathBuf)]) -> BTreeMap<String, Vec<Value>> {
    let mut found: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for (account, dir) in listings {
        if let Ok(file) = read(account, dir) {
            for (id, task) in &file.tasks {
                found.entry(key(id)).or_default().push(shared(task));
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
    for (account, dir) in listings {
        match read(account, dir) {
            Ok(file) => files.push(file),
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
    // Without any task in the profile nothing was held back, so there is nothing to say.
    if ids.is_empty() {
        notes.clear();
    }
    let empty = BTreeSet::new();
    let mut steps = Vec::new();
    let mut removals = Vec::new();
    let mut deleted = BTreeMap::new();
    for id in ids {
        let chat = key(id);
        let holders: Vec<&TaskFile> = files
            .iter()
            .filter(|file| file.tasks.contains_key(id))
            .collect();
        let deleted_in: Vec<&str> = files
            .iter()
            .filter(|file| {
                !file.tasks.contains_key(id)
                    && profile
                        .known
                        .get(&file.account)
                        .unwrap_or(&empty)
                        .contains(&chat)
            })
            .map(|file| file.account.as_str())
            .collect();
        // An account whose list cannot be read may hold this task or may have deleted it.
        // Until it can be read, the task is not handed to anyone.
        let unsure = unread.iter().any(|account| {
            profile
                .known
                .get(*account)
                .is_some_and(|keys| keys.contains(&chat))
        });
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
            for file in holders {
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
        // task in it: the app rewrites the whole list each time any task runs. Only without a
        // record of the last sync, or when several copies changed, the newest list decides.
        let changed: Vec<&TaskFile> = match profile.task_base.get(&chat) {
            Some(base) => holders
                .iter()
                .copied()
                .filter(|file| shared(&file.tasks[id]) != *base)
                .collect(),
            None => Vec::new(),
        };
        let candidates = if changed.is_empty() {
            &holders
        } else {
            &changed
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
            let newest = holders
                .iter()
                .filter_map(|file| file.tasks[id].get(key)?.as_str())
                .max();
            if let Some(newest) = newest {
                state.insert(key, Value::String(newest.to_string()));
            }
        }
        for file in &files {
            if deleted_in.contains(&file.account.as_str()) {
                continue;
            }
            let own = file.tasks.get(id);
            let target = merged(&winner.tasks[id], &state, own);
            let (action, changed) = match own {
                Some(own) if *own == target => continue,
                Some(own) => (Action::Update, differing(own, &target)),
                None => (Action::Add, Vec::new()),
            };
            steps.push(Step {
                kind: Kind::Task,
                action,
                chat: chat.clone(),
                title: title(&target, id),
                account: file.account.clone(),
                dest: file.path.clone(),
                content: None,
                task: Some((target, winner.modified)),
                // The app keeps its task list in memory and writes it back, so every change
                // to the account it is open with waits.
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
