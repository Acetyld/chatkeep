//! Saved environments of the desktop app, synced next to the chat lists.
//!
//! The desktop app keeps the environments ("session presets") of every account in its page
//! storage; [`crate::claude::environments`] reads and writes them there. The accounts know
//! nothing of each other's presets, so the same environment has another id in every account.
//! The sync matches them by name, trimmed and without regard to case.
//!
//! An environment counts as a chat with the key `env:NAME` everywhere else in the sync: the
//! same record of what each account listed, the same decisions when one account deleted it.
//! Unlike a chat, two accounts can each change their copy since the last sync. chatkeep never
//! settles that on its own: such an environment waits until the user picks a version or keeps
//! the versions apart.
//!
//! Model, effort, chip level and fast mode belong to the place a session starts in, not to
//! the preset: the app keeps one set of them per place and account. A copy for another
//! account therefore sets that place's values there too, and it is never made when that would
//! change another environment of that account without the user saying so.
//!
//! Every write needs the desktop app quit, as the app holds the page storage while it runs.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Mutex;

use super::{Action, Holding, Item, ItemAccount, Kind, Matching, Step, differing, short};
use crate::claude::Runtime;
use crate::claude::environments::{
    self as page, AccountChange, AppCheck, Lookup, MAX_PRESETS, PlaceDefaults, Refusal, StoreRead,
};
use crate::ui;

const PREFIX: &str = "env:";

/// What belongs to one account: the preset's own id, and when it was made and last used there.
const ACCOUNT_BOUND: [&str; 3] = ["id", "createdAt", "lastUsedAt"];

/// The key an environment has among the chats of a profile.
pub fn key(name: &str) -> String {
    format!("{PREFIX}{}", page::name_key(name))
}

/// What a profile records about environments. It lives in its own file, as the task records
/// do, so a chatkeep from before environments were synced does not lose it. Accounts are in
/// here by their id, not by profile member: the members of one account share its environments.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Environments {
    /// Per account, the environments it listed after the last sync, each with the id of its
    /// preset there. One that is in here and no longer listed was deleted in that account; a
    /// preset whose id is in here under another name was renamed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub known: BTreeMap<String, BTreeMap<String, String>>,
    /// Environments the user chose to keep though an account deleted them, each with the
    /// accounts that had deleted it then.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub kept: BTreeMap<String, BTreeSet<String>>,
    /// Per environment, what every account that listed it agreed on at the last sync. A copy
    /// that differs from it was changed since.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub base: BTreeMap<String, Value>,
    /// Per environment, the accounts that held it as `base` has it when that was recorded.
    /// Only one of them can have changed it since; another account's copy never was that one.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agreed: BTreeMap<String, BTreeSet<String>>,
    /// Environments the user keeps apart: per account, the version it held then. While every
    /// one of them still holds exactly that, nothing is asked or changed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub apart: BTreeMap<String, BTreeMap<String, Value>>,
    /// What the watcher logged about environments last, so it logs each state once.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub noted: BTreeSet<String>,
    /// Environments whose model, effort, chip level or fast mode changed in an account
    /// because the user picked a version of another environment in the same folder, each
    /// with the fields that changed. Nobody decided that change for this environment, so it
    /// is not carried to other accounts as if it were an edit: it waits for a choice until
    /// every account holds one version of it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub touched: BTreeMap<String, Vec<String>>,
    /// The version the user picks in a decision, per environment: the preset of an account
    /// that holds it. Only a decision sets it, and it is never stored.
    #[serde(skip)]
    pub(super) chosen: BTreeMap<String, Value>,
}

impl Environments {
    pub(super) fn is_empty(&self) -> bool {
        self.known.is_empty()
            && self.kept.is_empty()
            && self.base.is_empty()
            && self.agreed.is_empty()
            && self.apart.is_empty()
            && self.noted.is_empty()
            && self.touched.is_empty()
    }

    /// The records of the accounts `members` name. An account that left the profile takes its
    /// records along.
    pub(super) fn within(mut self, members: &[String]) -> Self {
        let ids: BTreeSet<&str> = members.iter().map(|member| short(member)).collect();
        self.known.retain(|id, _| ids.contains(id.as_str()));
        for accounts in self.kept.values_mut() {
            accounts.retain(|id| ids.contains(id.as_str()));
        }
        self.kept.retain(|_, accounts| !accounts.is_empty());
        for accounts in self.agreed.values_mut() {
            accounts.retain(|id| ids.contains(id.as_str()));
        }
        for versions in self.apart.values_mut() {
            versions.retain(|id, _| ids.contains(id.as_str()));
        }
        self.apart.retain(|_, versions| !versions.is_empty());
        self
    }

    /// Forget what the accounts agreed on. After that, copies that differ wait for a choice
    /// instead of one of them counting as the change.
    pub(super) fn forget_agreements(&mut self) {
        self.base.clear();
        self.agreed.clear();
    }
}

/// The account ids of `members`, in order and without repeats.
pub(super) fn ids(members: &[String]) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for member in members {
        let id = short(member);
        if !found.iter().any(|known| known == id) {
            found.push(id.to_string());
        }
    }
    found
}

/// What an environment looks like, as `claude sync pending` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    pub name: String,
    /// The kind of place a session runs in: `local` for a folder on this machine, `ssh` for
    /// one on another.
    pub target: Option<String>,
    pub cwd: Option<String>,
    /// More folders a session may use.
    pub folders: Vec<String>,
    /// Per folder, in the order the app keeps them: whether a session works in a worktree of
    /// it, and on which branch.
    pub folder_settings: Vec<(String, FolderSetting)>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub worktree: Option<bool>,
    pub fast_mode: Option<bool>,
    /// When a session last started with it, in milliseconds since 1970: for a version several
    /// accounts hold, the newest.
    pub last_used: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderSetting {
    pub worktree: Option<bool>,
    pub branch: Option<String>,
}

/// One version of an environment whose accounts disagree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// `account/organization` of every account that holds it.
    pub accounts: Vec<String>,
    pub summary: Summary,
    /// The ids of those accounts.
    pub(super) ids: Vec<String>,
    /// The version itself: the preset without what belongs to one account.
    pub(super) shared: Value,
    /// The preset of one account that holds it, to copy from.
    pub(super) preset: Value,
}

/// An environment whose accounts hold different versions, or that cannot be copied to an
/// account without changing another environment there. It waits until the user picks a
/// version or keeps the versions apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// `env:NAME`, to pass to `claude sync decide`.
    pub key: String,
    /// The name, as the version used last spells it.
    pub title: String,
    /// The accounts held one version at an earlier sync and changed it differently since.
    pub agreed_before: bool,
    /// The desktop app is open, so a version picked now cannot be written yet.
    pub waits: bool,
    /// What is not the same in every version: `name`, `target`, `cwd`, `folders`,
    /// `folder_settings`, `model`, `effort`, `worktree`, `fast_mode`, and `other` for a field
    /// the summary does not show.
    pub differs: Vec<String>,
    /// The version used last first; one never used last.
    pub versions: Vec<Version>,
    /// The names of other environments, in any account of the profile, whose model, effort,
    /// chip level or fast mode would change when one of the versions is picked: they start in
    /// the same folder as that version in an account that would get it, and the app keeps
    /// those values once per folder.
    pub also_changes: Vec<String>,
    /// The members of every account that deleted it, which a pick does not give it back to.
    pub deleted_in: Vec<String>,
    /// Every account of the profile, with its members and how it stands to this
    /// environment: it holds version N, misses it (a pick gives it the version), deleted it,
    /// or cannot be read, and then whether it listed it at the last sync. A pick writes to
    /// every account that can be read and did not delete it, so this says where it writes.
    pub(super) standing: Vec<Value>,
    /// For each environment in `also_changes`: per version that would change it, the account
    /// it is in and the model, effort, chip level and fast mode it holds now, which a pick of
    /// that version overwrites.
    pub(super) also_values: Vec<Value>,
}

