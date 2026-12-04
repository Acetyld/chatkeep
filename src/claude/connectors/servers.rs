//! Connectors: the ones each account has on Anthropic's side, as the app wrote them down in
//! its chat records, next to the servers that are local on this machine.

use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::address::{self, Address, clean};
use super::args::{ConnectorLocalArgs, Transport};
use super::tool::ClaudeCli;
use super::{People, reach_warning, record_time};
use crate::claude::sync::{self, LocalChange};
use crate::claude::{Layout, Runtime, config, desktop};
use crate::engine::Report;
use crate::ui;

/// How far back the chats of an account count. One chat record holds the connectors that
/// chat was started with: the web page hands them over per chat, without the ones that were
/// switched off or not connected then. So one record says too little, and the records of
/// these days together say what the account has.
pub const WINDOW: Duration = Duration::from_secs(14 * 24 * 60 * 60);
/// How old the newest record of an account may be for chatkeep to say that the account
/// lacks something. Older than this, what it lacks is unknown.
pub const FRESH: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// Where a local server is set up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// `mcpServers` in `.claude.json`: Claude Code, in a terminal and in the app's Code tab.
    ClaudeCode,
    /// `mcpServers` in the app's `claude_desktop_config.json`: Chat and Cowork.
    DesktopConfig,
    /// An extension installed in the desktop app.
    Extension,
}

impl Source {
    pub fn word(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude_code",
            Self::DesktopConfig => "desktop_config",
            Self::Extension => "extension",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::DesktopConfig => "desktop app settings",
            Self::Extension => "desktop app extension",
        }
    }
}

#[derive(Debug, Clone)]
pub struct LocalServer {
    /// Its name, safe to print.
    pub name: String,
    pub source: Source,
    /// `http`, `sse` or `stdio`.
    pub transport: String,
    pub address: Option<Address>,
    /// Whether chatkeep can remove it: Claude Code has it, under a name that can be handed
    /// to Claude Code exactly as it is.
    pub removable: bool,
}

/// A connector as one account has it.
#[derive(Debug, Clone)]
pub struct Seen {
    /// `ACCOUNT/ORGANIZATION`.
    pub member: String,
    pub uuid: String,
    pub name: String,
    /// The newest chat of the account that had it.
    pub seen_at: Option<SystemTime>,
}

#[derive(Debug, Clone)]
pub struct Row {
    /// What names the row in the output and on the command line. It never holds a hidden
    /// part: rows that look the same without those get a number.
    pub key: String,
    pub name: String,
    pub address: Option<Address>,
    /// Anthropic runs it; it comes with the account.
    pub built_in: bool,
    pub accounts: Vec<Seen>,
    /// The accounts with recent chats of which none had this one.
    pub missing_in: Vec<String>,
    pub local: Vec<LocalServer>,
}

impl Row {
    /// The Claude Code servers with this address: they work under every account in the Code
    /// tab.
    pub fn claude_code_servers(&self) -> Vec<&LocalServer> {
        self.local
            .iter()
            .filter(|server| server.source == Source::ClaudeCode)
            .collect()
    }

    pub fn in_claude_code(&self) -> Option<&LocalServer> {
        self.claude_code_servers().into_iter().next()
    }

    /// The address to connect to, when it is a web address and nothing of it is hidden.
    pub fn url(&self) -> Option<&str> {
        self.address.as_ref().and_then(Address::open_url)
    }

    /// Whether the user has to type the address: part of the known one is hidden.
    pub fn needs_typed_url(&self) -> bool {
        self.address
            .as_ref()
            .is_some_and(|address| address.web && address.masked)
    }

    /// Why this row cannot be made local, in a sentence for a tooltip.
    pub fn blocked(&self) -> Option<String> {
        if self.built_in {
            return Some(
                "Anthropic runs this connector itself. It comes with the account.".to_string(),
            );
        }
        if let Some(server) = self.in_claude_code() {
            return Some(format!("Already local as {}.", server.name));
        }
        if self.accounts.is_empty() {
            return Some("No account has this as a connector.".to_string());
        }
        if self.address.as_ref().is_some_and(|address| !address.web) {
            return Some("Its address is not a web address (http or https).".to_string());
        }
        None
    }

