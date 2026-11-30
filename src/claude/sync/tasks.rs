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
/// What belongs to one account and never goes to another. Each account keeps its own, and a
/// copy for another account goes without them:
/// - the chat a task reports to, and the floor of its missed runs;
/// - what the app writes as it runs and looks after a task: what the runs used, when Claude
///   changed the task, the approvals and their epoch, who wrote the prompt, the move to the
///   cloud and where it came from;
/// - where the task belongs in its organization: its space and its projects (the app's own
///   import between accounts looks a space up anew and leaves the projects out).
const ACCOUNT_BOUND: [&str; 15] = [
    "notifySessionId",
    FLOOR,
    "observedToolUse",
    "changedByClaudeAt",
    "approvedPermissions",
    "deleteApprovalEpoch",
    "promptWrittenBy",
    "promptFileHash",
    "foldersNarrowedFor",
    "migratedToRemote",
    "migratedToRemoteAt",
    "migratedFromRemote",
    "migratedFromSpaceId",
    "spaceId",
    "userSelectedProjectUuids",
];
/// Where the task's prompt file is. The app sets it itself when it reads the list, so it is no
/// change; a copy keeps the account's own, or takes the one it came with.
const FILE_PATH: &str = "filePath";
/// How far a watcher task got, inside `watcher`: the app writes it with each run.
const CURSORS: &str = "lastCursors";
/// When a task last ran. The newest time wins for every account, so a task that ran under
/// one account is not seen as missed by the next one.
const RUN_STATE: [&str; 2] = ["lastRunAt", "lastScheduledFor"];
/// What makes up a task's schedule.
const SCHEDULE: [&str; 2] = ["cronExpression", "fireAt"];
/// The permission modes the app takes.
const PERMISSION_MODES: [&str; 6] = [
    "default",
    "acceptEdits",
    "plan",
    "bypassPermissions",
    "dontAsk",
    "auto",
];
const CHROME_MODES: [&str; 3] = ["ask", "skip_all_permission_checks", "follow_a_plan"];

/// What one field of a task holds, as the app reads it.
enum Shape {
    Text,
    Number,
    Flag,
    Texts,
    OneOf(&'static [&'static str]),
    Approvals,
    Watcher,
}

/// The fields of a task the app reads strictly, in the order of its schema, and whether a
/// task must have them. A wrong value in any of them, or a missing one, makes the app read the
/// whole list as empty. The fields it is lenient about (it sets a wrong value aside) are not
/// here, and neither are fields it does not know: it drops those.
const FIELDS: [(&str, bool, Shape); 29] = [
    ("id", true, Shape::Text),
    ("displayName", false, Shape::Text),
    ("migratedFromRemote", false, Shape::Flag),
    ("migratedToRemoteAt", false, Shape::Text),
    ("migratedFromSpaceId", false, Shape::Text),
    ("cronExpression", false, Shape::Text),
    ("fireAt", false, Shape::Number),
    ("enabled", true, Shape::Flag),
    ("filePath", true, Shape::Text),
    ("model", false, Shape::Text),
    ("createdAt", true, Shape::Number),
    ("lastRunAt", false, Shape::Text),
    ("lastScheduledFor", false, Shape::Text),
    (FLOOR, false, Shape::Text),
    ("userSelectedFolders", false, Shape::Texts),
    ("userSelectedFiles", false, Shape::Texts),
    ("userSelectedProjectUuids", false, Shape::Texts),
    ("chromePermissionMode", false, Shape::OneOf(&CHROME_MODES)),
    ("chromeAllowedDomains", false, Shape::Texts),
    ("spaceId", false, Shape::Text),
    ("cwd", false, Shape::Text),
    ("useWorktree", false, Shape::Flag),
    ("sourceBranch", false, Shape::Text),
    ("permissionMode", false, Shape::OneOf(&PERMISSION_MODES)),
    ("approvedPermissions", false, Shape::Approvals),
    ("disableJitter", false, Shape::Flag),
    ("notifySessionId", false, Shape::Text),
    ("dispatchSubscribed", false, Shape::Flag),
    ("watcher", false, Shape::Watcher),
];

