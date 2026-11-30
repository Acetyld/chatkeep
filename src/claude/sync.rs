//! Two-way sync of the Claude desktop app's chat lists between accounts.
//!
//! A sync profile names the accounts that share their chats. Inside a profile, every chat one
//! account lists is listed by all of them, and the entry that was changed last (by its file's
//! modification time) decides the title and the rest of what the list shows. Only list
//! entries are copied; the chats themselves live in `~/.claude/projects` and belong to no
//! account.
//!
//! A chat that an account listed at the last sync and no longer lists was deleted there. It
//! is never added back, and it is only removed from the other accounts after the user says so.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::accounts::{self, ACCOUNT_BOUND, Listing};
use super::identity;
use super::ops::in_journal;
use super::{Runtime, live, store};
use crate::engine::Report;
use crate::engine::fsops::{exists, write_atomic};
use crate::ui;

mod tasks;

/// Words `chatkeep claude sync` takes as actions, so no profile may carry them.
const RESERVED: [&str; 11] = [
    "profiles", "ls", "list", "set", "add", "rm", "watch", "auto", "log", "pending", "decide",
];

pub fn config_path(home: &Path) -> PathBuf {
    home.join("sync.json")
}

/// One line per change a sync made, newest last.
pub fn log_path(home: &Path) -> PathBuf {
    home.join("sync-log.jsonl")
}

/// The log grows to this size, then keeps its newest part.
const LOG_LIMIT: u64 = 512 * 1024;
const LOG_KEEP: usize = 256 * 1024;

/// What a sync did to one account's list, or a note from the watcher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    /// When, as an RFC 3339 time.
    pub at: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub profile: String,
    /// `add`, `update`, `remove`, or `note`.
    pub action: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub chat: String,
    /// The chat's title, or the text of a note.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub account: String,
    /// `task` for a scheduled task; empty for a chat.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kind: String,
    /// `manual` for a sync someone ran, `watch` for the watcher.
    pub source: String,
    /// For an update: what differed, e.g. `title`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<String>,
    /// How often this happened in a row; `at` is the last time.
    #[serde(default = "once", skip_serializing_if = "is_once")]
    pub times: usize,
}

fn once() -> usize {
    1
}

fn is_once(times: &usize) -> bool {
    *times == 1
}

impl LogEntry {
    /// Whether `next` is this same change again: an open chat is saved by the app every few
    /// seconds, and each save is one more update of the same entry.
    fn repeats(&self, next: &LogEntry) -> bool {
        self.action == next.action
            && self.chat == next.chat
            && self.account == next.account
            && self.profile == next.profile
            && self.source == next.source
            && (self.action == "update" || (self.action == "note" && self.title == next.title))
    }

    /// Fold `next` into this entry: the newest time and title, every field that changed.
    fn absorb(&mut self, next: LogEntry) {
        let mut changed = std::mem::take(&mut self.changed);
        for key in &next.changed {
            if !changed.contains(key) {
                changed.push(key.clone());
            }
        }
        let times = self.times + next.times;
        *self = next;
        self.changed = changed;
        self.times = times;
    }
}

/// Add `entries` to the log. A change that repeats the newest line is folded into that line,
/// so hours of the same update do not push everything else out of the log.
fn append_log(home: &Path, entries: &[LogEntry]) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(home)?;
    let path = log_path(home);
    let existing = if path.is_file() {
        fs::read_to_string(&path).with_context(|| format!("failed to read {}", path.display()))?
    } else {
        String::new()
    };
    let body = existing.trim_end_matches('\n');
    let (mut out, last_line) = match body.rsplit_once('\n') {
        Some((head, tail)) => (format!("{head}\n"), tail),
        None => (String::new(), body),
    };
    let mut tail: Vec<LogEntry> = Vec::new();
    match serde_json::from_str::<LogEntry>(last_line) {
        Ok(entry) => tail.push(entry),
        Err(_) if !last_line.is_empty() => {
            out.push_str(last_line);
            out.push('\n');
        }
        Err(_) => {}
    }
    for entry in entries {
        match tail.last_mut() {
            Some(last) if last.repeats(entry) => last.absorb(entry.clone()),
            _ => tail.push(entry.clone()),
        }
    }
    for entry in &tail {
        out.push_str(&serde_json::to_string(entry)?);
        out.push('\n');
    }
    write_atomic(&path, out.as_bytes())?;
    crate::engine::index::trim_log(&path, LOG_LIMIT, LOG_KEEP)?;
    // The plain-text log of the first release is superseded by this one.
    let _ = fs::remove_file(home.join("sync.log"));
    Ok(())
}

/// A note from the watcher: that it started, or what it is waiting for.
pub fn log_note(home: &Path, text: &str) -> Result<()> {
    append_log(
        home,
        &[LogEntry {
            at: chrono::Utc::now().to_rfc3339(),
            profile: String::new(),
            action: "note".to_string(),
            chat: String::new(),
            title: text.to_string(),
            account: String::new(),
            kind: String::new(),
            source: "watch".to_string(),
            changed: Vec::new(),
            times: 1,
        }],
    )
}

/// Every entry of the log, oldest first. A line cut in half by trimming is skipped.
pub fn read_log(home: &Path) -> Result<Vec<LogEntry>> {
    let path = log_path(home);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let raw =
        fs::read_to_string(&path).with_context(|| format!("failed to read {}", path.display()))?;
    Ok(raw
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect())
}

/// One group of accounts that share their chats.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    /// `account/organization`, the folders whose lists are kept the same.
    pub accounts: Vec<String>,
    /// Per account, the chats it listed after the last sync. A chat that is in here and no
    /// longer listed was deleted in that account. A scheduled task is in here as `task:ID`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub known: BTreeMap<String, BTreeSet<String>>,
    /// Chats the user chose to keep though an account deleted them, each with the accounts
    /// that had deleted it then. Such a chat is not asked about again and never added back to
    /// those accounts. When another account deletes it later, it waits for a decision again.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub kept: BTreeMap<String, BTreeSet<String>>,
    /// Per scheduled task (`task:ID`), what every account agreed on at the last sync. The copy
    /// that differs from it is the one that changed since.
    #[serde(skip)]
    pub task_base: BTreeMap<String, Value>,
    /// Per scheduled task, the accounts that listed it as `task_base` has it when that was
    /// recorded. Another account's copy is older than that agreement, not a change.
    #[serde(skip)]
    pub task_agreed: BTreeMap<String, BTreeSet<String>>,
    /// The accounts whose task list the desktop app could not read at the last sync.
    #[serde(skip)]
    pub task_unreadable: BTreeSet<String>,
    /// Why what chatkeep records about scheduled tasks cannot be read. Tasks are then left
    /// alone, and that file stays as it is.
    #[serde(skip)]
    pub task_records_error: Option<String>,
}