    /// The accounts that also have this connector while it is local in Claude Code.
    pub fn duplicate_in(&self) -> Vec<String> {
        if self.in_claude_code().is_none() {
            return Vec::new();
        }
        self.accounts
            .iter()
            .map(|seen| seen.member.clone())
            .collect()
    }

    pub fn suggested_name(&self) -> String {
        address::local_name(&self.name)
    }

    fn matches(&self, spec: &str) -> bool {
        let same = |text: &str| text.eq_ignore_ascii_case(spec);
        same(&self.name)
            || same(&self.key)
            || self.accounts.iter().any(|seen| same(&seen.name))
            || self.local.iter().any(|server| same(&server.name))
    }
}

/// What the chat records of one account say, and how much that is worth.
#[derive(Debug, Clone)]
pub struct Evidence {
    /// The last activity of the newest record that listed connectors.
    pub newest: Option<SystemTime>,
    /// How many records the list of the account was put together from.
    pub records: usize,
    /// Whether `newest` is recent enough to say what the account lacks.
    pub fresh: bool,
}

#[derive(Debug, Clone)]
pub struct Overview {
    pub people: People,
    /// Per account with at least one record that listed connectors.
    pub evidence: BTreeMap<String, Evidence>,
    pub rows: Vec<Row>,
    /// The `claude` command the writes go through, when there is one.
    pub cli: Option<PathBuf>,
}

impl Overview {
    pub fn load(rt: &Runtime) -> Result<Self> {
        let people = People::load(rt)?;
        let found = evidence(&rt.layout)?;
        let local = local_servers(&rt.layout)?;
        let rows = rows(&people, &found, local, &mark_key(rt)?);
        Ok(Self {
            people,
            evidence: found
                .into_iter()
                .map(|(member, found)| (member, found.summary))
                .collect(),
            rows,
            cli: super::tool::find(&rt.layout),
        })
    }

    /// The accounts chatkeep cannot say of what they lack: no record lists connectors, or
    /// the newest one is too old.
    pub fn unknown(&self) -> Vec<String> {
        self.people
            .members
            .iter()
            .map(|member| member.id())
            .filter(|id| !self.evidence.get(id).is_some_and(|found| found.fresh))
            .collect()
    }