fn fits(value: &Value, shape: &Shape) -> bool {
    let text = |value: Option<&Value>| value.is_none_or(Value::is_string);
    match shape {
        Shape::Text => value.is_string(),
        Shape::Number => value.is_number(),
        Shape::Flag => value.is_boolean(),
        Shape::Texts => value
            .as_array()
            .is_some_and(|items| items.iter().all(Value::is_string)),
        Shape::OneOf(allowed) => value.as_str().is_some_and(|text| allowed.contains(&text)),
        Shape::Approvals => value.as_array().is_some_and(|items| {
            items.iter().all(|item| {
                item.get("toolName").is_some_and(Value::is_string) && text(item.get("ruleContent"))
            })
        }),
        Shape::Watcher => {
            value.get("scriptPath").is_some_and(Value::is_string)
                && value
                    .get("mcpTools")
                    .is_some_and(|tools| fits(tools, &Shape::Texts))
                && text(value.get("scriptSha256"))
                && text(value.get("description"))
                && value.get("fireThreshold").is_none_or(Value::is_number)
        }
    }
}

/// The first field of `task` the app's schema does not take. With one such task in it, the
/// app reads the whole list as empty, and its next write saves that empty list.
fn wrong_field(task: &Value) -> Option<&'static str> {
    let object = task.as_object()?;
    FIELDS.iter().find_map(|(key, required, shape)| {
        let fits = match object.get(*key) {
            None => !required,
            Some(value) => fits(value, shape),
        };
        (!fits).then_some(*key)
    })
}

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