/// What a profile records about scheduled tasks. It lives in its own file, so a chatkeep from
/// before tasks were synced (a watcher that still runs, say) rewrites `sync.json` without
/// losing it.
#[derive(Debug, Default, Serialize, Deserialize)]
struct TaskRecord {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    known: BTreeMap<String, BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    kept: BTreeMap<String, BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    base: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    agreed: BTreeMap<String, BTreeSet<String>>,
    /// Accounts whose task list the desktop app could not read at the last sync.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    unreadable: BTreeSet<String>,
}

pub fn tasks_path(home: &Path) -> PathBuf {
    home.join("sync-tasks.json")
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub profiles: BTreeMap<String, Profile>,
    /// Why what chatkeep records about scheduled tasks cannot be read. Chats sync all the same;
    /// tasks are left alone, and that file is not written over.
    #[serde(skip)]
    pub task_records_error: Option<String>,
}

/// What chatkeep records about scheduled tasks, or why that cannot be read.
fn task_records(path: &Path) -> std::result::Result<BTreeMap<String, TaskRecord>, String> {
    if !path.is_file() {
        return Ok(BTreeMap::new());
    }
    let shown = ui::home_relative(&path.display().to_string());
    let raw = fs::read_to_string(path)
        .map_err(|err| format!("{shown} cannot be read ({err}); chatkeep leaves it as it is"))?;
    serde_json::from_str(&raw)
        .map_err(|err| format!("{shown} is not valid JSON ({err}); chatkeep leaves it as it is"))
}

pub fn load(home: &Path) -> Result<Config> {
    let path = config_path(home);
    if !path.is_file() {
        return Ok(Config::default());
    }
    let raw =
        fs::read_to_string(&path).with_context(|| format!("failed to read {}", path.display()))?;
    let mut config: Config = serde_json::from_str(&raw)
        .with_context(|| format!("{} is not valid JSON", path.display()))?;
    match task_records(&tasks_path(home)) {
        Err(why) => {
            for profile in config.profiles.values_mut() {
                profile.task_records_error = Some(why.clone());
            }
            config.task_records_error = Some(why);
        }
        Ok(records) => merge_task_records(&mut config, records),
    }
    Ok(config)
}

fn merge_task_records(config: &mut Config, records: BTreeMap<String, TaskRecord>) {
    for (name, record) in records {
        // A profile that is gone, or an account that left it, takes its records along.
        let Some(profile) = config.profiles.get_mut(&name) else {
            continue;
        };
        for (account, keys) in record.known {
            if profile.accounts.contains(&account) {
                profile.known.entry(account).or_default().extend(keys);
            }
        }
        profile.kept.extend(record.kept);
        profile.task_base = record.base;
        profile.task_agreed = record.agreed;
        profile.task_unreadable = record
            .unreadable
            .into_iter()
            .filter(|account| profile.accounts.contains(account))
            .collect();
    }
}

pub fn save(home: &Path, config: &Config) -> Result<()> {
    fs::create_dir_all(home).with_context(|| format!("failed to create {}", home.display()))?;
    // Task records go to their own file; `sync.json` holds what it always held.
    let mut chats = config.clone();
    let mut records: BTreeMap<String, TaskRecord> = BTreeMap::new();
    for (name, profile) in &mut chats.profiles {
        let mut record = TaskRecord {
            base: std::mem::take(&mut profile.task_base),
            agreed: std::mem::take(&mut profile.task_agreed),
            unreadable: std::mem::take(&mut profile.task_unreadable),
            ..TaskRecord::default()
        };
        for (account, keys) in &mut profile.known {
            let (scheduled, rest): (BTreeSet<String>, BTreeSet<String>) = std::mem::take(keys)
                .into_iter()
                .partition(|key| tasks::is_task(key));
            *keys = rest;
            if !scheduled.is_empty() {
                record.known.insert(account.clone(), scheduled);
            }
        }
        let (scheduled, rest): (BTreeMap<_, _>, BTreeMap<_, _>) = std::mem::take(&mut profile.kept)
            .into_iter()
            .partition(|(key, _)| tasks::is_task(key));
        profile.kept = rest;
        record.kept = scheduled;
        if !(record.known.is_empty()
            && record.kept.is_empty()
            && record.base.is_empty()
            && record.agreed.is_empty()
            && record.unreadable.is_empty())
        {
            records.insert(name.clone(), record);
        }
    }
    // The chat records first: task records that cannot be written must not hold them back.
    write_atomic(
        &config_path(home),
        serde_json::to_string_pretty(&chats)?.as_bytes(),
    )?;
    // A records file that could not be read is not written over: what it holds is not known.
    let path = tasks_path(home);
    if config.task_records_error.is_none() && (!records.is_empty() || path.is_file()) {
        write_atomic(&path, serde_json::to_string_pretty(&records)?.as_bytes())?;
    }
    Ok(())
}

fn valid_name(name: &str) -> Result<()> {
    let plain = !name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_');
    if !plain {
        bail!("a profile name uses letters, digits, - and _ only: {name:?}");
    }
    if RESERVED.contains(&name) {
        bail!("{name} is an action of chatkeep claude sync and cannot name a profile");
    }
    Ok(())
}

/// The `account/organization` labels `specs` name, in order and without repeats. Each spec is
/// `ACCOUNT` or `ACCOUNT/ORGANIZATION`: an id or the start of one, or a name or e-mail address
/// chatkeep knows for the account.
pub fn labels_for(rt: &Runtime, specs: &[String]) -> Result<Vec<String>> {
    let listings = accounts::listings(&rt.layout)?;
    let book = identity::book(rt)?;
    let mut labels: Vec<String> = Vec::new();
    for spec in specs {
        let label = accounts::single(&listings, &book, spec)?.label();
        if !labels.contains(&label) {
            labels.push(label);
        }
    }
    Ok(labels)
}

/// Create or replace the profile `name` with the accounts `specs` name.
pub fn set_profile(rt: &Runtime, name: &str, specs: &[String]) -> Result<Profile> {
    valid_name(name)?;
    let labels = labels_for(rt, specs)?;
    store_profile(rt, name, labels)
}

/// Add the accounts `specs` name to the existing profile `name`.
pub fn add_to_profile(rt: &Runtime, name: &str, specs: &[String]) -> Result<Profile> {
    let current = existing(rt, name)?;
    let mut labels = current.accounts.clone();
    let mut added = 0usize;
    for label in labels_for(rt, specs)? {
        if !labels.contains(&label) {
            labels.push(label);
            added += 1;
        }
    }
    if added == 0 {
        bail!("profile {name} already has every account named");
    }
    store_profile(rt, name, labels)
}

