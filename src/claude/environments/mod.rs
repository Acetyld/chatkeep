//! The Claude desktop app's saved environments ("session presets"): reading and writing them
//! where the app's page keeps them.
//!
//! The page stores them in its localStorage, a LevelDB database in
//! `<desktop_dir>/Local Storage/leveldb`, under one key per account, and mirrors them into
//! `<desktop_dir>/ccd-session-presets.json`. This module is the storage layer only:
//!
//! - [`read`] works at any time, also while the app runs, because it reads a copy.
//! - [`write`] replaces the presets and place defaults of one or more accounts. It refuses
//!   unless the app is closed and the store is in the form chatkeep knows, backs everything
//!   up first, reads back what it wrote, and puts the backup back when that fails.
//! - [`restore_latest`] puts the newest backup back, after backing up what is there.
//! - [`busy`] says what keeps a write from starting right now, and [`stamp`] names the state
//!   of the store's files, so a caller can tell cheaply whether a new [`read`] is due.
//!
//! Which presets an account should hold is decided by the caller.

mod backup;
mod codec;
mod ldb;
mod lock;
mod rules;

use anyhow::{Context, Result, anyhow};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use super::{Layout, Runtime, live};
use crate::engine::fsops;
use codec::{Meta, Rows};

pub use rules::{name_key, place_key, preset_problem};

/// The script key of an account's presets is this plus the account's uuid. Keys with a
/// second part after the uuid belong to one organisation and are never written.
const KEY_PREFIX: &str = "persisted.ccd-session-presets.";
/// The only form of the stored value chatkeep reads and writes.
const STATE_VERSION: i64 = 4;
/// The most presets the page keeps for one account.
pub const MAX_PRESETS: usize = 200;
/// The most bytes of JSON the page keeps for one account.
pub const MAX_JSON_BYTES: usize = 524_288;

/// Where the store and its mirror file are.
pub(crate) struct Paths {
    store: PathBuf,
    mirror: PathBuf,
}

impl Paths {
    /// Nothing when the app keeps no data folder here, or never made its page storage.
    fn of(layout: &Layout) -> Option<Self> {
        let desktop = layout.desktop_dir.as_ref()?;
        let store = desktop.join("Local Storage").join("leveldb");
        if !store.join("CURRENT").is_file() {
            // A restore that was cut short between its two moves left no store here.
            backup::mend(&store);
        }
        store.join("CURRENT").is_file().then(|| Self {
            store,
            mirror: desktop.join("ccd-session-presets.json"),
        })
    }
}

fn backup_root(layout: &Layout) -> PathBuf {
    layout.backup_root().join("environments")
}

// ---------------------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------------------

/// What [`read`] found.
#[derive(Debug, Clone, PartialEq)]
pub enum StoreRead {
    /// The app never ran here, or keeps no page storage on this computer.
    NoStore,
    Store(Store),
}

/// The saved environments of every account in the store.
#[derive(Debug, Clone, PartialEq)]
pub struct Store {
    /// Whether the database is in the form chatkeep knows: schema version 1 and an origin
    /// record it can rewrite. [`write`] refuses when this is false.
    pub known_form: bool,
    /// By account uuid. An account that is not here has no key in the store.
    pub accounts: BTreeMap<String, Account>,
    /// By account uuid, the names (as [`name_key`] gives them) of the environments the page
    /// keeps per organisation. A name is unique within the account, so [`write`] refuses a
    /// preset that takes one of them.
    pub taken_names: BTreeMap<String, BTreeSet<String>>,
    /// By account uuid, the size of its stored value and of the parts a write replaces,
    /// measured once per read for [`refusal`].
    measures: BTreeMap<String, Measure>,
}

/// The length of one account's stored value, written as [`write`] writes it, and of the
/// parts of its state a write replaces: so the length after a write is known without
/// writing the whole value out again for every change asked about.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Measure {
    /// The whole value.
    text: usize,
    /// The state object in it.
    state: usize,
    /// How many fields the state object has.
    fields: usize,
    /// `state.presets` and `state.placeDefaults`, when the state has them.
    presets: Option<usize>,
    place_defaults: Option<usize>,
}

impl Measure {
    fn of(envelope: &Map<String, Value>, state: &Map<String, Value>) -> Self {
        let length = |value: &Value| value.to_string().len();
        Self {
            text: Value::Object(envelope.clone()).to_string().len(),
            state: Value::Object(state.clone()).to_string().len(),
            fields: state.len(),
            presets: state.get("presets").map(length),
            place_defaults: state.get("placeDefaults").map(length),
        }
    }

    /// The length of the value once its state holds `merged`, which
    /// [`rules::merged_state`] made: the state as it was with `presets` and `placeDefaults`
    /// set, in that order, each in its place or added at the end.
    fn after(&self, merged: &Map<String, Value>) -> usize {
        let mut state = self.state;
        let mut fields = self.fields;
        for (key, before) in [
            ("presets", self.presets),
            ("placeDefaults", self.place_defaults),
        ] {
            let now = merged.get(key).map_or(0, |value| value.to_string().len());
            match before {
                Some(before) => state = state - before + now,
                None => {
                    // `,"key":value`, without the comma in an empty object.
                    let comma = usize::from(fields > 0);
                    state += comma + Value::from(key).to_string().len() + 1 + now;
                    fields += 1;
                }
            }
        }
        self.text - self.state + state
    }
}