/// The field of `task` the app would not take, if any: such a task is never written to a list.
/// Besides its schema, the app leaves out a task whose id is not made of `a-z`, `0-9`, `_` and
/// `-` when it reads the list.
fn rejected(task: &Value) -> Option<&'static str> {
    if !task.is_object() {
        return Some("id");
    }
    if let Some(field) = wrong_field(task) {
        return Some(field);
    }
    let id = task.get("id").and_then(Value::as_str).unwrap_or_default();
    let plain =
        |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_-".contains(&byte);
    (id.is_empty() || !id.bytes().all(plain)).then_some("id")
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
    for (index, task) in list.iter().enumerate() {
        let id = task.get("id").and_then(Value::as_str);
        if broken.is_none() {
            broken = if task.is_object() {
                wrong_field(task)
                    .map(|field| format!("{field} of {}", title(task, id.unwrap_or("?"))))
            } else {
                Some(format!("entry {} is no task", index + 1))
            };
        }
        if let Some(id) = id
            && task.is_object()
        {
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

/// What every account has to agree on: the task without what belongs to one account, without
/// when it last ran, and without what the app sets itself as it reads or runs it.
fn shared(task: &Value) -> Value {
    let mut task = task.clone();
    if let Some(object) = task.as_object_mut() {
        for key in ACCOUNT_BOUND.iter().chain(&RUN_STATE).chain(&[FILE_PATH]) {
            object.shift_remove(*key);
        }
        if let Some(watcher) = object.get_mut("watcher").and_then(Value::as_object_mut) {
            watcher.shift_remove(CURSORS);
        }
    }
    task
}

/// When a task counts as last run for its missed runs: the app looks from its last scheduled
/// run on, or from its last run when it has no scheduled one (a run started by hand clears it).
fn counted_from(task: &Value) -> Option<DateTime<FixedOffset>> {
    match task.get("lastScheduledFor") {
        Some(scheduled) => time(scheduled),
        None => task.get("lastRunAt").and_then(time),
    }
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

/// The task as another account lists it: the copy that wins, with the run times in `times`
/// (`None` takes one away), and what belongs to that account itself.
fn merged(winner: &Value, times: &BTreeMap<&str, Option<Value>>, own: Option<&Value>) -> Value {
    let mut task = winner.clone();
    if let Some(object) = task.as_object_mut() {
        for key in ACCOUNT_BOUND {
            object.shift_remove(key);
            if let Some(value) = own.and_then(|own| own.get(key)) {
                object.insert(key.to_string(), value.clone());
            }
        }
        if let Some(path) = own.and_then(|own| own.get(FILE_PATH)) {
            object.insert(FILE_PATH.to_string(), path.clone());
        }
        let cursors = own
            .and_then(|own| own.get("watcher"))
            .and_then(|watcher| watcher.get(CURSORS));
        if let Some(watcher) = object.get_mut("watcher").and_then(Value::as_object_mut) {
            watcher.shift_remove(CURSORS);
            if let Some(cursors) = cursors {
                watcher.insert(CURSORS.to_string(), cursors.clone());
            }
        }
        for (key, value) in times {
            match value {
                Some(value) => {
                    object.insert((*key).to_string(), value.clone());
                }
                None => {
                    object.shift_remove(*key);
                }
            }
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
    // Without the record of what each account listed, nothing tells a deleted task from a new
    // one: tasks wait until that record can be read.
    if let Some(why) = &profile.task_records_error {
        notes.push(format!("scheduled tasks left alone: {why}"));
        return TaskPlan {
            steps: Vec::new(),
            removals: Vec::new(),
            deleted: BTreeMap::new(),
            notes,
            refused: BTreeMap::new(),
        };
    }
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
        let won = &winner.tasks[id];
        let mut times: BTreeMap<&str, Option<Value>> = BTreeMap::new();
        let rescheduled =
            base.is_some_and(|base| SCHEDULE.iter().any(|key| won.get(*key) != base.get(*key)));
        if rescheduled {
            // The copy that wins has another schedule than the one agreed on: the app cleared
            // or kept its run times for that schedule on purpose, so they go as they are, also
            // when there are none. An older run time put back would keep a one-time task from
            // ever firing.
            for key in RUN_STATE {
                times.insert(key, won.get(key).cloned());
            }
        } else {
            // Otherwise the newest last run of all goes everywhere, with the scheduled run of
            // the copy that counts as run last: after a run started by hand, that copy has no
            // scheduled run, and an older one put back would count runs as missed again.
            if let Some((_, value)) = newest(pool, id, "lastRunAt") {
                times.insert("lastRunAt", Some(value));
            }
            let latest = pool
                .iter()
                .filter_map(|file| Some((counted_from(&file.tasks[id])?, &file.tasks[id])))
                .max_by_key(|(at, _)| *at);
            if let Some((_, task)) = latest {
                times.insert("lastScheduledFor", task.get("lastScheduledFor").cloned());
            }
        }
        let stamp = Value::String(now.to_rfc3339_opts(SecondsFormat::Millis, true));
        let later = |floor: Option<(DateTime<FixedOffset>, Value)>| match floor {
            Some((at, value)) if at > now => value,
            _ => stamp.clone(),
        };
        for file in &files {
            // Nothing is added to or changed in a list the app cannot read.
            if file.broken.is_some() || deleted_in.contains(&file.account.as_str()) {
                continue;
            }
            let own = file.tasks.get(id);
            let mut target = merged(won, &times, own);
            // A task that reaches an account, or is switched on or gets another schedule
            // there, counts missed runs from now on, as the app does when it adds, switches on
            // or reschedules a task itself; a later floor the account or a copy has stands.
            let starts = match own {
                None => true,
                Some(own) => {
                    (own.get("enabled") != Some(&Value::Bool(true))
                        && target.get("enabled") == Some(&Value::Bool(true)))
                        || SCHEDULE.iter().any(|key| own.get(*key) != target.get(*key))
                }
            };
            if starts && let Some(object) = target.as_object_mut() {
                let floor = match own {
                    None => later(newest(pool, id, FLOOR)),
                    Some(own) => later(
                        own.get(FLOOR)
                            .and_then(|value| Some((time(value)?, value.clone()))),
                    ),
                };
                object.insert(FLOOR.to_string(), floor);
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