    /// The row `spec` names: by its key, a name, or the whole address. An address is never
    /// repeated in the error.
    pub fn find(&self, spec: &str) -> Result<&Row> {
        let spec = spec.trim();
        let typed = address::address(spec);
        let found: Vec<&Row> = self
            .rows
            .iter()
            .filter(|row| {
                row.matches(spec)
                    || (typed.web
                        && row
                            .address
                            .as_ref()
                            .is_some_and(|address| address.same_as(&typed)))
            })
            .collect();
        match found.as_slice() {
            [row] => Ok(row),
            // What was typed is not repeated: it may be an address or a key.
            [] => Err(ui::hinted(
                "nothing matched: no connector or local server has that name, key or address",
                "chatkeep claude connectors ls shows what there is.",
            )),
            several => bail!(
                "that matches several: {}. Pass one of those.",
                several
                    .iter()
                    .map(|row| row.key.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

/// The key the marks in row keys are made with: 32 random bytes in chatkeep's home, made
/// the first time they are needed. A dry run writes nothing, so without a key it uses one
/// for this run only.
fn mark_key(rt: &Runtime) -> Result<Vec<u8>> {
    let file = rt.layout.chatkeep_home.join("connector-key");
    if let Ok(key) = fs::read(&file)
        && key.len() == 32
    {
        return Ok(key);
    }
    let key: Vec<u8> = [uuid::Uuid::new_v4(), uuid::Uuid::new_v4()]
        .iter()
        .flat_map(|part| *part.as_bytes())
        .collect();
    if !rt.dry_run {
        crate::engine::fsops::write_atomic(&file, &key)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
        }
    }
    Ok(key)
}

struct Sighting {
    address: Address,
    uuid: String,
    name: String,
    at: SystemTime,
}

struct Found {
    summary: Evidence,
    connectors: Vec<Sighting>,
}

/// Per account and organization, the connectors its chats of the last days had.
fn evidence(layout: &Layout) -> Result<BTreeMap<String, Found>> {
    let mut found = BTreeMap::new();
    let Some(root) = layout.desktop_sessions_dir() else {
        return Ok(found);
    };
    for account in desktop::subdirs(&root)? {
        for organization in desktop::subdirs(&account)? {
            if let Some(evidence) = account_evidence(&organization)? {
                found.insert(
                    format!(
                        "{}/{}",
                        desktop::name_of(&account),
                        desktop::name_of(&organization)
                    ),
                    evidence,
                );
            }
        }
    }
    Ok(found)
}

/// The connectors one record lists: uuid, name and address of each.
type Listed = Vec<(String, String, String)>;

fn account_evidence(dir: &Path) -> Result<Option<Found>> {
    // A clock that is a little ahead is no reason to drop a record; a day is.
    let limit = SystemTime::now() + Duration::from_secs(24 * 60 * 60);
    let mut files: Vec<(SystemTime, PathBuf)> = fs::read_dir(dir)
        .with_context(|| format!("failed to read {}", dir.display()))?
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("local_") && name.ends_with(".json")
        })
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        // A file dated in the future has no date to go by: it would push every real record
        // out of the window.
        .filter(|(modified, _)| *modified <= limit)
        .collect();
    files.sort_by(|a, b| b.cmp(a));
    // When a record was last active, and what it listed.
    let mut records: Vec<(SystemTime, Listed)> = Vec::new();
    let mut newest: Option<SystemTime> = None;
    for (modified, file) in files {
        // The app writes a record at its last activity or later, so once the files are
        // older than the window no further one can fall inside it.
        if newest.is_some_and(|newest| modified + WINDOW < newest) {
            break;
        }
        // A record the app is writing, or one chatkeep copied from another account (it has
        // no connectors of its own), says nothing.
        let Ok(raw) = fs::read_to_string(&file) else {
            continue;
        };
        let Ok(json) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(list) = json.get("remoteMcpServersConfig").and_then(Value::as_array) else {
            continue;
        };
        let text = |entry: &Value, key: &str| {
            clean(entry.get(key).and_then(Value::as_str).unwrap_or_default())
        };
        let connectors: Listed = list
            .iter()
            .filter_map(|entry| {
                let url = entry.get("url").and_then(Value::as_str)?;
                Some((text(entry, "uuid"), text(entry, "name"), url.to_string()))
            })
            .collect();
        // A chat that started before the connectors were loaded lists none. That says
        // nothing about the account.
        if connectors.is_empty() {
            continue;
        }
        // The date of the file is only a stand-in: a restore or an editor changes it.
        let at = json
            .get("lastActivityAt")
            .and_then(Value::as_i64)
            .and_then(record_time)
            .unwrap_or(modified);
        newest = Some(newest.map_or(at, |newest| newest.max(at)));
        records.push((at, connectors));
    }
    let Some(newest) = newest else {
        return Ok(None);
    };
    records.retain(|(at, _)| *at + WINDOW >= newest);
    records.sort_by_key(|record| std::cmp::Reverse(record.0));
    let mut connectors: Vec<Sighting> = Vec::new();
    for (at, list) in &records {
        for (uuid, name, url) in list {
            let found = address::address(url);
            // The records go from new to old, so the first sighting is the newest.
            if !connectors
                .iter()
                .any(|sighting| sighting.address.same_as(&found))
            {
                connectors.push(Sighting {
                    address: found,
                    uuid: uuid.clone(),
                    name: name.clone(),
                    at: *at,
                });
            }
        }
    }
    let fresh = SystemTime::now()
        .duration_since(newest)
        .map_or(true, |age| age <= FRESH);
    Ok(Some(Found {
        summary: Evidence {
            newest: Some(newest),
            records: records.len(),
            fresh,
        },
        connectors,
    }))
}

/// Name, kind and address of every server in a `mcpServers` object. Commands, arguments,
/// headers and environment values are not read: they can hold secrets.
fn servers_of(json: &Value, source: Source) -> Vec<LocalServer> {
    let Some(servers) = json.get("mcpServers").and_then(Value::as_object) else {
        return Vec::new();
    };
    servers
        .iter()
        .map(|(raw, server)| {
            let url = server.get("url").and_then(Value::as_str);
            let transport = server
                .get("type")
                .and_then(Value::as_str)
                .map(clean)
                .unwrap_or_else(|| if url.is_some() { "http" } else { "stdio" }.to_string());
            let name = clean(raw);
            LocalServer {
                removable: source == Source::ClaudeCode
                    && name == *raw
                    && address::valid_local_name(raw),
                name,
                source,
                transport,
                address: url.map(address::address),
            }
        })
        .collect()
}

pub fn local_servers(layout: &Layout) -> Result<Vec<LocalServer>> {
    let mut found = Vec::new();
    if let Some(json) = config::read(&layout.config_file)? {
        found.extend(servers_of(&json, Source::ClaudeCode));
    }
    if let Some(dir) = &layout.desktop_dir {
        // The app's own files may be half written or hand edited; an unreadable one hides
        // its servers rather than the whole overview.
        if let Ok(Some(json)) = config::read(&dir.join("claude_desktop_config.json")) {
            found.extend(servers_of(&json, Source::DesktopConfig));
        }
        if let Ok(Some(json)) = config::read(&dir.join("extensions-installations.json")) {
            let extensions = json.get("extensions").and_then(Value::as_object);
            for (id, extension) in extensions.into_iter().flatten() {
                let manifest = extension.get("manifest");
                let name = ["display_name", "name"]
                    .iter()
                    .find_map(|key| manifest?.get(key)?.as_str())
                    .unwrap_or(id);
                found.push(LocalServer {
                    name: clean(name),
                    source: Source::Extension,
                    transport: "stdio".to_string(),
                    address: None,
                    removable: false,
                });
            }
        }
    }
    Ok(found)
}

/// The name most accounts use for a connector; the first in the alphabet when they tie.
fn common_name(seen: &[Seen]) -> String {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for entry in seen {
        *counts.entry(entry.name.as_str()).or_default() += 1;
    }
    counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))
        .map(|(name, _)| name.to_string())
        .unwrap_or_default()
}