impl Store {
    /// The presets of one account, telling apart "no key" from "a key chatkeep cannot read".
    pub fn account(&self, uuid: &str) -> Lookup<'_> {
        match self.accounts.get(uuid) {
            None => Lookup::Absent,
            Some(Account::Known(state)) => Lookup::Known(state),
            Some(Account::NotUnderstood(why)) => Lookup::NotUnderstood(*why),
        }
    }
}

/// One account's key in the store.
#[derive(Debug, Clone, PartialEq)]
pub enum Account {
    Known(Box<State>),
    NotUnderstood(NotUnderstood),
}

/// The answer of [`Store::account`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Lookup<'a> {
    /// The store has no key for this account: the app never showed it environments.
    Absent,
    Known(&'a State),
    NotUnderstood(NotUnderstood),
}

/// Why the value of an account's key is left alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NotUnderstood {
    #[error("its value is not text in an encoding chatkeep knows")]
    NotText,
    #[error("its value is not JSON")]
    NotJson,
    #[error("its value is not version 4 of the format")]
    NotVersion4,
    #[error("its value holds no state object")]
    NoState,
    #[error("the store holds the key twice, in two encodings")]
    StoredTwice,
}

/// The parsed state of one account.
#[derive(Debug, Clone, PartialEq)]
pub struct State {
    /// `state.presets`, as stored. Each is `{id, name, createdAt, lastUsedAt, target,
    /// settings?}`; [`preset_problem`] tells whether the page would keep one.
    pub presets: Vec<Value>,
    /// `state.placeDefaults`: model, effort, chip level and fast mode by place; see
    /// [`place_key`].
    pub place_defaults: Map<String, Value>,
    /// `state.builtIns`, or null when absent.
    pub built_ins: Value,
    /// The whole state object, with every field the page keeps there.
    pub raw: Map<String, Value>,
}

impl State {
    /// The presets and the place defaults as [`write`] would store them when nothing
    /// changes: most recently used first, and each preset carrying the model, effort, chip
    /// level and fast mode of its place. Two accounts hold the same environment when these
    /// forms agree, whatever the page last wrote into the preset itself.
    pub fn as_stored(&self) -> (Vec<Value>, Map<String, Value>) {
        let mut merged = rules::merged_state(&self.raw, &self.presets, &BTreeMap::new());
        let presets = match merged.shift_remove("presets") {
            Some(Value::Array(presets)) => presets,
            _ => Vec::new(),
        };
        let defaults = match merged.shift_remove("placeDefaults") {
            Some(Value::Object(defaults)) => defaults,
            _ => Map::new(),
        };
        (presets, defaults)
    }
}

/// Read every account's saved environments. Safe at any time: the database folder is copied
/// to a temp folder and the copy is read, so a running app is not disturbed.
pub fn read(rt: &Runtime) -> Result<StoreRead> {
    let Some(paths) = Paths::of(&rt.layout) else {
        return Ok(StoreRead::NoStore);
    };
    let contents = Contents::of(&ldb::snapshot_rows(&paths.store)?);
    let measures = contents
        .accounts
        .iter()
        .filter_map(|(uuid, row)| Some((uuid.clone(), row.measure.clone()?)))
        .collect();
    Ok(StoreRead::Store(Store {
        known_form: contents.unknown_form().is_none(),
        accounts: contents
            .accounts
            .into_iter()
            .map(|(uuid, row)| (uuid, row.account))
            .collect(),
        taken_names: contents.organisation_names,
        measures,
    }))
}