impl Conflict {
    /// What this conflict is, in a short text that changes whenever anything changes that
    /// could change what a pick or keeping the versions apart does, or what `claude sync
    /// pending` showed of it: every version with all its settings as the accounts have to
    /// agree on them, which accounts hold it, the order of the versions, `differs`,
    /// `also_changes` with the values a pick overwrites there, `waits`, `agreed_before`, who
    /// deleted it, and how every account of the profile stands to it (so also which accounts
    /// a pick writes to). When a version was last used only counts through that order: it
    /// changes each time a session starts, and does not change what a choice does. Objects
    /// count with their fields in any order, and so do the accounts of one version, those
    /// that deleted it, and the accounts of the profile.
    pub fn fingerprint(&self) -> String {
        let sorted = |names: &[String]| {
            let mut names = names.to_vec();
            names.sort();
            names
        };
        let versions: Vec<Value> = self
            .versions
            .iter()
            .map(|version| {
                json!({
                    "accounts": sorted(&version.accounts),
                    "settings": version.shared,
                })
            })
            .collect();
        let whole = canonical(&json!({
            "key": self.key,
            "title": self.title,
            "agreed_before": self.agreed_before,
            "waits": self.waits,
            "differs": self.differs,
            "also_changes": sorted(&self.also_changes),
            "deleted_in": sorted(&self.deleted_in),
            "versions": versions,
            "standing": sorted_values(&self.standing),
            "also_values": sorted_values(&self.also_values),
        }));
        Sha256::digest(whole.to_string().as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// The version `account` holds: an `account/organization` of the versions, an account id,
    /// or with [`Matching::Start`] the start of one.
    pub fn version_of(&self, account: &str, matching: Matching) -> Result<usize> {
        // Exact takes an account as it is given, as it takes every ID and KEY.
        let wanted = match matching {
            Matching::Start => account.trim(),
            Matching::Exact => account,
        };
        if wanted.is_empty() {
            bail!("name the account whose version of {} to use", self.title);
        }
        if let Some(at) = self
            .versions
            .iter()
            .position(|version| version.accounts.iter().any(|member| member == wanted))
        {
            return Ok(at);
        }
        let found: Vec<(usize, &String)> = self
            .versions
            .iter()
            .enumerate()
            .flat_map(|(at, version)| {
                version
                    .ids
                    .iter()
                    .filter(|id| match matching {
                        Matching::Start => id.starts_with(wanted),
                        Matching::Exact => id.as_str() == wanted,
                    })
                    .map(move |id| (at, id))
            })
            .collect();
        match found.as_slice() {
            [(at, _)] => Ok(*at),
            [] => Err(ui::hinted(
                format!(
                    "no account {wanted} holds a version of environment {}",
                    self.title
                ),
                format!(
                    "Pass one of: {}.",
                    self.versions
                        .iter()
                        .flat_map(|version| version.accounts.iter().map(String::as_str))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )),
            _ => bail!(
                "{wanted} matches several accounts that hold environment {}: {}",
                self.title,
                found
                    .iter()
                    .map(|(_, id)| id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }

    /// What this conflict is right now, in a few characters: a new note is due when it
    /// changes.
    pub(super) fn state(&self) -> String {
        let versions: Vec<(&Vec<String>, &Value)> = self
            .versions
            .iter()
            .map(|version| (&version.ids, &version.shared))
            .collect();
        let text = serde_json::to_string(&versions).unwrap_or_default();
        format!("{}:{:x}", self.key, md5::compute(text))
    }
}

/// The lists a plan was made from: per account id, its presets as the app stores them. A
/// write is only made while they still are what the store holds.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Seen(Vec<(String, Vec<Value>)>);

/// What brings the environments of a profile in step. Nothing is written.
#[derive(Debug, Default)]
pub struct EnvironmentPlan {
    /// Additions and updates.
    pub steps: Vec<Step>,
    /// Environments that were deleted in another account. They only go after a yes.
    pub removals: Vec<Step>,
    /// Per environment in `removals`, the members of every account that deleted it.
    pub deleted: BTreeMap<String, Vec<String>>,
    pub conflicts: Vec<Conflict>,
    /// Why the environments of some accounts, or some environments, were left alone.
    pub notes: Vec<String>,
    /// Per environment in `removals`, the version still listed.
    pub summaries: BTreeMap<String, Summary>,
    /// What the plan was made from.
    pub seen: Option<Seen>,
    /// Two versions the user picked that cannot both hold in one account, in words.
    pub clash: Option<String>,
    /// The other environments a picked version changes along with it. Each has an update
    /// among `steps`.
    pub also: Vec<Also>,
    /// Every environment an account lists, with how each account holds it.
    pub items: Vec<Item>,
    /// Why the app's store of environments cannot be used now, so none are listed.
    pub unreadable: Option<String>,
    /// The environments whose versions the user keeps apart, and none of them changed since.
    apart: BTreeSet<String>,
    /// The environments one account renamed that the plan renames in the other accounts too:
    /// the new key, with the old one.
    renamed: BTreeMap<String, String>,
}

/// An environment whose model, effort, chip level or fast mode changes in one account
/// because a version of another environment in the same folder was picked for that account.
#[derive(Debug, Clone)]
pub struct Also {
    /// The environment that changes along, and the first profile member of the account.
    pub key: String,
    pub account: String,
    /// The fields that change, as a conflict's `differs` names them.
    pub fields: Vec<String>,
    /// What happens, in a sentence for the report.
    pub line: String,
}

/// One account of the profile, with the members that name it. Members of one account share
/// its environments.
#[derive(Debug, Clone)]
struct Account {
    id: String,
    members: Vec<String>,
}

impl Account {
    fn named(&self) -> String {
        self.members.join(", ")
    }
}

/// The accounts of a profile, in the order of its members.
fn accounts(listings: &[(String, PathBuf)]) -> Vec<Account> {
    let mut found: Vec<Account> = Vec::new();
    for (member, _) in listings {
        let id = short(member);
        match found.iter_mut().find(|account| account.id == id) {
            Some(account) => account.members.push(member.clone()),
            None => found.push(Account {
                id: id.to_string(),
                members: vec![member.clone()],
            }),
        }
    }
    found
}

/// One preset as an account lists it, in the form the app stores it: with the model, effort,
/// chip level and fast mode of its place.
#[derive(Debug, Clone)]
struct Preset {
    id: String,
    name: String,
    json: Value,
}

impl Preset {
    fn shared(&self) -> Value {
        shared(&self.json)
    }

    fn last_used(&self) -> Option<i64> {
        millis(self.json.get("lastUsedAt"))
    }
}

/// `values`, each with its fields in name order, in the order of how they are written: a
/// list whose order means nothing is written alike in any order.
fn sorted_values(values: &[Value]) -> Vec<Value> {
    let mut found: Vec<Value> = values.iter().map(canonical).collect();
    found.sort_by_cached_key(Value::to_string);
    found
}

/// `value` with the fields of every object in name order, so two values that only differ in
/// that order are written alike.
fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut names: Vec<&String> = object.keys().collect();
            names.sort();
            Value::Object(
                names
                    .into_iter()
                    .map(|name| (name.clone(), canonical(&object[name])))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        other => other.clone(),
    }
}

/// What every account has to agree on: the preset without what belongs to one account.
fn shared(preset: &Value) -> Value {
    let mut preset = preset.clone();
    if let Some(object) = preset.as_object_mut() {
        for key in ACCOUNT_BOUND {
            object.shift_remove(key);
        }
    }
    preset
}

fn millis(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    value.as_i64().or_else(|| {
        value
            .as_f64()
            .filter(|number| number.is_finite())
            .map(|number| number as i64)
    })
}

fn name_of(preset: &Value) -> &str {
    preset
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// The place a preset starts a session in, as the app names it.
fn place_of(preset: &Value) -> Option<String> {
    preset.get("target").and_then(page::place_key)
}

/// The model, effort, chip level and fast mode a preset carries. They are the ones of its
/// place.
fn place_values(preset: &Value) -> PlaceDefaults {
    let settings = preset.get("settings");
    let text = |key: &str| {
        settings
            .and_then(|settings| settings.get(key))
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    };
    PlaceDefaults {
        model_id: text("modelId"),
        effort: text("effort"),
        chip_level: text("chipLevel"),
        fast_mode: settings
            .and_then(|settings| settings.get("fastMode"))
            .and_then(Value::as_bool),
    }
}

/// One account's environments, as far as chatkeep can use them.
#[derive(Debug, Clone)]
struct Held {
    /// By key.
    presets: BTreeMap<String, Preset>,
    /// The whole list as the app stores it, to tell later whether it changed.
    stored: Vec<Value>,
    /// Names the account's cloud environments have. The app keeps a name once per account.
    taken: BTreeSet<String>,
}

/// One account's environments, or why they are left alone this time, in words for the report.
type Listed = std::result::Result<Held, String>;

fn listed(store: &page::Store, id: &str) -> Listed {
    let state = match store.account(id) {
        Lookup::Absent => {
            return Err(
                "has no environments in the Claude app yet; open the app with that account once"
                    .to_string(),
            );
        }
        Lookup::NotUnderstood(why) => {
            return Err(format!(
                "has environments in a form chatkeep does not know ({why})"
            ));
        }
        Lookup::Known(state) => state,
    };
    let (stored, _) = state.as_stored();
    let mut presets = BTreeMap::new();
    for preset in &stored {
        // A list with such a preset cannot be written back as it is, so it is not touched.
        if let Some(reason) = page::preset_problem(preset) {
            return Err(format!(
                "has an environment the Claude app would drop ({reason})"
            ));
        }
        let id = preset.get("id").and_then(Value::as_str).unwrap_or_default();
        let name = name_of(preset);
        let earlier = presets.insert(
            key(name),
            Preset {
                id: id.to_string(),
                name: name.to_string(),
                json: preset.clone(),
            },
        );
        if earlier.is_some() {
            return Err(format!("lists two environments named {}", name.trim()));
        }
    }
    Ok(Held {
        presets,
        stored,
        taken: store.taken_names.get(id).cloned().unwrap_or_default(),
    })
}

/// The last read of the store, with the folder it is in and the stamp of the files it was
/// made from. The watcher plans a sync whenever a chat list changes, and each plan needs the
/// environments; while the store's files are the same, the store is not copied again. The
/// stamp changes whenever the app writes anything to its page storage, which is far more
/// often than the environments change, so this saves the copy only between such writes.
static LAST_READ: Mutex<Option<(PathBuf, String, StoreRead)>> = Mutex::new(None);

fn read_store(rt: &Runtime) -> Result<StoreRead> {
    let folder = rt.layout.desktop_dir.clone().unwrap_or_default();
    let stamp = page::stamp(&rt.layout);
    if !stamp.is_empty()
        && let Ok(last) = LAST_READ.lock()
        && let Some((known, at, read)) = last.as_ref()
        && *known == folder
        && *at == stamp
    {
        return Ok(read.clone());
    }
    let read = page::read(rt)?;
    // Only a read whose files did not change under it stands for that stamp.
    if !stamp.is_empty()
        && page::stamp(&rt.layout) == stamp
        && let Ok(mut last) = LAST_READ.lock()
    {
        *last = Some((folder, stamp, read.clone()));
    }
    Ok(read)
}

/// What the store holds for the accounts of a profile.
enum Found {
    /// The app keeps no environments on this computer.
    NoStore,
    /// Nothing can be used now, and why, in words for the report. With whether the store is
    /// known to hold environments of these accounts.
    Unusable(String, bool),
    /// What each account of the profile lists.
    Usable(Vec<Listed>),
}

fn find(rt: &Runtime, accounts: &[Account]) -> Found {
    match read_store(rt) {
        Ok(StoreRead::NoStore) => Found::NoStore,
        Ok(StoreRead::Store(store)) if !store.known_form => Found::Unusable(
            "the Claude app keeps them in a form this chatkeep does not know (claude.ai may have changed how it stores them); look for a newer chatkeep"
                .to_string(),
            accounts.iter().any(|account| match store.account(&account.id) {
                Lookup::Known(state) => !state.presets.is_empty(),
                Lookup::NotUnderstood(_) => true,
                Lookup::Absent => false,
            }),
        ),
        Ok(StoreRead::Store(store)) => Found::Usable(
            accounts
                .iter()
                .map(|account| listed(&store, &account.id))
                .collect(),
        ),
        Err(err) => Found::Unusable(
            format!("the Claude app's storage cannot be read right now ({err:#})"),
            false,
        ),
    }
}

/// The accounts of a profile, what each lists now, and what the profile recorded.
struct Lists<'a> {
    accounts: Vec<Account>,
    listed: Vec<Listed>,
    records: &'a Environments,
}

/// How the versions of one environment stand.
enum Outcome<'a> {
    /// Every account that lists it is to hold the version of this preset.
    Settled(&'a Value),
    /// The user picked this version in a decision.
    Chosen(&'a Value),
    /// The accounts hold different versions, and nothing says which one counts.
    Differs,
    /// The user keeps the versions apart, and none of them changed since.
    Apart,
}

impl Lists<'_> {
    fn readable(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.accounts.len()).filter(|index| self.listed[*index].is_ok())
    }

    fn held(&self, index: usize) -> Option<&Held> {
        self.listed[index].as_ref().ok()
    }

    fn holds(&self, index: usize, key: &str) -> Option<&Preset> {
        self.held(index)?.presets.get(key)
    }

    fn holders(&self, key: &str) -> Vec<(usize, &Preset)> {
        self.readable()
            .filter_map(|index| Some((index, self.holds(index, key)?)))
            .collect()
    }

    /// Whether account `index` listed `key` at the last sync.
    fn recorded(&self, index: usize, key: &str) -> bool {
        self.records
            .known
            .get(&self.accounts[index].id)
            .is_some_and(|keys| keys.contains_key(key))
    }

    /// An account that cannot be read now listed `key` at the last sync. It may still hold it
    /// or may have deleted it, so until it can be read the environment is handed to no one.
    fn unsure(&self, key: &str) -> bool {
        (0..self.accounts.len())
            .any(|index| self.listed[index].is_err() && self.recorded(index, key))
    }

    /// Whether every account in `holders` held the version the profile last agreed on.
    fn agreed_before(&self, key: &str, holders: &[(usize, &Preset)]) -> bool {
        let records = self.records;
        records.base.contains_key(key)
            && records.agreed.get(key).is_some_and(|agreed| {
                holders
                    .iter()
                    .all(|(index, _)| agreed.contains(&self.accounts[*index].id))
            })
    }

    /// Which version the accounts that list `key` are to hold.
    fn outcome<'s>(&'s self, key: &str, holders: &[(usize, &'s Preset)]) -> Outcome<'s> {
        let records = self.records;
        if let Some(chosen) = records.chosen.get(key) {
            return Outcome::Chosen(chosen);
        }
        let Some((_, first)) = holders.first() else {
            return Outcome::Differs;
        };
        let copies: Vec<Value> = holders.iter().map(|(_, preset)| preset.shared()).collect();
        if let Some(apart) = records.apart.get(key) {
            let holds = holders.len() == apart.len()
                && holders
                    .iter()
                    .zip(&copies)
                    .all(|((index, _), copy)| apart.get(&self.accounts[*index].id) == Some(copy));
            if holds {
                return Outcome::Apart;
            }
        }
        if copies.iter().all(|copy| *copy == copies[0]) {
            return Outcome::Settled(&first.json);
        }
        // Kept apart before and changed since: asked again, whatever was agreed before that.
        if records.apart.contains_key(key) {
            return Outcome::Differs;
        }
        let (Some(base), Some(agreed)) = (records.base.get(key), records.agreed.get(key)) else {
            return Outcome::Differs;
        };
        let mut changed: Option<usize> = None;
        for (at, (index, _)) in holders.iter().enumerate() {
            if copies[at] == *base {
                continue;
            }
            // Only an account that held the agreed copy can have changed it. Another
            // account's copy was made on its own, under the same name: nothing says it
            // should win, or lose.
            if !agreed.contains(&self.accounts[*index].id) {
                return Outcome::Differs;
            }
            match changed {
                Some(earlier) if copies[earlier] != copies[at] => return Outcome::Differs,
                Some(_) => {}
                None => changed = Some(at),
            }
        }
        match changed {
            Some(at) => Outcome::Settled(&holders[at].1.json),
            None => Outcome::Differs,
        }
    }

    /// Whether the other accounts follow account `renamer` in renaming `old` to `new`: each
    /// still holds `old` as the accounts agreed on it at the last sync, or never had it, and
    /// none holds or held `new`.
    fn follows(&self, old: &str, new: &str, renamer: usize) -> bool {
        let records = self.records;
        if self.unsure(old) || self.unsure(new) {
            return false;
        }
        let decided = |key: &str| {
            records.apart.contains_key(key)
                || records.chosen.contains_key(key)
                || records.kept.contains_key(key)
                || records.touched.contains_key(key)
        };
        if decided(old) || decided(new) {
            return false;
        }
        let Some(base) = records.base.get(old) else {
            return false;
        };
        let mut renamed = false;
        for index in self.readable().filter(|index| *index != renamer) {
            if self.holds(index, new).is_some() || self.recorded(index, new) {
                return false;
            }
            match self.holds(index, old) {
                Some(own) if own.shared() == *base => renamed = true,
                Some(_) => return false,
                None if self.recorded(index, old) => return false,
                None => {}
            }
        }
        renamed
    }

    /// Whether every account that can be read holds one and the same version of `key`,
    /// apart from the accounts that deleted it.
    fn everywhere_equal(&self, key: &str) -> bool {
        if self.unsure(key) {
            return false;
        }
        let holders = self.holders(key);
        let Some((_, first)) = holders.first() else {
            return false;
        };
        let wanted = first.shared();
        self.readable().all(|index| match self.holds(index, key) {
            Some(own) => own.shared() == wanted,
            None => self.recorded(index, key),
        })
    }

    /// The other environments whose place values change when one of `versions` of `key` is
    /// picked: in each account that would get the version, the ones that start in the same
    /// place with other values. The names of [`Lists::also_values`].
    fn also_changes(&self, key: &str, versions: &[Version]) -> Vec<String> {
        let names: BTreeSet<String> = self
            .also_values(key, versions)
            .iter()
            .filter_map(|found| found["name"].as_str().map(str::to_string))
            .collect();
        names.into_iter().collect()
    }

    /// How every account of the profile stands to `key`, with its id and members: `version
    /// N` (it holds that one of `versions`), `missing` (it can be read and does not hold it,
    /// so a pick gives it the version), `deleted` (it listed it at the last sync and no longer
    /// does), or `unreadable`, `unreadable, recorded` when it listed it at the last sync.
    fn standing(&self, key: &str, versions: &[Version]) -> Vec<Value> {
        self.accounts
            .iter()
            .enumerate()
            .map(|(index, account)| {
                let recorded = self.recorded(index, key);
                let state = match self.held(index) {
                    None if recorded => "unreadable, recorded".to_string(),
                    None => "unreadable".to_string(),
                    Some(held) => match held.presets.get(key) {
                        Some(own) => {
                            let copy = own.shared();
                            match versions.iter().position(|version| version.shared == copy) {
                                Some(at) => format!("version {at}"),
                                None => "another version".to_string(),
                            }
                        }
                        None if recorded => "deleted".to_string(),
                        None => "missing".to_string(),
                    },
                };
                json!({"account": account.id, "members": account.members, "state": state})
            })
            .collect()
    }

    /// For each environment [`Lists::also_changes`] names: per version and per account that
    /// would get it, the values the environment holds now and a pick overwrites.
    fn also_values(&self, key: &str, versions: &[Version]) -> Vec<Value> {
        let mut found = Vec::new();
        for (at, version) in versions.iter().enumerate() {
            let place = place_of(&version.preset);
            let values = place_values(&version.preset);
            for index in self.readable() {
                let Some(held) = self.held(index) else {
                    continue;
                };
                match held.presets.get(key) {
                    Some(own) if own.shared() == version.shared => continue,
                    None if self.recorded(index, key) => continue,
                    _ => {}
                }
                for (other, preset) in &held.presets {
                    let now = place_values(&preset.json);
                    if other.as_str() == key
                        || place.is_none()
                        || place_of(&preset.json) != place
                        || now == values
                    {
                        continue;
                    }
                    found.push(json!({
                        "version": at,
                        "account": self.accounts[index].id,
                        "name": preset.name,
                        "values": {
                            "model": now.model_id,
                            "effort": now.effort,
                            "chip_level": now.chip_level,
                            "fast_mode": now.fast_mode,
                        },
                    }));
                }
            }
        }
        found
    }

    /// The members of every account that can be read and deleted `key`: it listed it at the
    /// last sync and no longer does.
    fn deleted_members(&self, key: &str) -> Vec<String> {
        self.readable()
            .filter(|index| self.holds(*index, key).is_none() && self.recorded(*index, key))
            .flat_map(|index| self.accounts[index].members.iter().cloned())
            .collect()
    }

    /// The versions the accounts in `holders` hold, the one used last first.
    fn versions(&self, holders: &[(usize, &Preset)]) -> Vec<Version> {
        let mut found: Vec<Version> = Vec::new();
        for (index, preset) in holders {
            let account = &self.accounts[*index];
            let copy = preset.shared();
            match found.iter_mut().find(|version| version.shared == copy) {
                Some(version) => {
                    version.accounts.extend(account.members.iter().cloned());
                    version.ids.push(account.id.clone());
                    version.summary.last_used = version.summary.last_used.max(preset.last_used());
                }
                None => found.push(Version {
                    accounts: account.members.clone(),
                    summary: summary(&preset.json, preset.last_used()),
                    ids: vec![account.id.clone()],
                    shared: copy,
                    preset: preset.json.clone(),
                }),
            }
        }
        found.sort_by_key(|version| {
            (
                version.summary.last_used.is_none(),
                std::cmp::Reverse(version.summary.last_used),
            )
        });
        found
    }

    /// Every environment an account lists, with how each member of `listings` holds it. The
    /// version shown is the one the accounts are to hold, as [`Lists::outcome`] decides it;
    /// while nothing decides one, the version used last. An environment in `apart` is kept
    /// apart.
    ///
    /// An environment the plan renames in the other accounts is one item, under its new key:
    /// an account that still holds it under the old name holds another version of it.
    fn items(
        &self,
        listings: &[(String, PathBuf)],
        apart: &BTreeSet<String>,
        renamed: &BTreeMap<String, String>,
    ) -> Vec<Item> {
        let keys: BTreeSet<&String> = self
            .listed
            .iter()
            .flatten()
            .flat_map(|held| held.presets.keys())
            .collect();
        let old_keys: BTreeSet<&String> = renamed.values().collect();
        let mut found = Vec::new();
        for key in keys.into_iter().filter(|key| !old_keys.contains(key)) {
            let old = renamed.get(key);
            let holders = self.holders(key);
            let versions = self.versions(&holders);
            let wanted = match self.outcome(key, &holders) {
                Outcome::Settled(version) | Outcome::Chosen(version) => {
                    let wanted = shared(version);
                    versions.iter().find(|found| found.shared == wanted)
                }
                Outcome::Differs | Outcome::Apart => None,
            };
            let Some(shown) = wanted.or(versions.first()) else {
                continue;
            };
            let accounts = listings
                .iter()
                .map(|(member, _)| {
                    let index = self
                        .accounts
                        .iter()
                        .position(|account| account.id == short(member));
                    let holding = match index.map(|index| (index, self.held(index))) {
                        None | Some((_, None)) => Holding::Unknown,
                        Some((index, Some(_))) => match self.holds(index, key) {
                            Some(own) if own.shared() == shown.shared => Holding::Listed,
                            Some(_) => Holding::Differs,
                            None if old.is_some_and(|old| self.holds(index, old).is_some()) => {
                                Holding::Differs
                            }
                            None => Holding::Missing,
                        },
                    };
                    ItemAccount::holding(member, holding)
                })
                .collect();
            let mut item = Item::found(
                Kind::Environment,
                key.clone(),
                shown.summary.name.clone(),
                accounts,
            );
            item.environment = Some(shown.summary.clone());
            item.apart = apart.contains(key);
            item.renamed_from = old.cloned();
            found.push(item);
        }
        found
    }
}

/// The warning for `count` environment changes that wait for the desktop app to quit.
pub(super) fn wait_warning(count: usize) -> Option<String> {
    (count > 0).then(|| {
        format!(
            "{} until the Claude app is quit; sync again then",
            ui::plural(
                count,
                "environment change waits",
                "environment changes wait"
            )
        )
    })
}

/// Work out what brings the environments of the profile `name` in step. `listings` are the
/// members of the profile. Nothing is written.
pub fn plan(
    rt: &Runtime,
    name: &str,
    listings: &[(String, PathBuf)],
    records: &Environments,
    records_error: Option<&str>,
) -> EnvironmentPlan {
    let mut plan = EnvironmentPlan::default();
    let accounts = accounts(listings);
    // Members of one account share its environments, so one account has nothing to sync.
    if accounts.len() < 2 {
        return plan;
    }
    let recorded = accounts.iter().any(|account| {
        records
            .known
            .get(&account.id)
            .is_some_and(|keys| !keys.is_empty())
    });
    let listed = match find(rt, &accounts) {
        Found::NoStore => return plan,
        Found::Unusable(why, holds) => {
            if recorded || holds {
                plan.notes.push(format!("environments left alone: {why}"));
            }
            plan.unreadable = Some(why);
            return plan;
        }
        Found::Usable(listed) => listed,
    };
    let in_store = listed.iter().flatten().any(|held| !held.stored.is_empty());
    let lists = Lists {
        accounts,
        listed,
        records,
    };
    // Without any environment in the profile nothing is held back, so there is nothing to say.
    if !recorded && !in_store && records_error.is_none() {
        return plan;
    }
    // Without the record of what each account listed, nothing tells a deleted environment
    // from a new one, or a changed one from an old one: they wait until it can be read.
    if let Some(why) = records_error {
        if in_store {
            plan.notes.push(format!("environments left alone: {why}"));
        }
        plan.items = lists.items(listings, &plan.apart, &plan.renamed);
        return plan;
    }
    // What keeps a write from starting now. The app holds the storage while it runs, so that
    // passes; anything else is told and nothing is planned.
    let waits = match page::busy(rt) {
        None => false,
        Some(refusal) if refusal.passes() => true,
        Some(refusal) => {
            plan.notes
                .push(format!("environments left alone: {refusal}"));
            plan.items = lists.items(listings, &plan.apart, &plan.renamed);
            return plan;
        }
    };
    for (account, listed) in lists.accounts.iter().zip(&lists.listed) {
        if let Err(why) = listed {
            plan.notes.push(format!(
                "environments of {} left alone: the account {why}",
                account.named()
            ));
        }
    }
    plan.seen = Some(Seen(
        lists
            .accounts
            .iter()
            .zip(&lists.listed)
            .filter_map(|(account, listed)| {
                Some((account.id.clone(), listed.as_ref().ok()?.stored.clone()))
            })
            .collect(),
    ));
    let mut planner = Planner {
        lists: &lists,
        profile: name,
        waits,
        now: chrono::Utc::now().timestamp_millis(),
        drafts: Vec::new(),
        plan,
    };
    let renamed = planner.renames();
    planner.rest(&renamed);
    planner.settle();
    let mut plan = planner.plan;
    // A rename is one only while a step of it is left: settling may drop every one of them
    // (a cloud environment of that name, a clash in a folder).
    let renaming: BTreeSet<&String> = plan
        .steps
        .iter()
        .filter(|step| step.kind == Kind::Environment)
        .map(|step| &step.chat)
        .collect();
    let renamed: BTreeMap<String, String> = std::mem::take(&mut plan.renamed)
        .into_iter()
        .filter(|(new, _)| renaming.contains(new))
        .collect();
    plan.renamed = renamed;
    plan.items = lists.items(listings, &plan.apart, &plan.renamed);
    plan
}

/// A change to one account's list that is not final yet: it is dropped when it cannot be
/// made without changing another environment of that account.
struct Draft {
    index: usize,
    key: String,
    action: Action,
    title: String,
    /// The preset as the account lists it afterwards.
    preset: Value,
    /// The id of the preset it replaces; none for an addition.
    replaces: Option<String>,
    /// The key the replaced preset has now: another one than `key` for a rename.
    from: Option<String>,
    /// The user picked this version, so it goes whatever it changes.
    forced: bool,
    changed: Vec<String>,
}

/// Why a draft cannot be made: the environment in the same account that starts in the same
/// place with other values.
struct Clash {
    key: String,
    index: usize,
    action: Action,
    title: String,
    other: String,
    fields: Vec<String>,
}

struct Planner<'a> {
    lists: &'a Lists<'a>,
    profile: &'a str,
    /// The desktop app runs, or something else holds its storage: every write waits.
    waits: bool,
    /// The time a new copy is made and last used at, in milliseconds since 1970.
    now: i64,
    drafts: Vec<Draft>,
    plan: EnvironmentPlan,
}

impl Planner<'_> {
    fn step(&self, index: usize, action: Action, key: &str, title: &str, preset: Value) -> Step {
        Step {
            kind: Kind::Environment,
            action,
            chat: key.to_string(),
            title: title.to_string(),
            // The first member names the account; the others share its environments.
            account: self.lists.accounts[index].members[0].clone(),
            dest: PathBuf::new(),
            content: None,
            task: None,
            seen: None,
            environment: Some(preset),
            waits: self.waits,
            cause: None,
            changed: Vec::new(),
        }
    }

    /// Draft the change that gives account `index` the version of `version` under `key`: an
    /// update of its own copy `own`, or a new copy.
    fn bring(
        &mut self,
        index: usize,
        own: Option<(&str, &Preset)>,
        key: &str,
        version: &Value,
        forced: bool,
    ) {
        let wanted = shared(version);
        let title = name_of(version).to_string();
        let draft = match own {
            Some((_, own)) if own.shared() == wanted => return,
            Some((from, own)) => Draft {
                index,
                key: key.to_string(),
                action: Action::Update,
                title,
                preset: placed(version, Some(&own.json), self.now),
                replaces: Some(own.id.clone()),
                from: Some(from.to_string()),
                forced,
                changed: differing(&own.shared(), &wanted),
            },
            None => Draft {
                index,
                key: key.to_string(),
                action: Action::Add,
                title,
                preset: placed(version, None, self.now),
                replaces: None,
                from: None,
                forced,
                changed: Vec::new(),
            },
        };
        self.drafts.push(draft);
    }

    /// Environments an account renamed since the last sync are renamed in the other accounts
    /// too, where those did not change them. Returns the keys that are dealt with.
    fn renames(&mut self) -> BTreeSet<String> {
        let lists = self.lists;
        let mut found: BTreeMap<&str, Vec<(usize, &str, &Preset)>> = BTreeMap::new();
        for index in lists.readable() {
            let Some(held) = lists.held(index) else {
                continue;
            };
            let Some(record) = lists.records.known.get(&lists.accounts[index].id) else {
                continue;
            };
            for (key, preset) in &held.presets {
                let before: Vec<&String> = record
                    .iter()
                    .filter(|(old, id)| {
                        **id == preset.id && *old != key && !held.presets.contains_key(*old)
                    })
                    .map(|(old, _)| old)
                    .collect();
                if let [old] = before.as_slice() {
                    found
                        .entry(old.as_str())
                        .or_default()
                        .push((index, key.as_str(), preset));
                }
            }
        }
        let mut handled: BTreeSet<String> = BTreeSet::new();
        for (old, renamed) in found {
            // Several accounts renamed it: the plain rules sort that out.
            let [(renamer, new, preset)] = renamed.as_slice() else {
                continue;
            };
            if handled.contains(old) || handled.contains(*new) {
                continue;
            }
            if !lists.follows(old, new, *renamer) {
                continue;
            }
            for index in lists.readable().filter(|index| index != renamer) {
                let own = lists.holds(index, old).map(|own| (old, own));
                self.bring(index, own, new, &preset.json, false);
            }
            self.plan
                .renamed
                .insert((*new).to_string(), old.to_string());
            handled.insert(old.to_string());
            handled.insert((*new).to_string());
        }
        handled
    }

    /// Every environment that was not renamed: in step, changed in one account, deleted in
    /// one, or different in several.
    fn rest(&mut self, renamed: &BTreeSet<String>) {
        let lists = self.lists;
        let keys: BTreeSet<&String> = lists
            .listed
            .iter()
            .flatten()
            .flat_map(|held| held.presets.keys())
            .collect();
        for key in keys {
            if renamed.contains(key) || lists.unsure(key) {
                continue;
            }
            let holders = lists.holders(key);
            let deleted_in: Vec<usize> = lists
                .readable()
                .filter(|index| lists.holds(*index, key).is_none() && lists.recorded(*index, key))
                .collect();
            // An environment the user chose to keep syncs on between the other accounts, as
            // long as no account deleted it since.
            let kept = lists.records.kept.get(key).is_some_and(|ids| {
                deleted_in
                    .iter()
                    .all(|index| ids.contains(&lists.accounts[*index].id))
            });
            let outcome = lists.outcome(key, &holders);
            if !deleted_in.is_empty() && !kept {
                self.waits_for_decision(key, &holders, &deleted_in, &outcome);
                continue;
            }
            let (version, forced) = match outcome {
                Outcome::Apart => {
                    self.plan.apart.insert(key.clone());
                    continue;
                }
                Outcome::Differs => {
                    let conflict = self.conflict(key, &holders, None);
                    self.plan.conflicts.push(conflict);
                    continue;
                }
                Outcome::Settled(version) => (version, false),
                Outcome::Chosen(version) => (version, true),
            };
            // Its model or effort changed along with another environment the user picked.
            // That was no edit of this one, so it does not go to the other accounts by
            // itself: it waits until the user picks it too, or every account holds it so.
            if !forced
                && let Some(fields) = lists.records.touched.get(key)
                && !lists.everywhere_equal(key)
            {
                let conflict = self.conflict(key, &holders, Some(fields));
                self.plan.notes.push(format!(
                    "environment {} waits for a choice: its {} changed when another environment in the same folder was chosen, so it is not copied on its own; choose a version with chatkeep claude sync decide {}, or in the Chatkeep app",
                    conflict.title,
                    place_words(fields),
                    self.profile
                ));
                self.plan.conflicts.push(conflict);
                continue;
            }
            for index in lists.readable().filter(|index| !deleted_in.contains(index)) {
                let own = lists.holds(index, key).map(|own| (key.as_str(), own));
                self.bring(index, own, key, version, forced);
            }
        }
    }

    /// An environment one account deleted and others still list: their copies go only after
    /// a yes.
    fn waits_for_decision(
        &mut self,
        key: &str,
        holders: &[(usize, &Preset)],
        deleted_in: &[usize],
        outcome: &Outcome,
    ) {
        let lists = self.lists;
        self.plan.deleted.insert(
            key.to_string(),
            deleted_in
                .iter()
                .flat_map(|index| lists.accounts[*index].members.iter().cloned())
                .collect(),
        );
        for (index, preset) in holders {
            let step = self.step(
                *index,
                Action::Remove,
                key,
                &preset.name,
                preset.json.clone(),
            );
            self.plan.removals.push(step);
        }
        let versions = lists.versions(holders);
        let still = match outcome {
            Outcome::Settled(version) | Outcome::Chosen(version) => {
                let wanted = shared(version);
                versions
                    .iter()
                    .find(|found| found.shared == wanted)
                    .or(versions.first())
            }
            Outcome::Differs | Outcome::Apart => versions.first(),
        };
        if let Some(still) = still {
            self.plan
                .summaries
                .insert(key.to_string(), still.summary.clone());
        }
        match outcome {
            // Putting it back needs one version: while the accounts that still list it
            // disagree, they are asked which.
            Outcome::Differs => {
                let conflict = self.conflict(key, holders, None);
                self.plan.conflicts.push(conflict);
            }
            // A version picked in this decision goes to every account that lists it, deleted
            // elsewhere or not.
            Outcome::Chosen(version) => {
                for (index, own) in holders {
                    self.bring(*index, Some((key, own)), key, version, true);
                }
            }
            Outcome::Settled(_) | Outcome::Apart => {}
        }
    }

    /// The conflict for `key`. `fields` are the place values that stand in the way when the
    /// accounts that list it all hold one version.
    fn conflict(
        &self,
        key: &str,
        holders: &[(usize, &Preset)],
        fields: Option<&Vec<String>>,
    ) -> Conflict {
        let versions = self.lists.versions(holders);
        let differs = match fields {
            Some(fields) if versions.len() < 2 => fields.clone(),
            _ => differs(&versions),
        };
        Conflict {
            key: key.to_string(),
            title: versions
                .first()
                .map(|version| version.summary.name.clone())
                .unwrap_or_default(),
            agreed_before: self.lists.agreed_before(key, holders),
            waits: self.waits,
            differs,
            also_changes: self.lists.also_changes(key, &versions),
            deleted_in: self.lists.deleted_members(key),
            standing: self.lists.standing(key, &versions),
            also_values: self.lists.also_values(key, &versions),
            versions,
        }
    }

    /// Turn the drafts into steps, leaving out what cannot be made: a copy under a name a
    /// cloud environment of the account has, more environments than the app keeps, and a
    /// copy that would change the model or effort of another environment in the same place.
    fn settle(&mut self) {
        self.drop_taken_names();
        self.drop_beyond_limit();
        self.plan.clash = self.forced_clash();
        let mut blocked: Vec<Clash> = Vec::new();
        while let Some(clash) = self.first_clash() {
            // The whole environment waits: a version that reaches some accounts and not
            // others would only make more versions.
            self.drafts.retain(|draft| draft.key != clash.key);
            blocked.push(clash);
        }
        for clash in &blocked {
            let holders = self.lists.holders(&clash.key);
            let conflict = self.conflict(&clash.key, &holders, Some(&clash.fields));
            self.plan.conflicts.push(conflict);
            self.plan.notes.push(format!(
                "environment {} cannot be {} {}: environment {} there starts in the same folder with another {}, and the Claude app keeps one of those per folder; choose a version with chatkeep claude sync decide {}, or in the Chatkeep app",
                clash.title,
                match clash.action {
                    Action::Add => "added to",
                    _ => "updated in",
                },
                self.lists.accounts[clash.index].named(),
                clash.other,
                place_words(&clash.fields),
                self.profile
            ));
        }
        self.plan
            .conflicts
            .sort_by(|one, other| one.key.cmp(&other.key));
        self.name_side_effects();
        for draft in std::mem::take(&mut self.drafts) {
            let mut step = self.step(
                draft.index,
                draft.action,
                &draft.key,
                &draft.title,
                draft.preset,
            );
            step.changed = draft.changed;
            self.plan.steps.push(step);
        }
    }

    /// A copy under a name one of the account's cloud environments has is not made: the app
    /// keeps a name once per account, cloud environments included.
    fn drop_taken_names(&mut self) {
        let lists = self.lists;
        let mut notes = Vec::new();
        self.drafts.retain(|draft| {
            let renames = draft.from.as_deref().is_some_and(|from| from != draft.key);
            let taken = (draft.action == Action::Add || renames)
                && lists
                    .held(draft.index)
                    .is_some_and(|held| held.taken.contains(&page::name_key(&draft.title)));
            if taken {
                notes.push(format!(
                    "environment {} is not copied to {}: a cloud environment there has that name",
                    draft.title,
                    lists.accounts[draft.index].named()
                ));
            }
            !taken
        });
        self.plan.notes.extend(notes);
    }

    /// An account never gets more environments than the app keeps.
    fn drop_beyond_limit(&mut self) {
        let lists = self.lists;
        for index in lists.readable() {
            let now = lists.held(index).map_or(0, |held| held.presets.len());
            let adds = self
                .drafts
                .iter()
                .filter(|draft| draft.index == index && draft.action == Action::Add)
                .count();
            if adds == 0 || now + adds <= MAX_PRESETS {
                continue;
            }
            self.drafts
                .retain(|draft| !(draft.index == index && draft.action == Action::Add));
            self.plan.notes.push(format!(
                "{} not copied to {}: the Claude app keeps at most {MAX_PRESETS} per account",
                ui::plural(adds, "environment is", "environments are"),
                lists.accounts[index].named()
            ));
        }
    }

    /// A picked version brings its model, effort, chip level and fast mode to its folder in
    /// the account, and with that to every other environment that starts there. Each of
    /// those gets an update of its own, so the report and the log name it, and a line that
    /// says why.
    fn name_side_effects(&mut self) {
        let mut drafts = Vec::new();
        let mut also = Vec::new();
        for index in self.lists.readable() {
            for one in self.after(index) {
                let (Some(preset), Some(by), None) = (one.preset, one.moved_by, one.draft) else {
                    continue;
                };
                let was = place_values(&preset.json);
                let fields = place_fields(&was, &one.values);
                let account = &self.lists.accounts[index];
                also.push(Also {
                    key: one.key.to_string(),
                    account: account.members[0].clone(),
                    fields: fields.clone(),
                    line: format!(
                        "choosing {by} also changes the {} of environment {} in {}: both start in the same folder, and the Claude app keeps one of those per folder",
                        place_words(&fields),
                        preset.name,
                        account.named()
                    ),
                });
                drafts.push(Draft {
                    index,
                    key: one.key.to_string(),
                    action: Action::Update,
                    title: preset.name.clone(),
                    preset: with_place_values(&preset.json, &one.values),
                    replaces: Some(preset.id.clone()),
                    from: Some(one.key.to_string()),
                    forced: true,
                    // In the log a chip level is named, where a conflict says `other`.
                    changed: fields
                        .iter()
                        .map(|field| match field.as_str() {
                            "other" => "chip_level".to_string(),
                            _ => field.clone(),
                        })
                        .collect(),
                });
            }
        }
        self.drafts.extend(drafts);
        self.plan.also.extend(also);
    }

    /// The environments account `index` lists once the drafts are made, each with the
    /// values of its own preset or draft.
    fn drafted(&self, index: usize) -> Vec<Placed<'_>> {
        let Some(held) = self.lists.held(index) else {
            return Vec::new();
        };
        let mut found: Vec<Placed> = held
            .presets
            .iter()
            .map(|(key, preset)| {
                let draft = self.drafts.iter().find(|draft| {
                    draft.index == index && draft.replaces.as_deref() == Some(preset.id.as_str())
                });
                let json = draft.map_or(&preset.json, |draft| &draft.preset);
                Placed {
                    key: draft.map_or(key.as_str(), |draft| draft.key.as_str()),
                    name: name_of(json),
                    place: place_of(json),
                    values: place_values(json),
                    draft,
                    preset: Some(preset),
                    moved_by: None,
                }
            })
            .collect();
        found.extend(
            self.drafts
                .iter()
                .filter(|draft| draft.index == index && draft.action == Action::Add)
                .map(|draft| Placed {
                    key: draft.key.as_str(),
                    name: name_of(&draft.preset),
                    place: place_of(&draft.preset),
                    values: place_values(&draft.preset),
                    draft: Some(draft),
                    preset: None,
                    moved_by: None,
                }),
        );
        found
    }

    /// [`Self::drafted`], with what a picked version does to its folder: every environment
    /// of the account that starts there and has no draft of its own takes the values of the
    /// picked version, as the app keeps them once per folder.
    fn after(&self, index: usize) -> Vec<Placed<'_>> {
        let mut found = self.drafted(index);
        let picked: Vec<(Option<String>, PlaceDefaults, &str)> = found
            .iter()
            .filter_map(|one| {
                let draft = one.draft.filter(|draft| draft.forced)?;
                Some((one.place.clone(), one.values.clone(), draft.title.as_str()))
            })
            .collect();
        for one in found.iter_mut().filter(|one| one.draft.is_none()) {
            let by = picked.iter().find(|(place, values, _)| {
                place.is_some() && *place == one.place && *values != one.values
            });
            if let Some((_, values, by)) = by {
                one.values = values.clone();
                one.moved_by = Some(by);
            }
        }
        found
    }

    /// The first draft that would change the model, effort, chip level or fast mode of
    /// another environment of its account: one that starts in the same place and is not
    /// itself being brought to the same values.
    fn first_clash(&self) -> Option<Clash> {
        for index in self.lists.readable() {
            let after = self.after(index);
            for one in &after {
                let Some(draft) = one.draft.filter(|draft| !draft.forced) else {
                    continue;
                };
                let other = after.iter().find(|other| {
                    other.key != one.key
                        && one.place.is_some()
                        && other.place == one.place
                        && other.values != one.values
                });
                if let Some(other) = other {
                    return Some(Clash {
                        key: draft.key.clone(),
                        index,
                        action: draft.action,
                        title: draft.title.clone(),
                        other: other.name.to_string(),
                        fields: place_fields(&one.values, &other.values),
                    });
                }
            }
        }
        None
    }

    /// Two versions the user picked for one account that start in the same place with other
    /// values: the app keeps one set per place, so both cannot hold.
    fn forced_clash(&self) -> Option<String> {
        for index in self.lists.readable() {
            let after = self.drafted(index);
            let picked: Vec<&Placed> = after
                .iter()
                .filter(|one| one.draft.is_some_and(|draft| draft.forced))
                .collect();
            for (at, one) in picked.iter().enumerate() {
                let other = picked[at + 1..].iter().find(|other| {
                    one.place.is_some() && other.place == one.place && other.values != one.values
                });
                if let Some(other) = other {
                    return Some(format!(
                        "environments {} and {} start in the same folder with another {} in {}, and the Claude app keeps one of those per folder; decide them one at a time",
                        one.name,
                        other.name,
                        place_words(&place_fields(&one.values, &other.values)),
                        self.lists.accounts[index].named()
                    ));
                }
            }
        }
        None
    }
}

/// One environment of an account as it stands once the drafts are made.
struct Placed<'a> {
    key: &'a str,
    name: &'a str,
    place: Option<String>,
    values: PlaceDefaults,
    draft: Option<&'a Draft>,
    /// Its preset in the account now; none for one that is added.
    preset: Option<&'a Preset>,
    /// The name of the picked version that brings its values to this one's folder.
    moved_by: Option<&'a str>,
}

/// `preset` with the model, effort, chip level and fast mode in `values`, and everything
/// else as it is.
fn with_place_values(preset: &Value, values: &PlaceDefaults) -> Value {
    let mut preset = preset.clone();
    let Some(object) = preset.as_object_mut() else {
        return preset;
    };
    let mut settings = object
        .get("settings")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for (key, text) in [
        ("modelId", &values.model_id),
        ("effort", &values.effort),
        ("chipLevel", &values.chip_level),
    ] {
        match text {
            Some(text) => settings.insert(key.to_string(), json!(text)),
            None => settings.shift_remove(key),
        };
    }
    match values.fast_mode {
        Some(fast) => settings.insert("fastMode".to_string(), json!(fast)),
        None => settings.shift_remove("fastMode"),
    };
    if settings.is_empty() {
        object.shift_remove("settings");
    } else {
        object.insert("settings".to_string(), Value::Object(settings));
    }
    preset
}

/// The summary fields in which two sets of place values differ. The chip level is not in
/// the summary, so it counts as `other`.
fn place_fields(one: &PlaceDefaults, other: &PlaceDefaults) -> Vec<String> {
    [
        ("model", one.model_id != other.model_id),
        ("effort", one.effort != other.effort),
        ("fast_mode", one.fast_mode != other.fast_mode),
        ("other", one.chip_level != other.chip_level),
    ]
    .iter()
    .filter(|(_, differ)| *differ)
    .map(|(field, _)| (*field).to_string())
    .collect()
}

/// Place fields in words for a sentence, e.g. `model or effort`.
fn place_words(fields: &[String]) -> String {
    let words: Vec<&str> = fields
        .iter()
        .map(|field| match field.as_str() {
            "model" => "model",
            "effort" => "effort",
            "fast_mode" => "fast mode",
            _ => "setting",
        })
        .collect();
    if words.is_empty() {
        "setting".to_string()
    } else {
        words.join(" or ")
    }
}

/// The preset `version` becomes in an account: with that account's own id and times, or with
/// new ones where it is added. It keeps the order of the version it came from.
fn placed(version: &Value, own: Option<&Value>, now: i64) -> Value {
    let mut preset = version.clone();
    let Some(object) = preset.as_object_mut() else {
        return preset;
    };
    for key in ACCOUNT_BOUND {
        let value = match own {
            Some(own) => own.get(key).cloned(),
            None if key == "id" => Some(Value::String(uuid::Uuid::new_v4().to_string())),
            None => Some(json!(now)),
        };
        match value {
            Some(value) => {
                object.insert(key.to_string(), value);
            }
            None => {
                object.shift_remove(key);
            }
        }
    }
    preset
}

fn summary(preset: &Value, last_used: Option<i64>) -> Summary {
    let text = |pointer: &str| {
        preset
            .pointer(pointer)
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let flag = |pointer: &str| preset.pointer(pointer).and_then(Value::as_bool);
    Summary {
        name: name_of(preset).to_string(),
        target: text("/target/kind"),
        cwd: text("/target/cwd"),
        folders: preset
            .pointer("/target/additionalFolders")
            .and_then(Value::as_array)
            .map(|folders| {
                folders
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        folder_settings: preset
            .pointer("/target/folderSettings")
            .and_then(Value::as_object)
            .map(|folders| {
                folders
                    .iter()
                    .map(|(folder, setting)| {
                        (
                            folder.clone(),
                            FolderSetting {
                                worktree: setting.get("worktree").and_then(Value::as_bool),
                                branch: setting
                                    .get("branch")
                                    .and_then(Value::as_str)
                                    .map(str::to_string),
                            },
                        )
                    })
                    .collect()
            })
            .unwrap_or_default(),
        model: text("/settings/modelId"),
        effort: text("/settings/effort"),
        worktree: flag("/settings/worktree"),
        fast_mode: flag("/settings/fastMode"),
        last_used,
    }
}

/// What is not the same in every one of `versions`: the summary fields that differ, and
/// `other` for a difference the summary does not show.
fn differs(versions: &[Version]) -> Vec<String> {
    fn apart<T: PartialEq + ?Sized>(versions: &[Version], field: impl Fn(&Summary) -> &T) -> bool {
        versions
            .windows(2)
            .any(|pair| field(&pair[0].summary) != field(&pair[1].summary))
    }
    let shown = [
        ("name", apart(versions, |summary| &summary.name)),
        ("target", apart(versions, |summary| &summary.target)),
        ("cwd", apart(versions, |summary| &summary.cwd)),
        ("folders", apart(versions, |summary| &summary.folders)),
        (
            "folder_settings",
            apart(versions, |summary| &summary.folder_settings),
        ),
        ("model", apart(versions, |summary| &summary.model)),
        ("effort", apart(versions, |summary| &summary.effort)),
        ("worktree", apart(versions, |summary| &summary.worktree)),
        ("fast_mode", apart(versions, |summary| &summary.fast_mode)),
    ];
    let mut fields: Vec<String> = shown
        .iter()
        .filter(|(_, differ)| *differ)
        .map(|(field, _)| (*field).to_string())
        .collect();
    let hidden: Vec<Value> = versions
        .iter()
        .map(|version| hidden(&version.shared))
        .collect();
    if fields.is_empty() || hidden.windows(2).any(|pair| pair[0] != pair[1]) {
        fields.push("other".to_string());
    }
    fields
}

/// What of a version the summary does not show.
fn hidden(version: &Value) -> Value {
    let mut rest = version.clone();
    let Some(object) = rest.as_object_mut() else {
        return rest;
    };
    object.shift_remove("name");
    if let Some(target) = object.get_mut("target").and_then(Value::as_object_mut) {
        for key in ["kind", "cwd", "additionalFolders"] {
            target.shift_remove(key);
        }
        if let Some(folders) = target
            .get_mut("folderSettings")
            .and_then(Value::as_object_mut)
        {
            for setting in folders.values_mut().filter_map(Value::as_object_mut) {
                setting.shift_remove("worktree");
                setting.shift_remove("branch");
            }
            folders.retain(|_, setting| setting.as_object().is_none_or(|left| !left.is_empty()));
        }
        prune(target, "folderSettings");
    }
    prune(object, "target");
    if let Some(settings) = object.get_mut("settings").and_then(Value::as_object_mut) {
        for key in ["modelId", "effort", "worktree", "fastMode"] {
            settings.shift_remove(key);
        }
    }
    prune(object, "settings");
    rest
}

/// Drop `key` from `object` when it holds an empty object.
fn prune(object: &mut Map<String, Value>, key: &str) {
    if object
        .get(key)
        .and_then(Value::as_object)
        .is_some_and(Map::is_empty)
    {
        object.shift_remove(key);
    }
}

/// What the profile records about environments after a sync: what each account lists now,
/// what the accounts agree on, and what still stands of the decisions. When the store cannot
/// be used, or for an account that cannot be read in it, the records stay as they were.
pub fn remember(
    rt: &Runtime,
    listings: &[(String, PathBuf)],
    before: &Environments,
) -> Environments {
    let mut after = Environments {
        chosen: BTreeMap::new(),
        ..before.clone()
    };
    let accounts = accounts(listings);
    if accounts.len() < 2 {
        return after;
    }
    let Found::Usable(listed) = find(rt, &accounts) else {
        return after;
    };
    let lists = Lists {
        accounts,
        listed,
        records: before,
    };
    // Every environment some account lists, or may list: an account that cannot be read keeps
    // what it had on record.
    let mut all: BTreeSet<String> = BTreeSet::new();
    for (account, listed) in lists.accounts.iter().zip(&lists.listed) {
        match listed {
            Ok(held) => all.extend(held.presets.keys().cloned()),
            Err(_) => all.extend(
                before
                    .known
                    .get(&account.id)
                    .into_iter()
                    .flat_map(|keys| keys.keys().cloned()),
            ),
        }
    }
    for (account, listed) in lists.accounts.iter().zip(&lists.listed) {
        let Ok(held) = listed else {
            continue;
        };
        let mut keys: BTreeMap<String, String> = held
            .presets
            .iter()
            .map(|(key, preset)| (key.clone(), preset.id.clone()))
            .collect();
        // A deleted environment stays on record while another account lists it, so it is not
        // added back; a renamed one does too, so the rename is still known while it waits.
        for (key, id) in before.known.get(&account.id).into_iter().flatten() {
            if all.contains(key) && !keys.contains_key(key) {
                keys.insert(key.clone(), id.clone());
            }
        }
        if keys.is_empty() {
            after.known.remove(&account.id);
        } else {
            after.known.insert(account.id.clone(), keys);
        }
    }
    // What the accounts agree on now is what a later change is measured against, together
    // with the accounts that hold it. While they differ, the last agreement stands, and so
    // does a choice to keep them apart.
    after.base.retain(|key, _| all.contains(key));
    after.apart.retain(|key, _| all.contains(key));
    let listed_keys: BTreeSet<&String> = lists
        .listed
        .iter()
        .flatten()
        .flat_map(|held| held.presets.keys())
        .collect();
    for key in listed_keys {
        if lists.unsure(key) {
            continue;
        }
        let holders = lists.holders(key);
        let copies: Vec<Value> = holders.iter().map(|(_, preset)| preset.shared()).collect();
        if let [first, rest @ ..] = copies.as_slice()
            && rest.iter().all(|copy| copy == first)
        {
            after.base.insert(key.clone(), first.clone());
            after.agreed.insert(
                key.clone(),
                holders
                    .iter()
                    .map(|(index, _)| lists.accounts[*index].id.clone())
                    .collect(),
            );
            after.apart.remove(key.as_str());
        }
    }
    after.agreed.retain(|key, _| after.base.contains_key(key));
    // An environment that changed along with a picked one stops waiting once every account
    // holds one version of it, or none lists it anymore.
    after
        .touched
        .retain(|key, _| all.contains(key) && !lists.everywhere_equal(key));
    // A kept environment no account lists anymore has nothing left to keep, and an account
    // that lists it again no longer counts as having deleted it. An account that cannot be
    // read has not listed it again.
    after.kept = before
        .kept
        .iter()
        .filter(|(key, _)| all.contains(*key))
        .filter_map(|(key, ids)| {
            let still: BTreeSet<String> = ids
                .iter()
                .filter(|id| {
                    lists
                        .accounts
                        .iter()
                        .position(|account| account.id == **id)
                        .is_some_and(|index| lists.holds(index, key).is_none())
                })
                .cloned()
                .collect();
            (!still.is_empty()).then(|| (key.clone(), still))
        })
        .collect();
    after
}

/// What became of the environment changes of one run.
pub struct Wrote<'a> {
    /// The changes that were made, or in a dry run would be.
    pub done: Vec<&'a Step>,
    /// Why the rest was not, in full.
    pub warnings: Vec<String>,
}

/// Make the environment changes of `run`, all in one write of the app's storage: the write
/// makes its own backup, checks what it wrote and puts the backup back when that fails. The
/// store is read again first, and nothing is written when a list is no longer what the plan
/// was made from. In a dry run every check runs and nothing is written.
pub fn write<'a>(rt: &Runtime, seen: Option<&Seen>, run: &[&'a Step]) -> Wrote<'a> {
    let nothing = |warning: String| Wrote {
        done: Vec::new(),
        warnings: vec![warning],
    };
    if run.is_empty() {
        return Wrote {
            done: Vec::new(),
            warnings: Vec::new(),
        };
    }
    let changed_since = || {
        nothing(
            "environments were not changed: they changed since the plan was made, so the next sync looks at them again"
                .to_string(),
        )
    };
    let Some(Seen(seen)) = seen else {
        return changed_since();
    };
    let store = match read_store(rt) {
        Ok(StoreRead::Store(store)) => store,
        Ok(StoreRead::NoStore) => return changed_since(),
        Err(err) => {
            return nothing(format!(
                "environments were not changed: the Claude app's storage cannot be read right now ({err:#})"
            ));
        }
    };
    for (id, stored) in seen {
        let same =
            matches!(store.account(id), Lookup::Known(state) if state.as_stored().0 == *stored);
        if !same {
            return changed_since();
        }
    }
    let mut changes: BTreeMap<&str, AccountChange> = BTreeMap::new();
    for step in run {
        let Some(preset) = &step.environment else {
            continue;
        };
        let id = short(&step.account);
        let Lookup::Known(state) = store.account(id) else {
            return changed_since();
        };
        let change = changes.entry(id).or_insert_with(|| AccountChange {
            account: id.to_string(),
            presets: state.presets.clone(),
            place_defaults: BTreeMap::new(),
        });
        let own = preset.get("id");
        let at = change.presets.iter().position(|item| item.get("id") == own);
        match (step.action, at) {
            (Action::Remove, Some(at)) => {
                change.presets.remove(at);
            }
            (Action::Update, Some(at)) => change.presets[at] = preset.clone(),
            (Action::Add, None) => change.presets.push(preset.clone()),
            _ => return changed_since(),
        }
        if step.action != Action::Remove
            && let Some(place) = place_of(preset)
        {
            // The values belong to the place: set there, they stick for this preset. A
            // version without any takes them away from the place.
            let values = place_values(preset);
            let any = values != PlaceDefaults::default();
            change.place_defaults.insert(place, any.then_some(values));
        }
    }
    let changes: Vec<AccountChange> = changes.into_values().collect();
    match page::write(rt, &changes) {
        Ok(outcome) => {
            let mut warnings = Vec::new();
            match outcome.app_after {
                AppCheck::Clear => {}
                AppCheck::Running(_) => warnings.push(format!(
                    "the Claude app was started while chatkeep wrote the environments, so it may still show the old ones or write them back; quit it and sync again{}",
                    match &outcome.backup {
                        Some(backup) => format!(
                            ". What the app held before this write is in the backup in {}; with the app quit, chatkeep claude sync restore-environments puts it back",
                            ui::home_relative(&backup.display().to_string())
                        ),
                        None => String::new(),
                    }
                )),
                AppCheck::Unknown(why) => warnings.push(format!(
                    "the environments were written, but whether the Claude app was started meanwhile is not known ({why}); if it shows old environments, quit it and sync again"
                )),
            }
            Wrote {
                done: run.to_vec(),
                warnings,
            }
        }
        Err(page::Error::Refused(refusal)) if refusal.passes() => {
            nothing(waiting_for(&refusal, run.len()))
        }
        Err(page::Error::Refused(refusal)) => {
            nothing(format!("environments were not changed: {refusal}"))
        }
        // The whole error: what went wrong, and what became of the store.
        Err(err) => nothing(format!("environments were not changed: {err}")),
    }
}