fn rows(
    people: &People,
    found: &BTreeMap<String, Found>,
    local: Vec<LocalServer>,
    mark_key: &[u8],
) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::new();
    for (member, account) in found {
        for sighting in &account.connectors {
            let position = rows.iter().position(|row| {
                row.address
                    .as_ref()
                    .is_some_and(|address| address.same_as(&sighting.address))
            });
            let index = position.unwrap_or_else(|| {
                rows.push(Row {
                    key: String::new(),
                    name: String::new(),
                    built_in: address::built_in(&sighting.address.host),
                    address: Some(sighting.address.clone()),
                    accounts: Vec::new(),
                    missing_in: Vec::new(),
                    local: Vec::new(),
                });
                rows.len() - 1
            });
            rows[index].accounts.push(Seen {
                member: member.clone(),
                uuid: sighting.uuid.clone(),
                name: sighting.name.clone(),
                seen_at: Some(sighting.at),
            });
        }
    }
    for row in &mut rows {
        row.name = common_name(&row.accounts);
        if !row.built_in {
            row.missing_in = people
                .members
                .iter()
                .map(|member| member.id())
                .filter(|id| found.get(id).is_some_and(|found| found.summary.fresh))
                .filter(|id| !row.accounts.iter().any(|seen| &seen.member == id))
                .collect();
        }
    }
    for server in local {
        let web = server.address.as_ref().filter(|address| address.web);
        let position = web.and_then(|address| {
            rows.iter().position(|row| {
                row.address
                    .as_ref()
                    .is_some_and(|other| other.same_as(address))
            })
        });
        match position {
            Some(index) => rows[index].local.push(server),
            None => rows.push(Row {
                key: match web {
                    Some(_) => String::new(),
                    None => format!("local:{}:{}", server.source.word(), server.name),
                },
                name: server.name.clone(),
                address: server.address.clone(),
                built_in: false,
                accounts: Vec::new(),
                missing_in: Vec::new(),
                local: vec![server],
            }),
        }
    }
    // A key shows no hidden part, so two rows can look the same there. A row whose address
    // has a hidden part therefore always carries a mark of the whole address, made with this
    // machine's own key: it stays the same when other rows come and go, and tells nothing.
    for row in &mut rows {
        if let (true, Some(address)) = (row.key.is_empty(), &row.address) {
            row.key = if address.masked {
                format!("{} #{}", address.base_key(), address.mark(mark_key, 8))
            } else {
                address.base_key()
            };
        }
    }
    // What the user set up comes first, what Anthropic adds by itself last.
    rows.sort_by(|a, b| {
        a.built_in
            .cmp(&b.built_in)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.key.cmp(&b.key))
    });
    rows
}