/// The state of the files [`read`] depends on: every file of the database folder with its
/// size and the time it changed. Empty without a store. Two equal stamps mean a new
/// [`read`] finds what the last one found, so a caller that polls can skip the copy.
pub fn stamp(layout: &Layout) -> String {
    let Some(paths) = Paths::of(layout) else {
        return String::new();
    };
    let mut files: Vec<String> = fs::read_dir(&paths.store)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|entry| {
                    let meta = entry.metadata().ok()?;
                    let changed = meta
                        .modified()
                        .ok()?
                        .duration_since(std::time::SystemTime::UNIX_EPOCH)
                        .ok()?
                        .as_nanos();
                    Some(format!(
                        "{}:{}:{changed}",
                        entry.file_name().to_string_lossy(),
                        meta.len()
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    files.join(",")
}

/// One account's row.
struct AccountRow {
    key: Vec<u8>,
    value: Vec<u8>,
    account: Account,
    /// For an account understood.
    measure: Option<Measure>,
}

/// What the rows of the store mean.
struct Contents {
    version: Option<Vec<u8>>,
    meta: Option<Meta>,
    accounts: BTreeMap<String, AccountRow>,
    /// Names of the presets kept per organisation, by account. A name is unique within the
    /// account, so these are taken too.
    organisation_names: BTreeMap<String, BTreeSet<String>>,
}

impl Contents {
    fn of(rows: &Rows) -> Self {
        let mut accounts: BTreeMap<String, AccountRow> = BTreeMap::new();
        let mut organisation_names: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (key, value) in rows {
            let Some(name) = codec::script_key(key).and_then(codec::decode_text) else {
                continue;
            };
            let Some(rest) = name.strip_prefix(KEY_PREFIX) else {
                continue;
            };
            let (uuid, organisation) = match rest.split_once('.') {
                Some((uuid, organisation)) => (uuid, Some(organisation)),
                None => (rest, None),
            };
            // Anything else under the prefix, such as the page's own placeholder key, is
            // not an account.
            if uuid::Uuid::parse_str(uuid).is_err() {
                continue;
            }
            if organisation.is_some() {
                if let Ok((_, state)) = understand(value) {
                    organisation_names
                        .entry(uuid.to_string())
                        .or_default()
                        .extend(
                            state
                                .presets
                                .iter()
                                .filter_map(|preset| preset.get("name").and_then(Value::as_str))
                                .map(rules::name_key),
                        );
                }
                continue;
            }
            let (account, measure) = match understand(value) {
                Ok((envelope, state)) => {
                    let measure = Measure::of(&envelope, &state.raw);
                    (Account::Known(Box::new(state)), Some(measure))
                }
                Err(why) => (Account::NotUnderstood(why), None),
            };
            let row = AccountRow {
                key: key.clone(),
                value: value.clone(),
                account,
                measure,
            };
            if let Some(first) = accounts.insert(uuid.to_string(), row) {
                // The same script key in both encodings: which one the page reads is not
                // known, so neither is trusted.
                accounts.insert(
                    uuid.to_string(),
                    AccountRow {
                        account: Account::NotUnderstood(NotUnderstood::StoredTwice),
                        measure: None,
                        ..first
                    },
                );
            }
        }
        Self {
            version: rows.get(codec::VERSION_KEY).cloned(),
            meta: rows
                .get(codec::META_KEY)
                .and_then(|bytes| Meta::parse(bytes)),
            accounts,
            organisation_names,
        }
    }

    /// Why the database as a whole is not in the form chatkeep knows.
    fn unknown_form(&self) -> Option<String> {
        match &self.version {
            None => return Some("it has no schema version".to_string()),
            Some(version) if version != codec::KNOWN_VERSION => {
                return Some(format!(
                    "its schema version is {}, chatkeep knows 1",
                    String::from_utf8_lossy(version)
                ));
            }
            Some(_) => {}
        }
        if self.meta.is_none() {
            return Some("the record of the claude.ai origin is missing or changed".to_string());
        }
        None
    }
}

/// The stored value as its whole JSON object and the state in it.
fn understand(value: &[u8]) -> Result<(Map<String, Value>, State), NotUnderstood> {
    let text = codec::decode_text(value).ok_or(NotUnderstood::NotText)?;
    let Ok(Value::Object(envelope)) = serde_json::from_str::<Value>(&text) else {
        return Err(NotUnderstood::NotJson);
    };
    let version = envelope.get("version").and_then(Value::as_f64);
    if version != Some(STATE_VERSION as f64) {
        return Err(NotUnderstood::NotVersion4);
    }
    let Some(raw) = envelope.get("state").and_then(Value::as_object).cloned() else {
        return Err(NotUnderstood::NoState);
    };
    let state = State {
        presets: raw
            .get("presets")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        place_defaults: raw
            .get("placeDefaults")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default(),
        built_ins: raw.get("builtIns").cloned().unwrap_or(Value::Null),
        raw,
    };
    Ok((envelope, state))
}

// ---------------------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------------------

/// What the page remembers for a place. These four belong to the place, not to a preset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlaceDefaults {
    pub model_id: Option<String>,
    pub effort: Option<String>,
    pub chip_level: Option<String>,
    pub fast_mode: Option<bool>,
}

impl PlaceDefaults {
    /// As the page stores it. Empty text counts as not set, as it does for the page.
    fn to_map(&self) -> Map<String, Value> {
        let mut map = Map::new();
        for (key, text) in [
            ("modelId", &self.model_id),
            ("effort", &self.effort),
            ("chipLevel", &self.chip_level),
        ] {
            if let Some(text) = text.as_ref().filter(|text| !text.is_empty()) {
                map.insert(key.to_string(), Value::String(text.clone()));
            }
        }
        if let Some(fast) = self.fast_mode {
            map.insert("fastMode".to_string(), Value::Bool(fast));
        }
        map
    }
}

/// The new saved environments of one account.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountChange {
    /// The account's uuid. Its key must already exist in the store.
    pub account: String,
    /// The full new list; it replaces the stored one. Local and SSH presets only.
    pub presets: Vec<Value>,
    /// Places to change, by [`place_key`]: `Some` sets the defaults of a place, `None` (or
    /// defaults with nothing set) removes them, also from the presets of that place. Places
    /// that are not named keep what they have.
    pub place_defaults: BTreeMap<String, Option<PlaceDefaults>>,
}

/// Why [`write`] or [`restore_latest`] did not start. Nothing was changed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("The Claude desktop app has no saved environments on this computer.")]
    NoStore,
    #[error("Saved environments cannot be changed on this platform yet.")]
    UnsupportedPlatform,
    #[error("The Claude desktop app is running (pid {}). Quit it first.", pids(.0))]
    AppRunning(Vec<u32>),
    #[error("Could not check whether the Claude desktop app is running: {0}")]
    ProcessesUnknown(String),
    #[error("Another program has the app's page storage open{}. Quit it first.", holder(.0))]
    StoreLocked(Option<u32>),
    #[error("The app's page storage is in a form chatkeep does not know: {0}.")]
    UnknownForm(String),
    #[error(
        "The app has no saved environments for account {0} yet. Open the app with that account once."
    )]
    AccountAbsent(String),
    #[error(
        "The saved environments of account {account} are in a form chatkeep does not know: {why}."
    )]
    AccountNotUnderstood { account: String, why: NotUnderstood },
    #[error("Account {0} is named twice in one write.")]
    AccountTwice(String),
    #[error("Environment {index} of account {account} would be dropped by the app: {reason}.")]
    InvalidPreset {
        account: String,
        /// Position in the list the caller handed over, counting from 0.
        index: usize,
        reason: String,
    },
    #[error("Account {account} would get two environments with the id \"{id}\".")]
    DuplicateId { account: String, id: String },
    #[error(
        "Account {account} would get two environments named \"{name}\" (names ignore case and outer spaces)."
    )]
    DuplicateName { account: String, name: String },
    #[error(
        "\"{place}\" is not a local or SSH place, so account {account} cannot hold defaults for it."
    )]
    InvalidPlace { account: String, place: String },
    #[error(
        "Account {account} would get {count} environments; the app keeps at most {}.",
        MAX_PRESETS
    )]
    TooManyPresets { account: String, count: usize },
    #[error(
        "The environments of account {account} would take {bytes} bytes; the app keeps at most {}.",
        MAX_JSON_BYTES
    )]
    TooLarge { account: String, bytes: usize },
    #[error(
        "The file {0} that mirrors the saved environments is in a form chatkeep does not know."
    )]
    MirrorNotUnderstood(PathBuf),
    #[error("There is no backup of the saved environments to put back.")]
    NoBackup,
    #[error(
        "The backup {expected} that was shown is not the newest backup of the saved environments any more: the newest is {newest}. Look at it again before you put it back."
    )]
    BackupChanged { expected: String, newest: String },
}

