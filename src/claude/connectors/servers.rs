//! Connectors: the ones each account has on Anthropic's side, as the app last wrote them down,
//! next to the servers that are local on this machine.

use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::address::{self, Address};
use super::args::{ConnectorLocalArgs, Transport};
use super::tool::ClaudeCli;
use super::{People, from_millis, reach_warning};
use crate::claude::{Layout, Runtime, config, desktop};
use crate::engine::Report;
use crate::ui;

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
    pub name: String,
    pub source: Source,
    /// `http`, `sse` or `stdio`.
    pub transport: String,
    pub address: Option<Address>,
}

/// A connector as one account has it.
#[derive(Debug, Clone)]
pub struct Seen {
    /// `ACCOUNT/ORGANIZATION`.
    pub member: String,
    pub uuid: String,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct Row {
    pub key: String,
    pub name: String,
    pub address: Option<Address>,
    /// The address as the app cached it. Never printed: `address` is what is shown.
    url: Option<String>,
    /// Anthropic runs it; it comes with the account.
    pub built_in: bool,
    pub accounts: Vec<Seen>,
    /// The accounts whose connectors are known and that do not have this one.
    pub missing_in: Vec<String>,
    pub local: Vec<LocalServer>,
}

impl Row {
    /// The Claude Code server with this address: the one that works under every account in
    /// the Code tab.
    pub fn in_claude_code(&self) -> Option<&LocalServer> {
        self.local
            .iter()
            .find(|server| server.source == Source::ClaudeCode)
    }

    /// The address to connect to, when it is known and holds nothing that looks like a secret.
    pub fn url(&self) -> Option<&str> {
        match &self.address {
            Some(address) if !address.masked => self.url.as_deref(),
            _ => None,
        }
    }

    /// Whether the user has to type the address: the cached one may hold a secret.
    pub fn needs_typed_url(&self) -> bool {
        self.address.as_ref().is_some_and(|address| address.masked)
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
            || self
                .address
                .as_ref()
                .is_some_and(|address| same(&address.shown))
            || self.accounts.iter().any(|seen| same(&seen.name))
            || self.local.iter().any(|server| same(&server.name))
    }
}

#[derive(Debug, Clone)]
pub struct Overview {
    pub people: People,
    /// Per account whose connectors are known: when the app wrote them down.
    pub seen_at: BTreeMap<String, Option<SystemTime>>,
    pub rows: Vec<Row>,
    /// The `claude` command the writes go through, when there is one.
    pub cli: Option<PathBuf>,
}

impl Overview {
    pub fn load(rt: &Runtime) -> Result<Self> {
        let people = People::load(rt)?;
        let snapshots = snapshots(&rt.layout)?;
        let local = local_servers(&rt.layout)?;
        let rows = rows(&people, &snapshots, local);
        Ok(Self {
            people,
            seen_at: snapshots
                .into_iter()
                .map(|(member, snapshot)| (member, snapshot.seen_at))
                .collect(),
            rows,
            cli: super::tool::find(&rt.layout),
        })
    }

    /// The accounts chatkeep found no connector list for.
    pub fn unknown(&self) -> Vec<String> {
        self.people
            .members
            .iter()
            .map(|member| member.id())
            .filter(|id| !self.seen_at.contains_key(id))
            .collect()
    }