/// A change to the local servers, ready to show and to run.
#[derive(Debug, Clone)]
pub struct Plan {
    pub title: &'static str,
    /// The name of the local server it adds or removes.
    pub local_name: String,
    /// What Claude Code is asked to do, with every hidden part of an address left out.
    pub command: String,
    args: Vec<String>,
    /// Whether the address in `args` is one the user typed, or one with a hidden part.
    typed: bool,
    pub report: Report,
    /// The accounts the change reaches, by label.
    pub affected: Vec<String>,
    /// Why nothing has to be done, when that is so.
    pub nothing: bool,
    /// What the user does next, after a run that changed something.
    pub next_step: Option<String>,
    /// The address the new server has to have afterwards.
    expect: Option<Address>,
    expect_present: bool,
}

fn typed_address(raw: &str) -> Result<Address> {
    let found = address::address(raw);
    if !found.web {
        return Err(ui::hinted(
            "the address has to be a web address",
            "Type it with https:// in front, as the connector has it in Claude.",
        ));
    }
    Ok(found)
}

fn words(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| part.to_string()).collect()
}

fn affected(people: &People) -> Vec<String> {
    people
        .members
        .iter()
        .map(|member| people.label(member))
        .collect()
}

pub fn plan_make_local(overview: &Overview, args: &ConnectorLocalArgs) -> Result<Plan> {
    let spec = args
        .connector
        .as_deref()
        .context("make-local needs the connector")?;
    let row = overview.find(spec)?;
    let mut report = Report::default();
    let nothing = |name: &str, mut report: Report, line: String| {
        report.skipped.push(line);
        Plan {
            title: "Make connector local",
            local_name: name.to_string(),
            command: String::new(),
            args: Vec::new(),
            typed: false,
            report,
            affected: affected(&overview.people),
            nothing: true,
            next_step: None,
            expect: None,
            expect_present: true,
        }
    };
    let known = row.address.as_ref();
    // An address counts as typed when the user gave it whole: with --url, or as the
    // connector. A row key is no address: it only names the row.
    let typed = match &args.url {
        Some(url) => Some(typed_address(url)?),
        None => Some(address::address(spec))
            .filter(|found| found.web && known.is_some_and(|known| known.same_as(found))),
    };
    let was_typed = typed.is_some();
    let linked = match (&typed, known) {
        (Some(typed), Some(known)) => typed.same_as(known),
        (Some(_), None) => false,
        (None, _) => true,
    };
    if !linked && args.name.is_none() {
        return Err(ui::hinted(
            format!(
                "the address you typed is not the address {} has in the account",
                row.name
            ),
            "Check it in Claude, or pass --name NAME to add what you typed as a separate local server.",
        ));
    }
    let local_name = match &args.name {
        Some(name) if address::valid_local_name(name) => name.clone(),
        Some(name) => {
            return Err(ui::hinted(
                format!("{} cannot be the name of a local server", clean(name)),
                "Use letters, digits, - and _ only, and start with a letter or a digit.",
            ));
        }
        None => row.suggested_name(),
    };
    let target = if linked {
        if let Some(server) = row.in_claude_code() {
            let line = format!("{} is local already, as {}", row.name, server.name);
            return Ok(nothing(&server.name, report, line));
        }
        if let Some(reason) = row.blocked() {
            bail!("{} cannot be made local. {reason}", row.name);
        }
        match (typed, known) {
            (Some(typed), _) => typed,
            (None, Some(known)) if known.open_url().is_some() => known.clone(),
            _ => {
                return Err(ui::lacking(
                    ui::Lacking::Argument,
                    format!(
                        "the address of {} is partly hidden because it may hold a secret",
                        row.name
                    ),
                    "Type the address yourself with --url URL.",
                ));
            }
        }
    } else {
        let typed = typed.context("a separate server needs an address")?;
        let same = overview
            .rows
            .iter()
            .flat_map(Row::claude_code_servers)
            .find(|server| {
                server
                    .address
                    .as_ref()
                    .is_some_and(|address| address.same_as(&typed))
            });
        if let Some(server) = same {
            let line = format!("that address is local already, as {}", server.name);
            return Ok(nothing(&server.name, report, line));
        }
        report.warnings.push(format!(
            "This adds {local_name} as a separate local server. It is not linked to {}: the address you typed is not the one {} has in the account.",
            row.name, row.name
        ));
        typed
    };
    let taken = overview
        .rows
        .iter()
        .flat_map(Row::claude_code_servers)
        .any(|server| server.name.eq_ignore_ascii_case(&local_name));
    if taken {
        return Err(ui::hinted(
            format!("a local server named {local_name} exists already, with another address"),
            "Pass another name with --name NAME.",
        ));
    }
    // Only an http or https address, as the parser writes it out, is handed to Claude Code.
    let url = target
        .typed_url()
        .context("the address is not a web address")?
        .to_string();
    let transport = args.transport.unwrap_or_else(|| {
        let path = url.split(['?', '#']).next().unwrap_or_default();
        if path.trim_end_matches('/').ends_with("/sse") {
            Transport::Sse
        } else {
            Transport::Http
        }
    });
    let run = words(&[
        "mcp",
        "add",
        "--transport",
        transport.word(),
        "--scope",
        "user",
        "--",
        &local_name,
        &url,
    ]);
    let mut display = run.clone();
    if let Some(last) = display.last_mut() {
        *last = target.shown.clone();
    }
    report.applied.push(format!(
        "add {} as local server {local_name} ({}, {})",
        if linked {
            row.name.as_str()
        } else {
            "the address you typed"
        },
        transport.word(),
        target.shown
    ));
    report.warnings.extend(reach_warning(&overview.people));
    if linked && !row.accounts.is_empty() {
        let also: Vec<String> = row
            .accounts
            .iter()
            .map(|seen| overview.people.label_of(&seen.member))
            .collect();
        report.warnings.push(format!(
            "These accounts keep their own connector for it: {}. Claude Code in a terminal then shows the local one only; the Code tab of the desktop app may list its tools twice.",
            also.join(", ")
        ));
    }
    Ok(Plan {
        title: "Make connector local",
        next_step: Some(format!(
            "Sign in once: type /mcp in Claude Code, pick {local_name} and connect. That sign-in is kept for every account."
        )),
        local_name,
        command: ClaudeCli::line(&display),
        args: run,
        // An address the user typed, or one with a hidden part, is never repeated.
        typed: target.open_url().is_none() || was_typed,
        report,
        affected: affected(&overview.people),
        nothing: false,
        expect: Some(target),
        expect_present: true,
    })
}