impl Refusal {
    /// Whether the reason goes away without any change to the store: the app is quit, or
    /// whoever holds the store lets go. A write refused for such a reason can wait and be
    /// tried again; any other refusal stays until something is repaired.
    pub fn passes(&self) -> bool {
        matches!(
            self,
            Refusal::AppRunning(_) | Refusal::StoreLocked(_) | Refusal::ProcessesUnknown(_)
        )
    }

    /// This refusal with nothing in it that moves for another reason than what would be
    /// written: the byte count of a value that is too large changes with every use of an
    /// environment, so it is left out.
    pub fn without_counts(&self) -> Refusal {
        match self {
            Refusal::TooLarge { account, .. } => Refusal::TooLarge {
                account: account.clone(),
                bytes: 0,
            },
            other => other.clone(),
        }
    }

    /// A word for why [`restore_latest`] refused, that stays the same when the message is
    /// worded anew: what `--json` gives as `error.reason`. None for a refusal that has none.
    pub fn reason(&self) -> Option<&'static str> {
        match self {
            Refusal::AppRunning(_) => Some("app_running"),
            Refusal::StoreLocked(_) => Some("storage_in_use"),
            Refusal::ProcessesUnknown(_) => Some("processes_unknown"),
            Refusal::NoStore => Some("no_environments"),
            Refusal::NoBackup => Some("no_backup"),
            Refusal::BackupChanged { .. } => Some("backup_changed"),
            _ => None,
        }
    }
}

fn pids(pids: &[u32]) -> String {
    pids.iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

fn holder(pid: &Option<u32>) -> String {
    pid.map(|pid| format!(" (pid {pid})")).unwrap_or_default()
}

/// What became of the store after a write failed halfway.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recovery {
    /// The store and the mirror file are back as they were, from this backup.
    Restored(PathBuf),
    /// The backup could not be put back. It is still in `backup`.
    NotRestored { backup: PathBuf, reason: String },
}