/// Take the accounts `specs` name out of the profile `name`. An account may be named that no
/// longer exists on this machine, by its label as `sync profiles` shows it.
pub fn remove_from_profile(rt: &Runtime, name: &str, specs: &[String]) -> Result<Profile> {
    let current = existing(rt, name)?;
    let listings = accounts::listings(&rt.layout)?;
    let book = identity::book(rt)?;
    let mut gone: Vec<String> = Vec::new();
    for spec in specs {
        let in_profile: Vec<&String> = current
            .accounts
            .iter()
            .filter(|label| label.starts_with(&book.expand(spec)))
            .collect();
        let label = match in_profile.as_slice() {
            [only] => (*only).clone(),
            [] => {
                let label = accounts::single(&listings, &book, spec)?.label();
                if !current.accounts.contains(&label) {
                    bail!("profile {name} has no account {spec}");
                }
                label
            }
            _ => bail!(
                "{spec} matches several accounts of profile {name}: {}",
                in_profile
                    .iter()
                    .map(|label| label.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
        if !gone.contains(&label) {
            gone.push(label);
        }
    }
    let labels: Vec<String> = current
        .accounts
        .iter()
        .filter(|label| !gone.contains(label))
        .cloned()
        .collect();
    if labels.len() < 2 {
        return Err(ui::hinted(
            format!("profile {name} would keep fewer than two accounts"),
            format!("Remove the whole profile instead: chatkeep claude sync rm {name}"),
        ));
    }
    store_profile(rt, name, labels)
}

fn existing(rt: &Runtime, name: &str) -> Result<Profile> {
    load(&rt.layout.chatkeep_home)?
        .profiles
        .get(name)
        .cloned()
        .ok_or_else(|| {
            ui::hinted(
                format!("no sync profile named {name}"),
                format!("Create it with: chatkeep claude sync set {name}"),
            )
        })
}

/// Save `labels` as the accounts of profile `name`. What the profile remembers about an
/// account that stays is kept; an account that joins starts without a history.
fn store_profile(rt: &Runtime, name: &str, labels: Vec<String>) -> Result<Profile> {
    if labels.len() < 2 {
        bail!("a sync profile needs at least two different accounts");
    }
    let home = &rt.layout.chatkeep_home;
    let mut config = load(home)?;
    for (other, profile) in &config.profiles {
        if other == name {
            continue;
        }
        if let Some(shared) = labels.iter().find(|label| profile.accounts.contains(label)) {
            bail!("account {shared} already syncs in profile {other}");
        }
    }
    let known = config
        .profiles
        .get(name)
        .map(|old| {
            old.known
                .iter()
                .filter(|(label, _)| labels.contains(label))
                .map(|(label, keys)| (label.clone(), keys.clone()))
                .collect()
        })
        .unwrap_or_default();
    let kept = config
        .profiles
        .get(name)
        .map(|old| old.kept.clone())
        .unwrap_or_default();
    let old = config.profiles.get(name);
    let task_unreadable = old
        .map(|old| {
            old.task_unreadable
                .iter()
                .filter(|label| labels.contains(label))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let profile = Profile {
        accounts: labels,
        known,
        kept,
        task_base: old.map(|old| old.task_base.clone()).unwrap_or_default(),
        task_agreed: old.map(|old| old.task_agreed.clone()).unwrap_or_default(),
        task_unreadable,
        task_records_error: config.task_records_error.clone(),
    };
    if !rt.dry_run {
        config.profiles.insert(name.to_string(), profile.clone());
        save(home, &config)?;
    }
    Ok(profile)
}

/// Remove the profile `name`. Returns whether it existed.
pub fn remove_profile(rt: &Runtime, name: &str) -> Result<bool> {
    let home = &rt.layout.chatkeep_home;
    let mut config = load(home)?;
    let existed = config.profiles.contains_key(name);
    if existed && !rt.dry_run {
        config.profiles.remove(name);
        save(home, &config)?;
    }
    Ok(existed)
}

/// The profiles a run covers: the named one, or all of them.
pub fn selected(config: &Config, name: Option<&str>) -> Result<Vec<(String, Profile)>> {
    match name {
        Some(name) => {
            let profile = config.profiles.get(name).ok_or_else(|| {
                ui::hinted(
                    format!("no sync profile named {name}"),
                    "Run chatkeep claude sync profiles to see the ones that exist.",
                )
            })?;
            Ok(vec![(name.to_string(), profile.clone())])
        }
        None if config.profiles.is_empty() => Err(ui::hinted(
            "no sync profile exists yet",
            "Create one with: chatkeep claude sync set NAME ACCOUNT ACCOUNT (chatkeep claude accounts ls shows the accounts).",
        )),
        None => Ok(config
            .profiles
            .iter()
            .map(|(name, profile)| (name.clone(), profile.clone()))
            .collect()),
    }
}

/// One list entry as it is on disk.
#[derive(Debug, Clone)]
struct Entry {
    file: PathBuf,
    json: Value,
    modified: SystemTime,
}

impl Entry {
    /// What two entries of the same chat have to agree on: everything except the entry's own
    /// name and what belongs to its account.
    fn shared(&self) -> Value {
        let mut json = self.json.clone();
        if let Some(object) = json.as_object_mut() {
            object.shift_remove("sessionId");
            for key in ACCOUNT_BOUND {
                object.shift_remove(key);
            }
        }
        json
    }

    fn title(&self) -> String {
        self.json
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    }
}

/// The chat an entry belongs to: its Claude Code session, or the entry's own name for an
/// entry that has none yet.
fn chat_key(file: &Path, json: &Value) -> String {
    json.get("cliSessionId")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| {
            file.file_stem()
                .map(|stem| stem.to_string_lossy().to_string())
                .unwrap_or_default()
        })
}

/// The entries of one account, by chat. When an account lists a chat twice, the entry that
/// changed last stands for it.
fn read_entries(dir: &Path) -> Result<BTreeMap<String, Entry>> {
    let mut found: BTreeMap<String, Entry> = BTreeMap::new();
    for item in fs::read_dir(dir).with_context(|| format!("failed to read {}", dir.display()))? {
        let file = item?.path();
        let is_entry = file
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("local_") && name.ends_with(".json"));
        if !is_entry {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&file) else {
            continue;
        };
        // The app may be writing this entry right now; the next sync picks it up.
        let Ok(json) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if !json.is_object() {
            continue;
        }
        let modified = fs::metadata(&file)
            .and_then(|meta| meta.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let key = chat_key(&file, &json);
        let entry = Entry {
            file,
            json,
            modified,
        };
        match found.get(&key) {
            Some(existing) if existing.modified >= entry.modified => {}
            _ => {
                found.insert(key, entry);
            }
        }
    }
    Ok(found)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Add,
    Update,
    Remove,
}

impl Action {
    pub fn verb(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Update => "update",
            Self::Remove => "remove",
        }
    }
}

/// What a step or a waiting decision is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Chat,
    /// A scheduled task of the desktop app.
    Task,
}

impl Kind {
    pub fn word(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Task => "task",
        }
    }

    fn counted(self, count: usize) -> String {
        match self {
            Self::Chat => ui::plural(count, "chat", "chats"),
            Self::Task => ui::plural(count, "scheduled task", "scheduled tasks"),
        }
    }
}

/// One change to one account's list.
#[derive(Debug, Clone)]
pub struct Step {
    pub kind: Kind,
    pub action: Action,
    pub chat: String,
    pub title: String,
    /// `account/organization` whose list changes.
    pub account: String,
    dest: PathBuf,
    /// What the entry holds afterwards, and the time it keeps.
    content: Option<(String, SystemTime)>,
    /// For a scheduled task: the task as the account lists it afterwards, and the time its
    /// list keeps. `dest` is then the account's task list.
    task: Option<(Value, SystemTime)>,
    /// For a scheduled task: the copies the plan was made from, so a list that changed before
    /// the plan is carried out is not written over.
    seen: Option<Seen>,
    /// The app is open with this account and would write its own copy back; this step waits.
    pub waits: bool,
    /// For an update: the fields that differ from the entry that wins.
    pub changed: Vec<String>,
}

/// The copies of a scheduled task a step was planned from.
#[derive(Debug, Clone)]
struct Seen {
    /// The account's own copy; none when the task is added.
    own: Option<Value>,
    /// The list the winning copy came from, and that copy.
    source: Option<(PathBuf, Value)>,
}

/// What the user wants for a chat that one account deleted and another still lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// Remove it from the accounts that still list it.
    Remove,
    /// Leave it where it is still listed, and stop asking.
    Keep,
    /// List it again in the account that deleted it.
    Restore,
}