pub fn plan_remove_local(overview: &Overview, spec: &str) -> Result<Plan> {
    let spec = spec.trim();
    let all: Vec<&LocalServer> = overview
        .rows
        .iter()
        .flat_map(Row::claude_code_servers)
        .collect();
    // A name removes the server of that name, and no other one on the same address.
    let by_name = all
        .iter()
        .find(|server| server.name == spec)
        .or_else(|| {
            let mut loose = all
                .iter()
                .filter(|server| server.name.eq_ignore_ascii_case(spec));
            match (loose.next(), loose.next()) {
                (Some(server), None) => Some(server),
                _ => None,
            }
        })
        .copied();
    let server = match by_name {
        Some(server) => server,
        None => {
            let row = overview.find(spec)?;
            match row.claude_code_servers().as_slice() {
                [server] => *server,
                [] => {
                    if let Some(server) = row.local.first() {
                        return Err(ui::hinted(
                            format!(
                                "{} is set up in the {}, not in Claude Code",
                                server.name,
                                server.source.label()
                            ),
                            match server.source {
                                Source::Extension => {
                                    "Remove it in the Claude app: Settings, Extensions."
                                }
                                _ => "Remove it in the Claude app: Settings, Developer.",
                            },
                        ));
                    }
                    return Err(ui::hinted(
                        format!("{} is not local on this machine", row.name),
                        "It lives in the accounts that have it: chatkeep claude connectors todo shows where to remove it.",
                    ));
                }
                several => {
                    return Err(ui::hinted(
                        format!(
                            "several local servers have that address: {}",
                            several
                                .iter()
                                .map(|server| server.name.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                        "Pass the name of the one to remove.",
                    ));
                }
            }
        }
    };
    if !server.removable {
        return Err(ui::hinted(
            format!(
                "{} has a name chatkeep does not hand to Claude Code",
                server.name
            ),
            "Remove it yourself with claude mcp remove.",
        ));
    }
    let args = words(&["mcp", "remove", "--scope", "user", "--", &server.name]);
    let mut report = Report::default();
    report
        .applied
        .push(format!("remove local server {}", server.name));
    if !overview.people.members.is_empty() {
        report.warnings.push(
            "Every account on this machine loses it in Claude Code. Accounts that have it as a connector keep that one."
                .to_string(),
        );
    }
    Ok(Plan {
        title: "Remove local connector",
        local_name: server.name.clone(),
        command: ClaudeCli::line(&args),
        args,
        typed: false,
        report,
        affected: affected(&overview.people),
        nothing: false,
        next_step: None,
        expect: None,
        expect_present: false,
    })
}

/// Run `plan` through Claude Code, then read the settings again: the plan is done only when
/// the server is really there with the address it was to get, or really gone. A dry run
/// does nothing.
pub fn apply(rt: &Runtime, cli: Option<&ClaudeCli>, plan: &Plan) -> Result<Report> {
    if rt.dry_run || plan.nothing {
        return Ok(plan.report.clone());
    }
    let cli = cli.context("the claude command was not found")?;
    cli.run(&plan.args, plan.typed)?;
    let now = local_servers(&rt.layout)?;
    let server = now
        .iter()
        .find(|server| server.source == Source::ClaudeCode && server.name == plan.local_name);
    if server.is_some() != plan.expect_present {
        bail!(
            "claude said it was done, but {} is {} in {}",
            plan.local_name,
            if server.is_some() { "still" } else { "not" },
            rt.layout.config_file.display()
        );
    }
    if let (Some(server), Some(expect)) = (server, &plan.expect) {
        let same = server
            .address
            .as_ref()
            .is_some_and(|address| address.same_as(expect));
        if !same {
            bail!(
                "claude added {}, but with another address than it was given",
                plan.local_name
            );
        }
    }
    // The name only: an address may hold a secret.
    sync::log_local(
        &rt.layout.chatkeep_home,
        if plan.expect_present {
            LocalChange::MadeLocal
        } else {
            LocalChange::RemovedLocal
        },
        "connector",
        &plan.local_name,
    );
    Ok(plan.report.clone())
}
