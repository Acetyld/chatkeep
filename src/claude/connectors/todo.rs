//! What the user has to do in Claude itself. Connectors and account plugins live on
//! Anthropic's side, per account; chatkeep cannot change them, so it lists what to add or
//! remove where, with the page that does it.

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

use super::plugins;
use super::servers;
use super::{Member, People};

/// The pages of claude.ai these lists point at. The desktop app opens the same paths behind
/// `claude://claude.ai`.
const WEB: &str = "https://claude.ai";
const APP: &str = "claude://claude.ai";
const CONNECTORS: &str = "/customize/connectors";
const PLUGINS: &str = "/customize/plugins";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Add,
    Remove,
}

impl Action {
    pub fn word(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Remove => "remove",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Connector,
    Plugin,
}

impl Kind {
    pub fn word(self) -> &'static str {
        match self {
            Self::Connector => "connector",
            Self::Plugin => "plugin",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Item {
    pub action: Action,
    pub kind: Kind,
    pub name: String,
    /// The address to copy: of the connector, or of the plugin's marketplace.
    pub url: Option<String>,
    /// Whether `url` leaves out a part that may be a secret, so it cannot be pasted as is.
    pub url_masked: bool,
    pub reason: String,
    /// Where to click once the page is open.
    pub steps: String,
    /// The page in a browser.
    pub web_url: String,
    /// The same section in the desktop app.
    pub app_url: String,
}

#[derive(Debug, Clone)]
pub struct AccountTodo {
    pub member: Member,
    pub label: String,
    /// Whether the desktop app is signed in with this account now. The pages open for the
    /// account that is signed in, so for another one the user signs in first.
    pub signed_in: bool,
    pub items: Vec<Item>,
}

/// Everything a query value has to escape: all but letters, digits and `-._~`.
const QUERY_VALUE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

fn encoded(text: &str) -> String {
    utf8_percent_encode(text, QUERY_VALUE).to_string()
}

fn others(people: &People, members: &[String]) -> String {
    people.labels(members).join(", ")
}

fn connector_items(people: &People, member: &str, rows: &[servers::Row]) -> Vec<Item> {
    let mut items = Vec::new();
    for row in rows.iter().filter(|row| !row.built_in) {
        let shown = row.address.as_ref().map(|address| address.shown.clone());
        let masked = row.address.as_ref().is_some_and(|address| address.masked);
        let have: Vec<String> = row
            .accounts
            .iter()
            .map(|seen| seen.member.clone())
            .collect();
        if row.missing_in.iter().any(|id| id == member) {
            // The app's own link fills in the dialog; an address with a hidden part cannot
            // go in a link, so the user types that one.
            let web_url = match row.url() {
                Some(url) => format!(
                    "{WEB}{CONNECTORS}?modal=add-custom-connector&connectorName={}&connectorUrl={}",
                    encoded(&row.name),
                    encoded(url)
                ),
                None => format!("{WEB}{CONNECTORS}"),
            };
            let reason = match row.in_claude_code() {
                Some(server) => format!(
                    "Local on this machine as {}, so Claude Code has it already. Add it here only to use it in Chat and Cowork too.",
                    server.name
                ),
                None => format!("These accounts have it: {}.", others(people, &have)),
            };
            items.push(Item {
                action: Action::Add,
                kind: Kind::Connector,
                name: row.name.clone(),
                url: shown.clone(),
                url_masked: masked,
                reason,
                steps: "Customize, Connectors, Add connector, Add custom connector. Fill in the name and the address, then connect."
                    .to_string(),
                web_url,
                app_url: format!("{APP}{CONNECTORS}"),
            });
        }
        let own = row.accounts.iter().find(|seen| seen.member == member);
        if let (Some(seen), Some(server)) = (own, row.in_claude_code()) {
            let web_url = if seen.uuid.is_empty() {
                format!("{WEB}{CONNECTORS}")
            } else {
                format!("{WEB}{CONNECTORS}?connector={}", encoded(&seen.uuid))
            };
            items.push(Item {
                action: Action::Remove,
                kind: Kind::Connector,
                name: seen.name.clone(),
                url: shown,
                url_masked: masked,
                reason: format!(
                    "Also local on this machine as {}, so the Code tab may list its tools twice. Chat and Cowork lose it when it is removed here.",
                    server.name
                ),
                steps: format!(
                    "Customize, Connectors, open {}, then remove it from its menu.",
                    seen.name
                ),
                web_url,
                app_url: format!("{APP}{CONNECTORS}"),
            });
        }
    }
    items
}

fn plugin_items(people: &People, member: &str, rows: &[plugins::Row]) -> Vec<Item> {
    let mut items = Vec::new();
    for row in rows {
        let have: Vec<String> = row
            .accounts
            .iter()
            .map(|seen| seen.member.clone())
            .collect();
        let uploaded = row.kind.as_deref() == Some("account_uploads");
        if !row.accounts.is_empty() && row.missing_in.iter().any(|id| id == member) {
            let reason = match &row.local {
                Some(local) => format!(
                    "Local on this machine as {}, so Claude Code has it already. Add it here only to use it in Chat and Cowork too.",
                    local.id
                ),
                None => format!("These accounts have it: {}.", others(people, &have)),
            };
            let steps = if uploaded {
                format!(
                    "Customize, Plugins, Add plugin, Upload plugin. Upload the same file of {} the other account got.",
                    row.title()
                )
            } else {
                format!(
                    "Customize, Plugins, Browse plugins. Look for {} and install it.",
                    row.title()
                )
            };
            items.push(Item {
                action: Action::Add,
                kind: Kind::Plugin,
                name: row.title().to_string(),
                url: row.upstream.clone(),
                url_masked: false,
                reason,
                steps,
                web_url: format!("{WEB}{PLUGINS}"),
                app_url: format!("{APP}{PLUGINS}"),
            });
        }
        if let (true, Some(local)) = (have.iter().any(|id| id == member), &row.local) {
            items.push(Item {
                action: Action::Remove,
                kind: Kind::Plugin,
                name: row.title().to_string(),
                url: row.upstream.clone(),
                url_masked: false,
                reason: format!(
                    "Also local on this machine as {}, so its skills and tools may show twice. Chat and Cowork lose it when it is removed here.",
                    local.id
                ),
                steps: format!("Customize, Plugins, open {}, then uninstall it.", row.title()),
                web_url: format!("{WEB}{PLUGINS}"),
                app_url: format!("{APP}{PLUGINS}"),
            });
        }
    }
    items
}

/// The list per account. An account whose connectors or plugins are not known gets no "add"
/// for them: chatkeep cannot tell what it lacks.
pub fn build(
    people: &People,
    connectors: Option<&servers::Overview>,
    plugins: Option<&plugins::Overview>,
) -> Vec<AccountTodo> {
    people
        .members
        .iter()
        .map(|member| {
            let id = member.id();
            let mut items = Vec::new();
            if let Some(overview) = connectors {
                items.extend(connector_items(people, &id, &overview.rows));
            }
            if let Some(overview) = plugins {
                items.extend(plugin_items(people, &id, &overview.rows));
            }
            AccountTodo {
                label: people.label(member),
                signed_in: people.is_signed_in(member),
                member: member.clone(),
                items,
            }
        })
        .collect()
}