/// A chat that waits for a decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    pub kind: Kind,
    /// The chat id, or `task:ID` for a scheduled task.
    pub chat: String,
    pub title: String,
    /// `account/organization` of every account that deleted it.
    pub deleted_in: Vec<String>,
    /// `account/organization` of every account that still lists it.
    pub listed_in: Vec<String>,
    /// The desktop app is open with an account that still lists it, so removing it has to
    /// wait. Keeping it or putting it back does not.
    pub remove_waits: bool,
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub name: String,
    profile: Profile,
    /// Additions and updates.
    pub steps: Vec<Step>,
    /// Entries of chats that were deleted in another account. They only go after a yes.
    pub removals: Vec<Step>,
    /// Per chat in `removals`, the accounts that deleted it.
    deleted: BTreeMap<String, Vec<String>>,
    /// Chats other accounts list that have no transcript on this machine.
    pub without_transcript: usize,
    /// Accounts whose scheduled tasks were left alone, and why.
    pub task_notes: Vec<String>,
    /// Per scheduled task the desktop app would not take, why it is not copied.
    task_refused: BTreeMap<String, String>,
    listings: Vec<(String, PathBuf)>,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty() && self.removals.is_empty()
    }

    /// Steps that can run now.
    pub fn ready(&self) -> impl Iterator<Item = &Step> {
        self.steps.iter().filter(|step| !step.waits)
    }

    /// The chats that wait for a decision: deleted in one account, still listed in another.
    pub fn pending(&self) -> Vec<Pending> {
        let mut found: BTreeMap<&str, Pending> = BTreeMap::new();
        for step in &self.removals {
            let entry = found.entry(step.chat.as_str()).or_insert_with(|| Pending {
                kind: step.kind,
                chat: step.chat.clone(),
                title: step.title.clone(),
                deleted_in: self.deleted.get(&step.chat).cloned().unwrap_or_default(),
                listed_in: Vec::new(),
                remove_waits: false,
            });
            if entry.title.is_empty() {
                entry.title = step.title.clone();
            }
            entry.listed_in.push(step.account.clone());
            entry.remove_waits |= step.waits;
        }
        found.into_values().collect()
    }
}

fn short(account: &str) -> &str {
    account.split('/').next().unwrap_or(account)
}

/// Whether the desktop app is open, and the account it was last signed in with.
fn app_state(rt: &Runtime) -> Result<(bool, Option<String>)> {
    let processes = rt.processes.processes()?;
    Ok((
        !live::desktop_apps(&processes).is_empty(),
        accounts::current(&rt.layout),
    ))
}

/// Whether the desktop app holds the task list of `account`. It reads a list once, when it
/// opens that account or one of its organizations, and writes its own copy back over any
/// change. Which organization is open is not known, so every list of the account counts; when
/// the app is open and its settings do not say which account (it may be writing them), every
/// list counts.
fn holds_tasks(app_open: bool, signed_in: Option<&str>, account: &str) -> bool {
    app_open && signed_in.is_none_or(|current| current == short(account))
}

/// The entry `winner` becomes in another account: the same chat, under that account's own
/// entry name, keeping what belongs to that account.
fn merged(winner: &Entry, target: Option<&Entry>, name: &str) -> Result<String> {
    let mut json = winner.json.clone();
    let object = json
        .as_object_mut()
        .context("list entry is not an object")?;
    for key in ACCOUNT_BOUND {
        object.shift_remove(key);
        if let Some(own) = target.and_then(|entry| entry.json.get(key)) {
            object.insert(key.to_string(), own.clone());
        }
    }
    object.insert("sessionId".to_string(), Value::String(name.to_string()));
    Ok(serde_json::to_string(&json)?)
}

/// The fields two entries of one chat disagree on.
fn differing(old: &Value, new: &Value) -> Vec<String> {
    let (Some(old), Some(new)) = (old.as_object(), new.as_object()) else {
        return Vec::new();
    };
    let mut keys: Vec<String> = new
        .iter()
        .filter(|(key, value)| old.get(*key) != Some(value))
        .map(|(key, _)| key.clone())
        .collect();
    keys.extend(old.keys().filter(|key| !new.contains_key(*key)).cloned());
    keys
}