impl std::fmt::Display for Recovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Recovery::Restored(backup) => write!(
                f,
                "the saved environments were put back from the backup in {}",
                backup.display()
            ),
            Recovery::NotRestored { backup, reason } => write!(
                f,
                "the backup in {} could NOT be put back ({reason}); the saved environments may be damaged",
                backup.display()
            ),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A precondition does not hold. Nothing was changed.
    #[error("{0}")]
    Refused(#[from] Refusal),
    /// Something broke before the first change. Nothing was changed.
    #[error("the saved environments were not changed: {0:#}")]
    Unchanged(anyhow::Error),
    /// Something broke after the first change.
    #[error("writing the saved environments failed ({cause}); {recovery}")]
    Failed { cause: String, recovery: Recovery },
    /// [`restore_latest`] could not put its backup back. `intact` says whether the store is
    /// still what it was before.
    #[error("the backup in {} could not be put back ({reason}); {}", backup.display(), after_failed_restore(*.intact))]
    RestoreFailed {
        backup: PathBuf,
        reason: String,
        intact: bool,
    },
}

fn after_failed_restore(intact: bool) -> &'static str {
    if intact {
        "the storage of the Claude app is as it was"
    } else {
        "the storage of the Claude app may be damaged"
    }
}

/// Whether the desktop app showed up while chatkeep was writing. An app that started in
/// that window may have read the old values, or may write its own over the new ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppCheck {
    Clear,
    Running(Vec<u32>),
    /// The process table could not be read.
    Unknown(String),
}

/// What [`write`] did, or with `dry_run` would have done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// True when the runtime asked for a dry run: every check ran, nothing was written.
    pub dry_run: bool,
    /// Accounts whose stored value differs from what was there.
    pub changed: Vec<String>,
    /// Whether the mirror file differs from what was there.
    pub mirror_changed: bool,
    /// The backup taken before the first change. None when nothing had to change, and in a
    /// dry run.
    pub backup: Option<PathBuf>,
    pub app_after: AppCheck,
}

/// Replace the presets and place defaults of the given accounts, all in one database write.
///
/// Every other field of an account's state is carried through as it was. What is written is
/// what the page would store: presets sorted by last use, model, effort, chip level and fast
/// mode both in `placeDefaults` and in each preset of the place.
///
/// Refuses with [`Error::Refused`], changing nothing, unless the app is closed, the store is
/// unlocked and in a known form, every account has a version 4 key, and the new lists pass
/// the page's own checks and limits. After the first change any failure puts the backup back
/// and returns [`Error::Failed`], which says whether that worked.
///
/// With `rt.dry_run` every check runs and nothing is written.
pub fn write(rt: &Runtime, changes: &[AccountChange]) -> Result<Outcome, Error> {
    write_observed(rt, changes, &mut |_| {})
}

/// [`write`], calling `committed` with the database folder once the batch is on disk and
/// before it is read back. Tests use it to damage the store and see the backup come back.
#[doc(hidden)]
pub fn write_observed(
    rt: &Runtime,
    changes: &[AccountChange],
    committed: &mut dyn FnMut(&Path),
) -> Result<Outcome, Error> {
    let paths = Paths::of(&rt.layout).ok_or(Refusal::NoStore)?;
    refuse_while_in_use(rt, &paths)?;

    let rows = ldb::snapshot_rows(&paths.store).map_err(Error::Unchanged)?;
    let contents = Contents::of(&rows);
    if let Some(why) = contents.unknown_form() {
        return Err(Refusal::UnknownForm(why).into());
    }
    let Some(mut meta) = contents.meta.clone() else {
        return Err(Refusal::UnknownForm("the origin record is missing".to_string()).into());
    };
    let Mirror {
        bytes: mirror_before,
        json: mut mirror,
    } = read_mirror(&paths.mirror)?;

    let mut puts = Rows::new();
    let mut changed = Vec::new();
    let mut seen = BTreeSet::new();
    for change in changes {
        let account = &change.account;
        if !seen.insert(account.as_str()) {
            return Err(Refusal::AccountTwice(account.clone()).into());
        }
        let row = contents.accounts.get(account);
        let (length, merged) = prepared(
            change,
            row.map(|row| (&row.account, row.measure.as_ref())),
            contents.organisation_names.get(account),
        )?;
        let Some(row) = row else {
            return Err(Refusal::AccountAbsent(account.clone()).into());
        };
        // Understood above, so this cannot fail; asking again hands out the whole object.
        let (mut envelope, _) =
            understand(&row.value).map_err(|why| Refusal::AccountNotUnderstood {
                account: account.clone(),
                why,
            })?;
        set_mirror_entry(&mut mirror, account, &merged);
        envelope.insert("state".to_string(), Value::Object(merged));
        let text = Value::Object(envelope).to_string();
        if text.len() != length {
            // The size checked is not the size written: write nothing rather than trust it.
            return Err(Error::Unchanged(anyhow!(
                "the size of the new environments of account {account} was misjudged ({length} bytes, written {})",
                text.len()
            )));
        }
        let value = codec::encode_text(&text);
        if value != row.value {
            puts.insert(row.key.clone(), value);
            changed.push(account.clone());
        }
    }

    let mirror_after = mirror_bytes(&mirror).map_err(Error::Unchanged)?;
    let mirror_changed = !changes.is_empty() && mirror_before.as_deref() != Some(&mirror_after);
    let mut outcome = Outcome {
        dry_run: rt.dry_run,
        changed,
        mirror_changed,
        backup: None,
        app_after: AppCheck::Clear,
    };
    if rt.dry_run || (puts.is_empty() && !mirror_changed) {
        outcome.app_after = app_check(rt);
        return Ok(outcome);
    }

    let root = backup_root(&rt.layout);
    let backup = backup::create(&root, &paths)
        .context("the backup could not be made")
        .map_err(Error::Unchanged)?;
    outcome.backup = Some(backup.clone());
    // Old backups go only once this one has served: a write that is refused at the last
    // moment drops its own backup and must not have cost an older one.
    let failed = |cause: anyhow::Error| {
        let recovery = recover(rt, &paths, &backup);
        backup::prune(&root);
        Error::Failed {
            cause: format!("{cause:#}"),
            recovery,
        }
    };

    if !puts.is_empty() {
        // The origin's record changes with every write: the time of the change, and the
        // size of its data.
        let mut expected = rows;
        expected.extend(puts.clone());
        meta.set(Meta::LAST_MODIFIED, codec::chromium_now());
        meta.set(Meta::SIZE_BYTES, codec::origin_size(&expected));
        puts.insert(codec::META_KEY.to_vec(), meta.encode());
        expected.extend(puts.clone());

        match ldb::commit(&paths.store, &puts) {
            Ok(()) => {}
            Err(ldb::CommitError::Locked) => {
                // Nothing was written, so the backup holds nothing the store does not.
                fs::remove_dir_all(&backup).ok();
                return Err(Refusal::StoreLocked(None).into());
            }
            Err(ldb::CommitError::Failed(err)) => return Err(failed(err)),
        }
        committed(&paths.store);
        ldb::verify(&paths.store, &puts, &expected).map_err(&failed)?;
    }
    if mirror_changed {
        write_mirror(&paths.mirror, &mirror_after).map_err(&failed)?;
    }
    backup::prune(&root);
    outcome.app_after = app_check(rt);
    Ok(outcome)
}