    pub fn find(&self, spec: &str) -> Result<&Row> {
        let found: Vec<&Row> = self
            .rows
            .iter()
            .filter(|row| row.matches(spec.trim()))
            .collect();
        match found.as_slice() {
            [row] => Ok(row),
            [] => Err(ui::hinted(
                format!("no connector or local server is called {spec}"),
                "chatkeep claude connectors ls shows the names.",
            )),
            several => bail!(
                "{spec} matches several: {}. Pass the address instead.",
                several
                    .iter()
                    .map(|row| row.key.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

struct Snapshot {
    seen_at: Option<SystemTime>,
    connectors: Vec<(String, String, String)>,
}

/// Per account and organization, the connectors in the chat record the app wrote last. A
/// record keeps the connectors the account had when that chat last ran, so the newest one is
/// the best this machine knows, and it can be out of date.
fn snapshots(layout: &Layout) -> Result<BTreeMap<String, Snapshot>> {
    let mut found = BTreeMap::new();
    let Some(root) = layout.desktop_sessions_dir() else {
        return Ok(found);
    };
    for account in desktop::subdirs(&root)? {
        for organization in desktop::subdirs(&account)? {
            if let Some(snapshot) = newest_snapshot(&organization)? {
                found.insert(
                    format!(
                        "{}/{}",
                        desktop::name_of(&account),
                        desktop::name_of(&organization)
                    ),
                    snapshot,
                );
            }
        }
    }
    Ok(found)
}

fn newest_snapshot(dir: &Path) -> Result<Option<Snapshot>> {
    let mut records: Vec<(SystemTime, PathBuf)> = fs::read_dir(dir)
        .with_context(|| format!("failed to read {}", dir.display()))?
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("local_") && name.ends_with(".json")
        })
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    records.sort_by(|a, b| b.cmp(a));
    for (modified, file) in records {
        // A record the app is writing, or one chatkeep copied from another account (it has
        // no connectors of its own), says nothing: the next one may.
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
            entry
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let connectors = list
            .iter()
            .filter(|entry| entry.get("url").and_then(Value::as_str).is_some())
            .map(|entry| (text(entry, "uuid"), text(entry, "name"), text(entry, "url")))
            .collect();
        let seen_at = json
            .get("lastActivityAt")
            .and_then(Value::as_i64)
            .and_then(from_millis)
            .or(Some(modified));
        return Ok(Some(Snapshot {
            seen_at,
            connectors,
        }));
    }
    Ok(None)
}

/// Name, kind and address of every server in a `mcpServers` object. Commands, arguments,
/// headers and environment values are not read: they can hold secrets.
fn servers_of(json: &Value, source: Source) -> Vec<LocalServer> {
    let Some(servers) = json.get("mcpServers").and_then(Value::as_object) else {
        return Vec::new();
    };
    servers
        .iter()
        .map(|(name, server)| {
            let url = server.get("url").and_then(Value::as_str);
            let transport = server
                .get("type")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| if url.is_some() { "http" } else { "stdio" }.to_string());
            LocalServer {
                name: name.clone(),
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
                    name: name.to_string(),
                    source: Source::Extension,
                    transport: "stdio".to_string(),
                    address: None,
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
    snapshots: &BTreeMap<String, Snapshot>,
    local: Vec<LocalServer>,
) -> Vec<Row> {
    let mut rows: BTreeMap<String, Row> = BTreeMap::new();
    for (member, snapshot) in snapshots {
        for (uuid, name, url) in &snapshot.connectors {
            let found = address::address(url);
            let row = rows.entry(found.key.clone()).or_insert_with(|| Row {
                key: found.key.clone(),
                name: String::new(),
                built_in: address::built_in(&found.host),
                address: Some(found),
                url: Some(url.clone()),
                accounts: Vec::new(),
                missing_in: Vec::new(),
                local: Vec::new(),
            });
            row.accounts.push(Seen {
                member: member.clone(),
                uuid: uuid.clone(),
                name: name.clone(),
            });
        }
    }
    for row in rows.values_mut() {
        row.name = common_name(&row.accounts);
        if !row.built_in {
            row.missing_in = people
                .members
                .iter()
                .map(|member| member.id())
                .filter(|id| snapshots.contains_key(id))
                .filter(|id| !row.accounts.iter().any(|seen| &seen.member == id))
                .collect();
        }
    }
    for server in local {
        let key = match &server.address {
            Some(found) => found.key.clone(),
            None => format!("local:{}:{}", server.source.word(), server.name),
        };
        rows.entry(key.clone())
            .or_insert_with(|| Row {
                key,
                name: server.name.clone(),
                address: server.address.clone(),
                url: None,
                built_in: false,
                accounts: Vec::new(),
                missing_in: Vec::new(),
                local: Vec::new(),
            })
            .local
            .push(server);
    }
    let mut rows: Vec<Row> = rows.into_values().collect();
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
    /// What Claude Code is asked to do, with a typed address hidden.
    pub command: String,
    args: Vec<String>,
    hide: Vec<String>,
    pub report: Report,
    /// The accounts the change reaches, by label.
    pub affected: Vec<String>,
    /// Why nothing has to be done, when that is so.
    pub nothing: bool,
    /// What the user does next, after a run that changed something.
    pub next_step: Option<String>,
    expect_present: bool,
}

fn typed_url(raw: &str) -> Result<String> {
    let raw = raw.trim();
    let parsed = url::Url::parse(raw).map_err(|_| {
        ui::hinted(
            "the address is not a full web address",
            "Type it with https:// in front.",
        )
    })?;
    if !matches!(parsed.scheme(), "https" | "http") || parsed.host_str().is_none() {
        return Err(ui::hinted(
            "the address has to start with https:// or http://",
            "Type the address the connector uses in Claude.",
        ));
    }
    Ok(raw.to_string())
}

pub fn plan_make_local(overview: &Overview, args: &ConnectorLocalArgs) -> Result<Plan> {
    let spec = args
        .connector
        .as_deref()
        .context("make-local needs the connector")?;
    let row = overview.find(spec)?;
    let mut report = Report::default();
    let affected: Vec<String> = overview
        .people
        .members
        .iter()
        .map(|member| overview.people.label(member))
        .collect();
    if let Some(server) = row.in_claude_code() {
        report
            .skipped
            .push(format!("{} is local already, as {}", row.name, server.name));
        return Ok(Plan {
            title: "Make connector local",
            local_name: server.name.clone(),
            command: String::new(),
            args: Vec::new(),
            hide: Vec::new(),
            report,
            affected,
            nothing: true,
            next_step: None,
            expect_present: true,
        });
    }
    if let Some(reason) = row.blocked() {
        bail!("{} cannot be made local. {reason}", row.name);
    }
    let (url, typed) = match (&args.url, row.url()) {
        (Some(typed), _) => (typed_url(typed)?, true),
        (None, Some(url)) => (url.to_string(), false),
        (None, None) => {
            return Err(ui::lacking(
                ui::Lacking::Argument,
                format!(
                    "the address of {} is partly hidden because it may hold a secret",
                    row.name
                ),
                "Type the address yourself with --url URL.",
            ));
        }
    };
    let local_name = match &args.name {
        Some(name) if address::valid_local_name(name) => name.clone(),
        Some(name) => {
            return Err(ui::hinted(
                format!("{name} cannot be the name of a local server"),
                "Use letters, digits, - and _ only.",
            ));
        }
        None => row.suggested_name(),
    };
    let taken = overview
        .rows
        .iter()
        .flat_map(|row| &row.local)
        .any(|server| {
            server.source == Source::ClaudeCode && server.name.eq_ignore_ascii_case(&local_name)
        });
    if taken {
        return Err(ui::hinted(
            format!("a local server named {local_name} exists already, with another address"),
            "Pass another name with --name NAME.",
        ));
    }
    let transport = args.transport.unwrap_or_else(|| {
        let path = url.split(['?', '#']).next().unwrap_or_default();
        if path.trim_end_matches('/').ends_with("/sse") {
            Transport::Sse
        } else {
            Transport::Http
        }
    });
    let shown = address::address(&url).shown;
    let run: Vec<String> = [
        "mcp",
        "add",
        "--transport",
        transport.word(),
        "--scope",
        "user",
        &local_name,
        &url,
    ]
    .iter()
    .map(|word| word.to_string())
    .collect();
    let mut display = run.clone();
    if let Some(last) = display.last_mut() {
        *last = shown.clone();
    }
    report.applied.push(format!(
        "add {} as local server {local_name} ({}, {shown})",
        row.name,
        transport.word()
    ));
    report.warnings.extend(reach_warning(&overview.people));
    if !row.accounts.is_empty() {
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
        hide: if typed || shown != url {
            vec![url]
        } else {
            Vec::new()
        },
        report,
        affected,
        nothing: false,
        expect_present: true,
    })
}

pub fn plan_remove_local(overview: &Overview, spec: &str) -> Result<Plan> {
    let row = overview.find(spec)?;
    let Some(server) = row.in_claude_code() else {
        if let Some(server) = row.local.first() {
            return Err(ui::hinted(
                format!(
                    "{} is set up in the {}, not in Claude Code",
                    server.name,
                    server.source.label()
                ),
                match server.source {
                    Source::Extension => "Remove it in the Claude app: Settings, Extensions.",
                    _ => "Remove it in the Claude app: Settings, Developer.",
                },
            ));
        }
        return Err(ui::hinted(
            format!("{} is not local on this machine", row.name),
            "It lives in the accounts that have it: chatkeep claude connectors todo shows where to remove it.",
        ));
    };
    let args: Vec<String> = ["mcp", "remove", "--scope", "user", &server.name]
        .iter()
        .map(|word| word.to_string())
        .collect();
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
        hide: Vec::new(),
        report,
        affected: overview
            .people
            .members
            .iter()
            .map(|member| overview.people.label(member))
            .collect(),
        nothing: false,
        next_step: None,
        expect_present: false,
    })
}

/// Run `plan` through Claude Code, then read the settings again: the plan is done only when
/// the server is really there, or really gone. A dry run does nothing.
pub fn apply(rt: &Runtime, cli: Option<&ClaudeCli>, plan: &Plan) -> Result<Report> {
    if rt.dry_run || plan.nothing {
        return Ok(plan.report.clone());
    }
    let cli = cli.context("the claude command was not found")?;
    let hide: Vec<&str> = plan.hide.iter().map(String::as_str).collect();
    cli.run(&plan.args, &hide)?;
    let present = local_servers(&rt.layout)?
        .iter()
        .any(|server| server.source == Source::ClaudeCode && server.name == plan.local_name);
    if present != plan.expect_present {
        bail!(
            "claude said it was done, but {} is {} in {}",
            plan.local_name,
            if present { "still" } else { "not" },
            rt.layout.config_file.display()
        );
    }
    Ok(plan.report.clone())
}