/// Work out what brings the accounts of `profile` in step. Nothing is written.
pub fn plan(rt: &Runtime, name: &str, profile: &Profile) -> Result<Plan> {
    let all = accounts::listings(&rt.layout)?;
    let mut listings: Vec<(String, PathBuf)> = Vec::new();
    for label in &profile.accounts {
        let Some(found) = all
            .iter()
            .find(|listing: &&Listing| &listing.label() == label)
        else {
            return Err(ui::hinted(
                format!("sync profile {name}: account {label} has no chat list on this machine"),
                format!(
                    "Set the profile again with: chatkeep claude sync set {name} ACCOUNT ACCOUNT"
                ),
            ));
        };
        listings.push((label.clone(), found.dir.clone()));
    }
    let (app_open, signed_in) = app_state(rt)?;
    let in_use = |account: &str| app_open && signed_in.as_deref() == Some(short(account));

    let entries: Vec<BTreeMap<String, Entry>> = listings
        .iter()
        .map(|(_, dir)| read_entries(dir))
        .collect::<Result<_>>()?;
    let on_disk: HashSet<String> = store::discover(rt)?
        .into_iter()
        .flat_map(|project| project.sessions.into_iter().map(|session| session.id))
        .collect();
    let chats: BTreeSet<&String> = entries.iter().flat_map(|found| found.keys()).collect();
    let empty = BTreeSet::new();
    let mut steps = Vec::new();
    let mut removals = Vec::new();
    let mut deleted = BTreeMap::new();
    let mut without_transcript = 0usize;
    for chat in chats {
        let holders: Vec<usize> = (0..listings.len())
            .filter(|index| entries[*index].contains_key(chat))
            .collect();
        let deleted_in: Vec<usize> = (0..listings.len())
            .filter(|index| {
                !entries[*index].contains_key(chat)
                    && profile
                        .known
                        .get(&listings[*index].0)
                        .unwrap_or(&empty)
                        .contains(chat)
            })
            .collect();
        // A chat the user chose to keep syncs on between the other accounts, as long as no
        // account deleted it since.
        let kept = profile.kept.get(chat).is_some_and(|accounts| {
            deleted_in
                .iter()
                .all(|index| accounts.contains(&listings[*index].0))
        });
        if !deleted_in.is_empty() && !kept {
            deleted.insert(
                chat.clone(),
                deleted_in
                    .iter()
                    .map(|index| listings[*index].0.clone())
                    .collect(),
            );
            for index in holders {
                let entry = &entries[index][chat];
                removals.push(Step {
                    kind: Kind::Chat,
                    task: None,
                    seen: None,
                    action: Action::Remove,
                    chat: chat.clone(),
                    title: entry.title(),
                    account: listings[index].0.clone(),
                    dest: entry.file.clone(),
                    content: None,
                    waits: in_use(&listings[index].0),
                    changed: Vec::new(),
                });
            }
            continue;
        }
        let Some(winner) = holders
            .iter()
            .map(|index| &entries[*index][chat])
            .max_by(|a, b| {
                a.modified
                    .cmp(&b.modified)
                    .then_with(|| b.file.cmp(&a.file))
            })
        else {
            continue;
        };
        let shared = winner.shared();
        for (index, (account, dir)) in listings.iter().enumerate() {
            match entries[index].get(chat) {
                Some(entry) if entry.shared() == shared => {}
                Some(entry) => {
                    let own = entry
                        .json
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .or_else(|| {
                            entry
                                .file
                                .file_stem()
                                .map(|stem| stem.to_string_lossy().to_string())
                        })
                        .unwrap_or_default();
                    steps.push(Step {
                        kind: Kind::Chat,
                        task: None,
                        seen: None,
                        action: Action::Update,
                        chat: chat.clone(),
                        title: winner.title(),
                        account: account.clone(),
                        dest: entry.file.clone(),
                        content: Some((merged(winner, Some(entry), &own)?, winner.modified)),
                        waits: in_use(account),
                        changed: differing(&entry.shared(), &shared),
                    });
                }
                None => {
                    if deleted_in.contains(&index) {
                        continue;
                    }
                    if !on_disk.contains(chat) {
                        without_transcript += 1;
                        continue;
                    }
                    let mut stem = winner
                        .file
                        .file_stem()
                        .map(|stem| stem.to_string_lossy().to_string())
                        .unwrap_or_default();
                    if stem.is_empty() || exists(&dir.join(format!("{stem}.json"))) {
                        stem = format!("local_{}", uuid::Uuid::new_v4());
                    }
                    steps.push(Step {
                        kind: Kind::Chat,
                        task: None,
                        seen: None,
                        action: Action::Add,
                        chat: chat.clone(),
                        title: winner.title(),
                        account: account.clone(),
                        dest: dir.join(format!("{stem}.json")),
                        content: Some((merged(winner, None, &stem)?, winner.modified)),
                        waits: false,
                        changed: Vec::new(),
                    });
                }
            }
        }
    }
    let held = |account: &str| holds_tasks(app_open, signed_in.as_deref(), account);
    let scheduled = tasks::plan(&listings, profile, held);
    steps.extend(scheduled.steps);
    removals.extend(scheduled.removals);
    deleted.extend(scheduled.deleted);
    Ok(Plan {
        name: name.to_string(),
        profile: profile.clone(),
        steps,
        removals,
        deleted,
        without_transcript,
        task_notes: scheduled.notes,
        task_refused: scheduled.refused,
        listings,
    })
}

fn describe(plan: &Plan, steps: &[&Step], report: &mut Report) {
    let mut counts: BTreeMap<(&str, &str, &str), (Kind, usize)> = BTreeMap::new();
    for step in steps {
        counts
            .entry((step.kind.word(), step.action.verb(), step.account.as_str()))
            .or_insert((step.kind, 0))
            .1 += 1;
    }
    for ((_, verb, account), (kind, count)) in counts {
        report.applied.push(format!(
            "{verb} {} ({}) -> {}",
            kind.counted(count),
            plan.name,
            short(account)
        ));
    }
}

/// Apply `plan`: every addition and update that does not have to wait, and the removals when
/// `remove` says the user agreed. Remembers what each account lists now, and logs every
/// change under `source`: `manual` or `watch`.
pub fn execute(rt: &Runtime, plan: &Plan, remove: bool, source: &str) -> Result<Report> {
    let mut report = Report::default();
    // The plan can be older than this moment (someone answered a question in between), and the
    // desktop app may hold a task list now that it did not hold then: that change waits too.
    let (app_open, signed_in) = app_state(rt)?;
    let waits = |step: &Step| {
        step.waits
            || (step.kind == Kind::Task
                && holds_tasks(app_open, signed_in.as_deref(), &step.account))
    };
    let mut run: Vec<&Step> = plan.steps.iter().filter(|step| !waits(step)).collect();
    if remove {
        run.extend(plan.removals.iter().filter(|step| !waits(step)));
    }
    describe(plan, &run, &mut report);
    let waiting = plan
        .steps
        .iter()
        .chain(&plan.removals)
        .filter(|step| waits(step))
        .count();
    if waiting > 0 {
        report.warnings.push(format!(
            "{} for the account the desktop app is open with; quit the app and sync again",
            ui::plural(waiting, "change waits", "changes wait")
        ));
    }
    for (kind, was, were) in [
        (Kind::Chat, "chat was", "chats were"),
        (Kind::Task, "scheduled task was", "scheduled tasks were"),
    ] {
        let pending: BTreeSet<&str> = plan
            .removals
            .iter()
            .filter(|step| step.kind == kind && (!remove || step.waits))
            .map(|step| step.chat.as_str())
            .collect();
        if !pending.is_empty() && !remove {
            report.warnings.push(format!(
                "{} deleted in one account and still listed in another; decide with chatkeep claude sync decide {}, or in the Chatkeep app",
                ui::plural(pending.len(), was, were),
                plan.name
            ));
        }
    }
    report.warnings.extend(plan.task_notes.iter().cloned());
    report.warnings.extend(plan.task_refused.values().cloned());
    if plan.without_transcript > 0 {
        report.warnings.push(format!(
            "skipped {}: no transcript on this machine, so there is nothing to open",
            ui::plural(plan.without_transcript, "chat", "chats")
        ));
    }
    if rt.dry_run {
        return Ok(report);
    }
    let (written, failed) = write_steps(rt, &plan.name, &run, source)?;
    if written.len() < run.len() {
        report.applied.clear();
        describe(plan, &written, &mut report);
    }
    report.warnings.extend(failed);
    remember(rt, plan)?;
    Ok(report)
}