/// How long one account's stored value is after `change`, with its new state: or why the
/// app would not take it. `row` is the account in the store and the measure of its value;
/// `taken` the names of its cloud environments. [`write`] asks it for every account it
/// writes, and [`refusal`] asks it without writing.
fn prepared(
    change: &AccountChange,
    row: Option<(&Account, Option<&Measure>)>,
    taken: Option<&BTreeSet<String>>,
) -> Result<(usize, Map<String, Value>), Refusal> {
    let account = &change.account;
    let Some((stored, measure)) = row else {
        return Err(Refusal::AccountAbsent(account.clone()));
    };
    let (state, measure) = match (stored, measure) {
        (Account::Known(state), Some(measure)) => (state, measure),
        (Account::NotUnderstood(why), _) => {
            return Err(Refusal::AccountNotUnderstood {
                account: account.clone(),
                why: *why,
            });
        }
        (Account::Known(_), None) => {
            return Err(Refusal::AccountNotUnderstood {
                account: account.clone(),
                why: NotUnderstood::NoState,
            });
        }
    };
    check(change, taken)?;
    let merged = rules::merged_state(&state.raw, &change.presets, &change.place_defaults);
    let length = measure.after(&merged);
    if length > MAX_JSON_BYTES {
        return Err(Refusal::TooLarge {
            account: account.clone(),
            bytes: length,
        });
    }
    Ok((length, merged))
}

/// Why the file that mirrors the saved environments keeps [`write`] from writing now, in
/// the words of the error the write would give: the same reading of it. None when it may.
pub fn mirror_problem(layout: &Layout) -> Option<String> {
    let paths = Paths::of(layout)?;
    read_mirror(&paths.mirror).err().map(|err| err.to_string())
}

/// Why [`write`] would refuse `changes` for what they are, against the store as `store`
/// read it: the checks the write makes of every account before it writes anything. None
/// when it would take them. Whether the store may be written now (the app, a lock) is not
/// asked here.
pub fn refusal(store: &Store, changes: &[AccountChange]) -> Option<Refusal> {
    let mut seen = BTreeSet::new();
    for change in changes {
        let account = &change.account;
        if !seen.insert(account.as_str()) {
            return Some(Refusal::AccountTwice(account.clone()));
        }
        let row = store
            .accounts
            .get(account)
            .map(|stored| (stored, store.measures.get(account)));
        if let Err(refusal) = prepared(change, row, store.taken_names.get(account)) {
            return Some(refusal);
        }
    }
    None
}

/// What [`restore_latest`] put back, or with `dry_run` would put back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restored {
    /// The backup that was put back.
    pub backup: PathBuf,
    /// What names that backup: the name of its folder. [`restore_backup`] takes it.
    pub id: String,
    /// When that backup was taken: the moment the whole store went back to.
    pub taken_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The backup taken of the store as it was right before, so the restore can be undone
    /// by restoring once more. None in a dry run.
    pub replaced: Option<PathBuf>,
}