/// The warning for `count` changes a write refused for a reason that passes.
fn waiting_for(refusal: &Refusal, count: usize) -> String {
    match refusal {
        Refusal::AppRunning(_) => wait_warning(count).unwrap_or_default(),
        other => format!(
            "{}: {other} Sync again then.",
            ui::plural(
                count,
                "environment change waits",
                "environment changes wait"
            )
        ),
    }
}

/// Put the newest backup of the app's page storage back, and when `expected` names a backup,
/// only that one. Returns what was put back.
pub fn restore(
    rt: &Runtime,
    expected: Option<&str>,
) -> std::result::Result<page::Restored, page::Error> {
    page::restore_backup(rt, expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_environment_is_known_by_its_trimmed_name_in_any_case() {
        assert_eq!(key("  Resolved "), "env:resolved");
        assert_eq!(key("resolved"), key("RESOLVED"));
    }

    fn version(preset: Value) -> Version {
        Version {
            accounts: Vec::new(),
            summary: summary(&preset, None),
            ids: Vec::new(),
            shared: shared(&preset),
            preset,
        }
    }

    /// A version that `accounts` (`account/organization`) hold, used last at `last_used`.
    fn held(preset: Value, accounts: &[&str], last_used: i64) -> Version {
        Version {
            accounts: accounts.iter().map(|member| member.to_string()).collect(),
            summary: summary(&preset, Some(last_used)),
            ids: accounts
                .iter()
                .map(|member| short(member).to_string())
                .collect(),
            shared: shared(&preset),
            preset,
        }
    }

    /// Api: A starts it in /a with a variant only `other` covers, B in /b.
    fn api_conflict() -> Conflict {
        let a = json!({"id": "a1", "name": "Api", "lastUsedAt": 3,
            "target": {"kind": "local", "cwd": "/a", "variant": "one"},
            "settings": {"modelId": "opus", "effort": "high"}});
        let b = json!({"id": "b1", "name": "Api", "lastUsedAt": 2,
            "target": {"kind": "local", "cwd": "/b", "variant": "two"}});
        let versions = vec![held(a, &["a/x"], 3), held(b, &["b/y"], 2)];
        Conflict {
            key: "env:api".to_string(),
            title: "Api".to_string(),
            agreed_before: false,
            waits: false,
            differs: differs(&versions),
            versions,
            also_changes: Vec::new(),
            deleted_in: Vec::new(),
            standing: vec![
                json!({"account": "a", "members": ["a/x"], "state": "version 0"}),
                json!({"account": "b", "members": ["b/y"], "state": "version 1"}),
            ],
            also_values: Vec::new(),
        }
    }

    #[test]
    fn a_fingerprint_is_the_same_for_the_same_conflict_in_any_order_of_its_fields() {
        let one = api_conflict();
        assert_eq!(one.fingerprint(), api_conflict().fingerprint());
        assert!(!one.fingerprint().is_empty());
        // The same preset with its fields, and those of its target, in another order.
        let mut other = api_conflict();
        let reordered = json!({"settings": {"effort": "high", "modelId": "opus"},
            "target": {"variant": "one", "cwd": "/a", "kind": "local"},
            "lastUsedAt": 3, "name": "Api", "id": "a1"});
        other.versions[0] = held(reordered, &["a/x"], 3);
        assert_eq!(one.fingerprint(), other.fingerprint());
    }

    #[test]
    fn a_fingerprint_ignores_when_a_version_was_used_while_the_order_stays() {
        let one = api_conflict();
        let mut other = api_conflict();
        other.versions[0].summary.last_used = Some(9);
        other.versions[0].preset["lastUsedAt"] = json!(9);
        assert_eq!(one.fingerprint(), other.fingerprint());
    }

    #[test]
    fn a_fingerprint_changes_with_the_order_of_the_versions() {
        let one = api_conflict();
        let mut other = api_conflict();
        other.versions.reverse();
        assert_ne!(one.fingerprint(), other.fingerprint());
    }

    #[test]
    fn a_fingerprint_changes_with_a_setting_the_summary_shows() {
        let mut other = api_conflict();
        let mut preset = other.versions[0].preset.clone();
        preset["settings"]["modelId"] = json!("sonnet");
        other.versions[0] = held(preset, &["a/x"], 3);
        assert_ne!(api_conflict().fingerprint(), other.fingerprint());
    }

    #[test]
    fn a_fingerprint_changes_with_a_setting_only_other_covers() {
        let one = api_conflict();
        let mut other = api_conflict();
        let mut preset = other.versions[1].preset.clone();
        preset["target"]["variant"] = json!("three");
        other.versions[1] = held(preset, &["b/y"], 2);
        other.differs = differs(&other.versions);
        // What the JSON shows of it is the same.
        assert_eq!(one.differs, other.differs);
        assert_eq!(one.versions[1].summary, other.versions[1].summary);
        assert_ne!(one.fingerprint(), other.fingerprint());
    }

    #[test]
    fn a_fingerprint_changes_with_which_accounts_hold_which_version() {
        let one = api_conflict();
        let mut other = api_conflict();
        other.versions[0].accounts = vec!["b/y".to_string()];
        other.versions[1].accounts = vec!["a/x".to_string()];
        assert_ne!(one.fingerprint(), other.fingerprint());
        let mut more = api_conflict();
        more.versions[1].accounts.push("b/z".to_string());
        assert_ne!(one.fingerprint(), more.fingerprint());
        // The order the accounts of one version are named in is no change.
        let mut both = api_conflict();
        both.versions[1].accounts = vec!["b/y".to_string(), "b/z".to_string()];
        let mut swapped = api_conflict();
        swapped.versions[1].accounts = vec!["b/z".to_string(), "b/y".to_string()];
        assert_eq!(both.fingerprint(), swapped.fingerprint());
    }

    #[test]
    fn a_fingerprint_changes_with_differs() {
        let mut other = api_conflict();
        other.differs.push("model".to_string());
        assert_ne!(api_conflict().fingerprint(), other.fingerprint());
    }

    #[test]
    fn a_fingerprint_changes_with_also_changes() {
        let mut other = api_conflict();
        other.also_changes.push("Tests".to_string());
        assert_ne!(api_conflict().fingerprint(), other.fingerprint());
    }

    #[test]
    fn a_fingerprint_changes_with_waits() {
        let mut other = api_conflict();
        other.waits = true;
        assert_ne!(api_conflict().fingerprint(), other.fingerprint());
    }

    #[test]
    fn a_fingerprint_changes_with_agreed_before() {
        let mut other = api_conflict();
        other.agreed_before = true;
        assert_ne!(api_conflict().fingerprint(), other.fingerprint());
    }

    #[test]
    fn a_fingerprint_changes_with_an_account_that_would_get_a_pick() {
        let one = api_conflict();
        // An account that cannot be read now, and one that holds nothing and would get it.
        let mut unreadable = api_conflict();
        unreadable
            .standing
            .push(json!({"account": "c", "members": ["c/z"], "state": "unreadable"}));
        let mut missing = api_conflict();
        missing
            .standing
            .push(json!({"account": "c", "members": ["c/z"], "state": "missing"}));
        let mut recorded = api_conflict();
        recorded
            .standing
            .push(json!({"account": "c", "members": ["c/z"], "state": "unreadable, recorded"}));
        let all = [
            one.fingerprint(),
            unreadable.fingerprint(),
            missing.fingerprint(),
            recorded.fingerprint(),
        ];
        let distinct: BTreeSet<&String> = all.iter().collect();
        assert_eq!(distinct.len(), all.len());
        // Another member of an account counts too.
        let mut member = api_conflict();
        member.standing[1]["members"] = json!(["b/y", "b/w"]);
        assert_ne!(one.fingerprint(), member.fingerprint());
        // The order the accounts are named in does not.
        let mut swapped = api_conflict();
        swapped.standing.reverse();
        assert_eq!(one.fingerprint(), swapped.fingerprint());
    }

    #[test]
    fn a_fingerprint_changes_with_the_values_a_pick_overwrites_next_door() {
        let mut one = api_conflict();
        one.also_changes = vec!["Tests".to_string()];
        one.also_values = vec![json!({"version": 0, "account": "b", "name": "Tests",
            "values": {"model": "sonnet", "effort": null, "chip_level": null, "fast_mode": null}})];
        let mut other = one.clone();
        other.also_values[0]["values"]["model"] = json!("haiku");
        assert_eq!(one.also_changes, other.also_changes);
        assert_ne!(one.fingerprint(), other.fingerprint());
    }

    #[test]
    fn a_fingerprint_changes_with_the_members_that_deleted_it() {
        let mut other = api_conflict();
        other.deleted_in.push("c/z".to_string());
        assert_ne!(api_conflict().fingerprint(), other.fingerprint());
        let mut two = api_conflict();
        two.deleted_in = vec!["c/z".to_string(), "d/w".to_string()];
        let mut swapped = api_conflict();
        swapped.deleted_in = vec!["d/w".to_string(), "c/z".to_string()];
        assert_eq!(two.fingerprint(), swapped.fingerprint());
    }

    #[test]
    fn differences_the_summary_does_not_show_are_other() {
        let plain = json!({"name": "api", "target": {"kind": "local", "cwd": "/a"}});
        let model = json!({"name": "api", "target": {"kind": "local", "cwd": "/a"}, "settings": {"modelId": "x"}});
        let extra =
            json!({"name": "api", "target": {"kind": "local", "cwd": "/a", "variant": "two"}});
        assert_eq!(
            differs(&[version(plain.clone()), version(model)]),
            ["model"]
        );
        assert_eq!(
            differs(&[version(plain.clone()), version(extra)]),
            ["other"]
        );
        let chip = json!({"name": "api", "target": {"kind": "local", "cwd": "/a"}, "settings": {"chipLevel": "x"}});
        assert_eq!(differs(&[version(plain), version(chip)]), ["other"]);
    }

    #[test]
    fn a_copy_keeps_its_own_id_and_times_or_gets_new_ones() {
        let version =
            json!({"id": "w", "name": "api", "createdAt": 1, "lastUsedAt": 2, "target": {}});
        let own = json!({"id": "o", "name": "API", "createdAt": 5, "lastUsedAt": 6});
        let updated = placed(&version, Some(&own), 9);
        assert_eq!(
            updated,
            json!({"id": "o", "name": "api", "createdAt": 5, "lastUsedAt": 6, "target": {}})
        );
        let keys: Vec<&String> = updated.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["id", "name", "createdAt", "lastUsedAt", "target"]);
        let added = placed(&version, None, 9);
        let id = added["id"].as_str().unwrap();
        assert_eq!(uuid::Uuid::parse_str(id).unwrap().get_version_num(), 4);
        assert_eq!(id, id.to_lowercase());
        assert_eq!(
            (added["createdAt"].clone(), added["lastUsedAt"].clone()),
            (json!(9), json!(9))
        );
    }

    #[test]
    fn place_values_are_read_from_the_preset_and_named_for_a_sentence() {
        let preset =
            json!({"settings": {"modelId": "m", "effort": "", "fastMode": true, "worktree": true}});
        let values = place_values(&preset);
        assert_eq!(values.model_id.as_deref(), Some("m"));
        assert_eq!(values.effort, None);
        assert_eq!(values.fast_mode, Some(true));
        let none = place_values(&json!({}));
        assert_eq!(none, PlaceDefaults::default());
        let fields = place_fields(&values, &none);
        assert_eq!(fields, ["model", "fast_mode"]);
        assert_eq!(place_words(&fields), "model or fast mode");
    }

    #[test]
    fn records_of_an_account_that_left_the_profile_go_with_it() {
        let mut records = Environments::default();
        for id in ["a", "b"] {
            records
                .known
                .entry(id.to_string())
                .or_default()
                .insert("env:x".to_string(), "p".to_string());
            records
                .agreed
                .entry("env:x".to_string())
                .or_default()
                .insert(id.to_string());
        }
        let left = records.within(&["a/org".to_string()]);
        assert_eq!(left.known.keys().collect::<Vec<_>>(), ["a"]);
        assert_eq!(left.agreed["env:x"].iter().collect::<Vec<_>>(), ["a"]);
    }
}