/// How the log names what a line is about: nothing for a chat, as before tasks were synced.
fn log_kind(kind: Kind) -> String {
    match kind {
        Kind::Chat => String::new(),
        Kind::Task => kind.word().to_string(),
    }
}

/// Make the list changes of `run`, and log each one made under `source`. The chats go in one
/// journal entry. Returns the changes that were made, and why a task list was not changed.
fn write_steps<'a>(
    rt: &Runtime,
    name: &str,
    run: &[&'a Step],
    source: &str,
) -> Result<(Vec<&'a Step>, Vec<String>)> {
    let mut warnings = Vec::new();
    let chats: Vec<&Step> = run
        .iter()
        .copied()
        .filter(|step| step.kind == Kind::Chat)
        .collect();
    if !chats.is_empty() {
        write_chats(rt, &chats)?;
    }
    // Each task list on its own, after the chats: one that cannot be written stays as it was,
    // and leaves the chats and the other lists as they are.
    let mut written = chats;
    let mut lists: BTreeMap<&Path, Vec<&Step>> = BTreeMap::new();
    for step in run.iter().copied().filter(|step| step.kind == Kind::Task) {
        lists.entry(step.dest.as_path()).or_default().push(step);
    }
    for steps in lists.into_values() {
        let mut outcome = None;
        let wrote = in_journal(rt, "claude-sync-tasks", |journal| {
            outcome = Some(tasks::write(journal, &steps)?);
            Ok(())
        });
        match (wrote, outcome) {
            (Ok(()), Some((done, left))) => {
                written.extend(done);
                warnings.extend(left);
            }
            (Ok(()), None) => {}
            // The whole error: what went wrong, and what became of the list.
            (Err(err), _) => warnings.push(format!(
                "scheduled tasks of {} were not changed: {err:#}",
                short(&steps[0].account)
            )),
        }
    }
    log_steps(rt, name, &written, source);
    Ok((written, warnings))
}

/// Make the chat list changes of `run` in one journal entry.
fn write_chats(rt: &Runtime, run: &[&Step]) -> Result<()> {
    in_journal(rt, "claude-sync", |journal| {
        for step in run {
            match (&step.action, &step.content) {
                (Action::Remove, _) => journal.stash(&step.dest)?,
                (action, Some((text, modified))) => {
                    if *action == Action::Add {
                        journal.created(&step.dest)?;
                    } else {
                        journal.save(&step.dest)?;
                    }
                    let permissions = fs::metadata(&step.dest).ok().map(|meta| meta.permissions());
                    write_atomic(&step.dest, text.as_bytes())?;
                    if let Some(permissions) = permissions {
                        fs::set_permissions(&step.dest, permissions)?;
                    }
                    // The copy is as old as the entry it came from, so the next sync
                    // does not mistake it for a newer change.
                    fs::File::options()
                        .write(true)
                        .open(&step.dest)
                        .and_then(|file| file.set_modified(*modified))
                        .with_context(|| {
                            format!("failed to set the time of {}", step.dest.display())
                        })?;
                }
                (_, None) => {}
            }
        }
        Ok(())
    })
}

/// Log each change of `run` under `source`.
fn log_steps(rt: &Runtime, name: &str, run: &[&Step], source: &str) {
    if run.is_empty() {
        return;
    }
    let at = chrono::Utc::now().to_rfc3339();
    let entries: Vec<LogEntry> = run
        .iter()
        .map(|step| LogEntry {
            at: at.clone(),
            profile: name.to_string(),
            action: step.action.verb().to_string(),
            chat: step.chat.clone(),
            title: step.title.clone(),
            account: step.account.clone(),
            kind: log_kind(step.kind),
            source: source.to_string(),
            changed: step.changed.clone(),
            times: 1,
        })
        .collect();
    // The changes are made; a log that cannot be written must not undo them.
    if let Err(err) = append_log(&rt.layout.chatkeep_home, &entries) {
        ui::warn(&format!("the sync log was not written: {err:#}"));
    }
}