/// Put the newest backup back: the database folder and the mirror file as they were before
/// the last write that changed something. This is the whole page storage of the app, so
/// everything the app stored there since, for every account, goes back with it.
///
/// What is there now is backed up first, the same way, so restoring once more undoes it.
/// Refuses while the app runs. With `rt.dry_run` it only reports which backup it would take.
pub fn restore_latest(rt: &Runtime) -> Result<Restored, Error> {
    restore_backup(rt, None)
}

/// [`restore_latest`], but when `expected` names a backup (its [`Restored::id`], as a dry run
/// showed it), only that one: when the newest backup is another one, it refuses and changes
/// nothing, so a backup made since the user looked is never put back unseen.
pub fn restore_backup(rt: &Runtime, expected: Option<&str>) -> Result<Restored, Error> {
    let paths = Paths::of(&rt.layout).ok_or(Refusal::NoStore)?;
    refuse_while_in_use(rt, &paths)?;
    let root = backup_root(&rt.layout);
    let backup = backup::newest(&root).ok_or(Refusal::NoBackup)?;
    let id = backup::id(&backup);
    if let Some(expected) = expected
        && expected != id
    {
        return Err(Refusal::BackupChanged {
            expected: expected.to_string(),
            newest: id,
        }
        .into());
    }
    let mut restored = Restored {
        taken_at: backup::taken_at(&backup),
        backup: backup.clone(),
        id,
        replaced: None,
    };
    if rt.dry_run {
        return Ok(restored);
    }
    let replaced = backup::create(&root, &paths)
        .context("what is there now could not be backed up first")
        .map_err(Error::Unchanged)?;
    if let Err(failed) = backup::restore(&backup, &paths) {
        if failed.intact {
            // Nothing changed, so the copy of it is of no use.
            fs::remove_dir_all(&replaced).ok();
        }
        return Err(Error::RestoreFailed {
            backup,
            reason: format!("{:#}", failed.reason),
            intact: failed.intact,
        });
    }
    backup::prune(&root);
    restored.replaced = Some(replaced);
    Ok(restored)
}

/// What keeps [`write`] from starting right now, before it looks at any account: no store,
/// a platform chatkeep cannot write on, a running app, or a store someone holds. Nothing
/// when a write may start. The store itself is not opened.
pub fn busy(rt: &Runtime) -> Option<Refusal> {
    let Some(paths) = Paths::of(&rt.layout) else {
        return Some(Refusal::NoStore);
    };
    refuse_while_in_use(rt, &paths).err()
}

/// The store may only be opened when nobody else has it: the app keeps its values in memory
/// and would write them over anything changed underneath it.
fn refuse_while_in_use(rt: &Runtime, paths: &Paths) -> Result<(), Refusal> {
    if !lock::CAN_PROBE {
        return Err(Refusal::UnsupportedPlatform);
    }
    let processes = rt
        .processes
        .processes()
        .map_err(|err| Refusal::ProcessesUnknown(format!("{err:#}")))?;
    let apps = live::desktop_apps(&processes);
    if !apps.is_empty() {
        return Err(Refusal::AppRunning(apps));
    }
    // The process table can miss an app that runs from an unusual place; the lock cannot.
    match lock::probe(&paths.store.join("LOCK")) {
        Ok(lock::Holder::Free) => Ok(()),
        Ok(lock::Holder::Held(pid)) => Err(Refusal::StoreLocked(pid)),
        Err(err) => Err(Refusal::UnknownForm(format!(
            "its lock file cannot be queried ({err})"
        ))),
    }
}

fn app_check(rt: &Runtime) -> AppCheck {
    match rt.processes.processes() {
        Err(err) => AppCheck::Unknown(format!("{err:#}")),
        Ok(processes) => {
            let apps = live::desktop_apps(&processes);
            if apps.is_empty() {
                AppCheck::Clear
            } else {
                AppCheck::Running(apps)
            }
        }
    }
}

/// Put the backup back after a failed write, unless the app has started meanwhile: swapping
/// the folder under a running app would do more harm than the failed write.
fn recover(rt: &Runtime, paths: &Paths, backup: &Path) -> Recovery {
    let not_restored = |reason: String| Recovery::NotRestored {
        backup: backup.to_path_buf(),
        reason,
    };
    if let Err(refusal) = refuse_while_in_use(rt, paths) {
        return not_restored(refusal.to_string());
    }
    match backup::restore(backup, paths) {
        Ok(()) => Recovery::Restored(backup.to_path_buf()),
        Err(failed) => not_restored(format!("{:#}", failed.reason)),
    }
}