/// Carry out what the user decided for chats that one account deleted and another still
/// lists. Each of `choices` names a waiting chat by its id or the start of it. A removal for
/// the account the desktop app is open with waits, as in a sync.
pub fn decide(rt: &Runtime, name: &str, choices: &[(String, Choice)]) -> Result<Report> {
    let home = &rt.layout.chatkeep_home;
    let config = load(home)?;
    let profile = selected(&config, Some(name))?.remove(0).1;
    let before = plan(rt, name, &profile)?;
    let pending = before.pending();
    let mut chosen: BTreeMap<String, Choice> = BTreeMap::new();
    for (spec, choice) in choices {
        let exact: Vec<&Pending> = pending.iter().filter(|chat| chat.chat == *spec).collect();
        let matches = if exact.is_empty() && !spec.is_empty() {
            pending
                .iter()
                .filter(|chat| chat.chat.starts_with(spec.as_str()))
                .collect()
        } else {
            exact
        };
        let [found] = matches.as_slice() else {
            return Err(ui::hinted(
                if matches.is_empty() {
                    format!(
                        "no chat or scheduled task {spec:?} waits for a decision in profile {name}"
                    )
                } else {
                    format!(
                        "{spec:?} is the start of more than one chat or scheduled task that waits in profile {name}"
                    )
                },
                format!("Run chatkeep claude sync pending {name} to see what waits."),
            ));
        };
        match chosen.insert(found.chat.clone(), *choice) {
            Some(earlier) if earlier != *choice => {
                bail!("{} got two different decisions", found.chat)
            }
            _ => {}
        }
    }

    let wants = |chat: &str, choice: Choice| chosen.get(chat) == Some(&choice);
    let mut updated = profile.clone();
    for chat in &pending {
        if wants(&chat.chat, Choice::Keep) {
            updated
                .kept
                .entry(chat.chat.clone())
                .or_default()
                .extend(chat.deleted_in.iter().cloned());
        }
        if wants(&chat.chat, Choice::Restore) {
            for account in &chat.deleted_in {
                if let Some(keys) = updated.known.get_mut(account) {
                    keys.remove(&chat.chat);
                }
            }
        }
    }
    let mut after = plan(rt, name, &updated)?;
    // A chat without a transcript here cannot be listed again. A scheduled task cannot be
    // listed for the account the desktop app is open with, nor as a copy the app would not
    // take. Each of them keeps waiting.
    let mut stuck: BTreeMap<&str, usize> = BTreeMap::new();
    let mut refused: Vec<String> = Vec::new();
    for chat in &pending {
        let adds: Vec<&Step> = after
            .steps
            .iter()
            .filter(|step| step.action == Action::Add && step.chat == chat.chat)
            .collect();
        let restorable = adds.iter().any(|step| !step.waits);
        if wants(&chat.chat, Choice::Restore) && !restorable {
            match after.task_refused.get(&chat.chat) {
                Some(why) if adds.is_empty() => refused.push(why.clone()),
                _ => *stuck.entry(chat.kind.word()).or_default() += 1,
            }
            for account in &chat.deleted_in {
                updated
                    .known
                    .entry(account.clone())
                    .or_default()
                    .insert(chat.chat.clone());
            }
        }
    }
    after.profile = updated.clone();

    let mut run: Vec<&Step> = before
        .removals
        .iter()
        .filter(|step| !step.waits && wants(&step.chat, Choice::Remove))
        .collect();
    run.extend(after.steps.iter().filter(|step| {
        step.action == Action::Add && !step.waits && wants(&step.chat, Choice::Restore)
    }));
    let mut report = Report::default();
    describe(&before, &run, &mut report);
    let described = report.applied.len();
    let mut keeps: BTreeMap<(&str, &str), (Kind, usize)> = BTreeMap::new();
    for chat in pending
        .iter()
        .filter(|chat| wants(&chat.chat, Choice::Keep))
    {
        for account in &chat.listed_in {
            keeps
                .entry((chat.kind.word(), account.as_str()))
                .or_insert((chat.kind, 0))
                .1 += 1;
        }
    }
    for ((_, account), (kind, count)) in &keeps {
        report.applied.push(format!(
            "keep {} ({name}) in {}",
            kind.counted(*count),
            short(account)
        ));
    }
    // A task that is put back, but not yet for the account the desktop app is open with.
    let later = pending
        .iter()
        .filter(|chat| {
            wants(&chat.chat, Choice::Restore)
                && after
                    .steps
                    .iter()
                    .any(|step| step.chat == chat.chat && step.action == Action::Add && step.waits)
                && run.iter().any(|step| step.chat == chat.chat)
        })
        .count();
    if later > 0 {
        report.warnings.push(format!(
            "{} put back for the account the desktop app is open with once the app is quit and a sync runs",
            ui::plural(later, "scheduled task is", "scheduled tasks are")
        ));
    }
    let waiting = pending
        .iter()
        .filter(|chat| chat.remove_waits && wants(&chat.chat, Choice::Remove))
        .count();
    if waiting > 0 {
        report.warnings.push(format!(
            "{} for the account the desktop app is open with; quit the app and decide again",
            ui::plural(waiting, "removal waits", "removals wait")
        ));
    }
    if let Some(count) = stuck.get(Kind::Chat.word()) {
        report.warnings.push(format!(
            "{} cannot be put back: no transcript on this machine",
            ui::plural(*count, "chat", "chats")
        ));
    }
    if let Some(count) = stuck.get(Kind::Task.word()) {
        report.warnings.push(format!(
            "{} cannot be put back while the desktop app is open with that account; quit the app and decide again",
            ui::plural(*count, "scheduled task", "scheduled tasks")
        ));
    }
    if !refused.is_empty() {
        report.warnings.push(format!(
            "{} cannot be put back: the desktop app would not take the copy that is left",
            ui::plural(refused.len(), "scheduled task", "scheduled tasks")
        ));
        report.warnings.extend(refused);
    }
    if rt.dry_run {
        return Ok(report);
    }

    let (written, failed) = write_steps(rt, name, &run, "manual")?;
    if written.len() < run.len() {
        let keeps = report.applied.split_off(described);
        report.applied.clear();
        describe(&before, &written, &mut report);
        report.applied.extend(keeps);
    }
    report.warnings.extend(failed);
    let at = chrono::Utc::now().to_rfc3339();
    let entries: Vec<LogEntry> = pending
        .iter()
        .filter(|chat| wants(&chat.chat, Choice::Keep))
        .flat_map(|chat| {
            let at = at.clone();
            chat.listed_in.iter().map(move |account| LogEntry {
                at: at.clone(),
                profile: name.to_string(),
                action: "keep".to_string(),
                chat: chat.chat.clone(),
                title: chat.title.clone(),
                account: account.clone(),
                kind: log_kind(chat.kind),
                source: "manual".to_string(),
                changed: Vec::new(),
                times: 1,
            })
        })
        .collect();
    if !entries.is_empty()
        && let Err(err) = append_log(home, &entries)
    {
        ui::warn(&format!("the sync log was not written: {err:#}"));
    }
    let mut config = load(home)?;
    if let Some(stored) = config.profiles.get_mut(name) {
        stored.known = updated.known.clone();
        stored.kept = updated.kept.clone();
        save(home, &config)?;
    }
    remember(rt, &after)?;
    Ok(report)
}

/// Record what every account of the profile lists now. A chat an account deleted stays on
/// record for it while another account still lists that chat, so it is not added back.
fn remember(rt: &Runtime, plan: &Plan) -> Result<()> {
    let mut now: Vec<BTreeSet<String>> = plan
        .listings
        .iter()
        .map(|(_, dir)| Ok(read_entries(dir)?.into_keys().collect()))
        .collect::<Result<_>>()?;
    // Scheduled tasks are on record as `task:ID`. An account whose task list cannot be read
    // keeps its task records exactly as they were: whether it lists a task or deleted it is
    // not known this time.
    let scheduled = tasks::listed(&plan.listings);
    let empty = BTreeSet::new();
    let mut unread: Vec<usize> = Vec::new();
    let mut carried: BTreeSet<&String> = BTreeSet::new();
    for (index, (account, _)) in plan.listings.iter().enumerate() {
        match scheduled.get(account) {
            Some(list) => now[index].extend(list.keys.iter().cloned()),
            None => {
                unread.push(index);
                let before = plan.profile.known.get(account).unwrap_or(&empty);
                carried.extend(before.iter().filter(|key| tasks::is_task(key)));
            }
        }
    }
    let mut listed: BTreeSet<&String> = now.iter().flatten().collect();
    listed.extend(carried.iter().copied());
    let mut known = BTreeMap::new();
    for (index, (account, _)) in plan.listings.iter().enumerate() {
        let mut keys = now[index].clone();
        // The app could not read this list at the last sync and can now: what it dropped from
        // the list leaves the record, so it goes back like to an account that never had it.
        // What the user chose to keep out of this account stays on record.
        let recovered = plan.profile.task_unreadable.contains(account)
            && scheduled.get(account).is_some_and(|list| !list.broken);
        let kept_out = |key: &String| {
            plan.profile
                .kept
                .get(key)
                .is_some_and(|accounts| accounts.contains(account))
        };
        if let Some(before) = plan.profile.known.get(account) {
            keys.extend(
                before
                    .iter()
                    .filter(|key| {
                        if unread.contains(&index) && tasks::is_task(key) {
                            return true;
                        }
                        listed.contains(key)
                            && !(recovered && tasks::is_task(key) && !kept_out(key))
                    })
                    .cloned(),
            );
        }
        known.insert(account.clone(), keys);
    }
    // Which lists the app could not read at this sync. One that cannot be read at all keeps
    // what was on record.
    let task_unreadable: BTreeSet<String> = plan
        .listings
        .iter()
        .filter(|(account, _)| match scheduled.get(account) {
            Some(list) => list.broken,
            None => plan.profile.task_unreadable.contains(account),
        })
        .map(|(account, _)| account.clone())
        .collect();
    let home = &rt.layout.chatkeep_home;
    let mut config = load(home)?;
    let Some(profile) = config.profiles.get_mut(&plan.name) else {
        return Ok(());
    };
    // A kept chat no account lists anymore has nothing left to keep, and an account that
    // lists it again no longer counts as having deleted it.
    let kept: BTreeMap<String, BTreeSet<String>> = profile
        .kept
        .iter()
        .filter(|(chat, _)| listed.contains(chat))
        .filter_map(|(chat, accounts)| {
            let still: BTreeSet<String> = accounts
                .iter()
                .filter(|account| {
                    plan.listings
                        .iter()
                        .position(|(label, _)| label == *account)
                        .is_some_and(|index| {
                            // A task list that could not be read has not listed it again.
                            !now[index].contains(chat)
                                || (unread.contains(&index) && tasks::is_task(chat))
                        })
                })
                .cloned()
                .collect();
            (!still.is_empty()).then(|| (chat.clone(), still))
        })
        .collect();
    // What the accounts agree on now is what a later change is measured against, together with
    // the accounts that hold it. While they differ (a change waits for the app to quit), the
    // last agreement stands. So it does while an account that listed the task cannot be read:
    // its copy is not known, and once it can be read, a change made elsewhere in the meantime
    // has to stand out against it.
    let mut task_base = profile.task_base.clone();
    task_base.retain(|key, _| listed.contains(key));
    let mut task_agreed = profile.task_agreed.clone();
    task_agreed.retain(|key, _| task_base.contains_key(key));
    for (key, copies) in tasks::shared_now(&plan.listings) {
        if carried.contains(&key) {
            continue;
        }
        let mut held = copies.values();
        if let Some(first) = held.next()
            && held.all(|copy| copy == first)
        {
            task_base.insert(key.clone(), first.clone());
            task_agreed.insert(key, copies.keys().cloned().collect());
        }
    }
    if profile.known != known
        || profile.kept != kept
        || profile.task_base != task_base
        || profile.task_agreed != task_agreed
        || profile.task_unreadable != task_unreadable
    {
        profile.known = known;
        profile.kept = kept;
        profile.task_base = task_base;
        profile.task_agreed = task_agreed;
        profile.task_unreadable = task_unreadable;
        save(home, &config)?;
    }
    Ok(())
}

/// Everything a change to which means a sync may have work: the list entries of every
/// account in a profile, the profiles themselves, whether the desktop app is open, and the
/// account it is open with (a change that waited for that account can go once it switches).
pub fn fingerprint(rt: &Runtime) -> Result<String> {
    let home = &rt.layout.chatkeep_home;
    let config = load(home)?;
    let all = accounts::listings(&rt.layout)?;
    let mut parts = vec![serde_json::to_string(
        &config
            .profiles
            .iter()
            .map(|(name, profile)| (name, &profile.accounts))
            .collect::<Vec<_>>(),
    )?];
    for profile in config.profiles.values() {
        for label in &profile.accounts {
            let Some(listing) = all.iter().find(|listing| &listing.label() == label) else {
                continue;
            };
            let mut files: Vec<String> = fs::read_dir(&listing.dir)
                .map(|items| {
                    items
                        .flatten()
                        .filter_map(|item| {
                            let meta = item.metadata().ok()?;
                            let stamp = meta
                                .modified()
                                .ok()?
                                .duration_since(SystemTime::UNIX_EPOCH)
                                .ok()?
                                .as_millis();
                            Some(format!(
                                "{}:{}:{stamp}",
                                item.file_name().to_string_lossy(),
                                meta.len()
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default();
            files.sort();
            parts.push(format!("{label}={}", files.join(",")));
        }
    }
    let (app_open, signed_in) = app_state(rt)?;
    parts.push(format!("app={app_open}"));
    parts.push(format!("account={}", signed_in.unwrap_or_default()));
    Ok(parts.join("\n"))
}

/// One round of the watcher: sync every profile when something changed since `last`.
/// Additions and updates only; removals always wait for a person. Returns what it did, or
/// `None` when nothing changed.
pub fn watch_round(rt: &Runtime, only: Option<&str>, last: &mut String) -> Result<Option<Report>> {
    let seen = fingerprint(rt)?;
    if seen == *last {
        return Ok(None);
    }
    let config = load(&rt.layout.chatkeep_home)?;
    let mut report = Report::default();
    for (name, profile) in selected(&config, only)? {
        let found = plan(rt, &name, &profile)?;
        let done = execute(rt, &found, false, "watch")?;
        report.applied.extend(done.applied);
        report.warnings.extend(done.warnings);
    }
    // No one reads the watcher's terminal: what it says about scheduled tasks goes in the log,
    // where the same note again only counts up.
    for line in report
        .warnings
        .iter()
        .filter(|line| line.contains("scheduled task"))
    {
        if let Err(err) = log_note(&rt.layout.chatkeep_home, line) {
            ui::warn(&format!("the sync log was not written: {err:#}"));
        }
    }
    // The sync itself changed files; what counts as "last seen" is the state after it.
    *last = fingerprint(rt)?;
    Ok(Some(report))
}