/// The page's own checks on a new list, so nothing is written that it would drop or rename.
fn check(
    change: &AccountChange,
    organisation_names: Option<&BTreeSet<String>>,
) -> Result<(), Refusal> {
    let account = &change.account;
    for (index, preset) in change.presets.iter().enumerate() {
        if let Some(reason) = rules::preset_problem(preset) {
            return Err(Refusal::InvalidPreset {
                account: account.clone(),
                index,
                reason,
            });
        }
    }
    if change.presets.len() > MAX_PRESETS {
        return Err(Refusal::TooManyPresets {
            account: account.clone(),
            count: change.presets.len(),
        });
    }
    if let Some(id) = rules::duplicate_id(&change.presets) {
        return Err(Refusal::DuplicateId {
            account: account.clone(),
            id,
        });
    }
    let taken = organisation_names.cloned().unwrap_or_default();
    if let Some(name) = rules::duplicate_name(&change.presets, &taken) {
        return Err(Refusal::DuplicateName {
            account: account.clone(),
            name,
        });
    }
    if let Some(place) = change
        .place_defaults
        .keys()
        .find(|place| !rules::is_machine_place(place))
    {
        return Err(Refusal::InvalidPlace {
            account: account.clone(),
            place: place.clone(),
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------
// The mirror file
// ---------------------------------------------------------------------------------------

/// The mirror file as it is.
struct Mirror {
    /// Its bytes, when it exists.
    bytes: Option<Vec<u8>>,
    /// Its JSON object; empty for a missing file.
    json: Map<String, Value>,
}

fn read_mirror(path: &Path) -> Result<Mirror, Error> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Mirror {
                bytes: None,
                json: Map::new(),
            });
        }
        Err(err) => {
            return Err(Error::Unchanged(
                anyhow!(err).context(format!("failed to read {}", path.display())),
            ));
        }
    };
    let not_understood = || Refusal::MirrorNotUnderstood(path.to_path_buf());
    let Ok(Value::Object(json)) = serde_json::from_slice::<Value>(&bytes) else {
        return Err(not_understood().into());
    };
    if json
        .get("byAccount")
        .is_some_and(|accounts| !accounts.is_object())
    {
        return Err(not_understood().into());
    }
    Ok(Mirror {
        bytes: Some(bytes),
        json,
    })
}

/// Set what the app mirrors of one account: its presets, the local built-in and whether the
/// list was seeded. Other accounts, and anything else in the entry, stay.
fn set_mirror_entry(mirror: &mut Map<String, Value>, account: &str, state: &Map<String, Value>) {
    let accounts = mirror
        .entry("byAccount")
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(accounts) = accounts.as_object_mut() else {
        return;
    };
    let entry = accounts
        .entry(account)
        .or_insert_with(|| Value::Object(Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    let Some(entry) = entry.as_object_mut() else {
        return;
    };
    let mut built_ins = Map::new();
    let local = state
        .get("builtIns")
        .and_then(|built_ins| built_ins.get("local"));
    if let Some(local) = local.filter(|local| rules::truthy(Some(local))) {
        built_ins.insert("local".to_string(), local.clone());
    }
    entry.insert(
        "presets".to_string(),
        state
            .get("presets")
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new())),
    );
    entry.insert("builtIns".to_string(), Value::Object(built_ins));
    entry.insert(
        "seededFromDraft".to_string(),
        Value::Bool(state.get("seededFromDraft") == Some(&Value::Bool(true))),
    );
}

/// The file as the app writes it: indented with tabs, no newline at the end.
fn mirror_bytes(mirror: &Map<String, Value>) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b"\t");
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, formatter);
    serde::Serialize::serialize(mirror, &mut serializer)?;
    Ok(out)
}

/// Replace the mirror file in one step, readable by its owner only: it holds folder paths.
fn write_mirror(path: &Path, bytes: &[u8]) -> Result<()> {
    fsops::write_atomic(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("failed to set the mode of {}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The length a measure gives is the length of the value written out whole.
    #[test]
    fn a_measure_knows_the_length_of_the_value_after_a_change() {
        let presets = [json!({"id": "n", "name": "New", "lastUsedAt": 12,
            "target": {"kind": "local", "cwd": "/n"}, "settings": {"modelId": "opus"}})];
        let defaults = BTreeMap::from([(
            "local::/n".to_string(),
            Some(PlaceDefaults {
                model_id: Some("opus".to_string()),
                ..PlaceDefaults::default()
            }),
        )]);
        let states = [
            json!({}),
            json!({"presets": []}),
            json!({"placeDefaults": {}}),
            json!({"builtIns": {"a": 1}, "presets": [{"id": "o", "name": "Old"}],
                "placeDefaults": {"local::/o": {"modelId": "x"}}, "padding": "x".repeat(4000)}),
            json!({"padding": "é\"\\\n", "presets": [], "zz": [1, 2.5, null, true]}),
        ];
        for state in states {
            let state = state.as_object().cloned().unwrap_or_default();
            let envelope = json!({"state": state, "version": 4, "other": "kept"})
                .as_object()
                .cloned()
                .unwrap_or_default();
            let measure = Measure::of(&envelope, &state);
            for (presets, defaults) in [(&presets[..], &defaults), (&[][..], &BTreeMap::new())] {
                let merged = rules::merged_state(&state, presets, defaults);
                let mut whole = envelope.clone();
                whole.insert("state".to_string(), Value::Object(merged.clone()));
                assert_eq!(
                    measure.after(&merged),
                    Value::Object(whole).to_string().len(),
                    "{state:?}"
                );
            }
        }
    }
}
