//! The command line of `chatkeep claude connectors` and `chatkeep claude plugins`.

use clap::{Args, Subcommand, ValueEnum, ValueHint};

use crate::cli::WriteFlags;

#[derive(Args, Debug, Clone)]
pub struct ConnectorsArgs {
    #[command(subcommand)]
    pub action: Option<ConnectorsAction>,
}

#[derive(Subcommand, Debug, Clone)]
pub enum ConnectorsAction {
    /// Show every connector: which accounts have it, and whether it is local on this machine.
    /// Alias: list.
    #[command(alias = "list")]
    Ls,
    /// Add a connector of an account as a Claude Code server for every account on this machine.
    MakeLocal(ConnectorLocalArgs),
    /// Remove a Claude Code server that works for every account on this machine.
    RemoveLocal(LocalNameArgs),
    /// Show what to add or remove in Claude itself, per account, with the page to do it on.
    Todo(TodoArgs),
}

#[derive(Args, Debug, Clone)]
pub struct PluginsArgs {
    #[command(subcommand)]
    pub action: Option<PluginsAction>,
}

#[derive(Subcommand, Debug, Clone)]
pub enum PluginsAction {
    /// Show every plugin: which accounts have it, and whether it is installed on this machine.
    /// Alias: list.
    #[command(alias = "list")]
    Ls,
    /// Install a plugin of an account in Claude Code for every account on this machine.
    MakeLocal(PluginLocalArgs),
    /// Uninstall a plugin that Claude Code has for every account on this machine.
    RemoveLocal(LocalNameArgs),
    /// Show what to add or remove in Claude itself, per account, with the page to do it on.
    Todo(TodoArgs),
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Http,
    Sse,
}

impl Transport {
    pub fn word(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Sse => "sse",
        }
    }
}

#[derive(Args, Debug, Clone)]
pub struct ConnectorLocalArgs {
    #[command(flatten)]
    pub flags: WriteFlags,
    /// The connector: its name or its address. Without it, a terminal shows a list to pick from.
    #[arg(value_hint = ValueHint::Other)]
    pub connector: Option<String>,
    /// The name Claude Code gets for it: letters, digits, - and _. Default: made from the
    /// connector's name.
    #[arg(long, value_name = "NAME", value_hint = ValueHint::Other)]
    pub name: Option<String>,
    /// The address to use. Needed when the address chatkeep found is partly hidden because it
    /// may hold a secret: type it yourself.
    #[arg(long, value_name = "URL", value_hint = ValueHint::Url)]
    pub url: Option<String>,
    /// How Claude Code talks to it. Default: sse for an address that ends in /sse, else http.
    #[arg(long, value_enum, value_hint = ValueHint::Other)]
    pub transport: Option<Transport>,
}

#[derive(Args, Debug, Clone)]
pub struct LocalNameArgs {
    #[command(flatten)]
    pub flags: WriteFlags,
    /// Its name. Without it, a terminal shows a list to pick from.
    #[arg(value_hint = ValueHint::Other)]
    pub name: Option<String>,
}

/// Where a plugin is installed from.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginFrom {
    /// The marketplace it comes from: it can be updated later.
    Upstream,
    /// The copy the desktop app keeps on this machine: the version the account has now.
    Cached,
}

#[derive(Args, Debug, Clone)]
pub struct PluginLocalArgs {
    #[command(flatten)]
    pub flags: WriteFlags,
    /// The plugin. Without it, a terminal shows a list to pick from.
    #[arg(value_hint = ValueHint::Other)]
    pub name: Option<String>,
    /// Where to install it from. Default: its marketplace when chatkeep knows it, else the
    /// copy the app keeps.
    #[arg(long, value_enum, value_hint = ValueHint::Other)]
    pub from: Option<PluginFrom>,
}

#[derive(Args, Debug, Clone)]
pub struct TodoArgs {
    /// Only this account: its id or the start of it, its e-mail address, or its name.
    #[arg(long, value_name = "ACCOUNT", value_hint = ValueHint::Other)]
    pub account: Option<String>,
}

impl ConnectorsAction {
    pub fn word(&self) -> &'static str {
        match self {
            Self::Ls => "ls",
            Self::MakeLocal(_) => "make-local",
            Self::RemoveLocal(_) => "remove-local",
            Self::Todo(_) => "todo",
        }
    }

    /// Dry run and yes, as the write actions take them.
    pub fn flags(&self) -> (bool, bool) {
        match self {
            Self::MakeLocal(args) => (args.flags.dry_run, args.flags.yes),
            Self::RemoveLocal(args) => (args.flags.dry_run, args.flags.yes),
            Self::Ls | Self::Todo(_) => (false, false),
        }
    }

    pub fn is_write(&self) -> bool {
        matches!(self, Self::MakeLocal(_) | Self::RemoveLocal(_))
    }

    /// What the action needs that a terminal would have asked for.
    pub fn missing(&self) -> Option<&'static str> {
        match self {
            Self::MakeLocal(args) if args.connector.is_none() => Some("the connector"),
            Self::RemoveLocal(args) if args.name.is_none() => Some("the name of the local server"),
            _ => None,
        }
    }

    /// The action as history keeps it. An address the user typed is left out: it may hold a
    /// secret.
    pub fn history(&self) -> Vec<String> {
        let mut words = vec![self.word().to_string()];
        match self {
            Self::MakeLocal(args) => {
                words.extend(args.connector.as_deref().map(kept));
                words.extend(
                    args.name
                        .iter()
                        .flat_map(|name| ["--name".to_string(), name.clone()]),
                );
            }
            Self::RemoveLocal(args) => words.extend(args.name.as_deref().map(kept)),
            Self::Todo(args) => words.extend(args.account.clone()),
            Self::Ls => {}
        }
        words
    }
}

/// What the history keeps of the connector the user named. An address is kept without the
/// parts that could be a secret.
fn kept(spec: &str) -> String {
    if super::address::like_an_address(spec) {
        super::address::address(spec).shown
    } else {
        super::address::clean(spec)
    }
}

impl PluginsAction {
    pub fn word(&self) -> &'static str {
        match self {
            Self::Ls => "ls",
            Self::MakeLocal(_) => "make-local",
            Self::RemoveLocal(_) => "remove-local",
            Self::Todo(_) => "todo",
        }
    }

    pub fn flags(&self) -> (bool, bool) {
        match self {
            Self::MakeLocal(args) => (args.flags.dry_run, args.flags.yes),
            Self::RemoveLocal(args) => (args.flags.dry_run, args.flags.yes),
            Self::Ls | Self::Todo(_) => (false, false),
        }
    }

    pub fn is_write(&self) -> bool {
        matches!(self, Self::MakeLocal(_) | Self::RemoveLocal(_))
    }

    pub fn missing(&self) -> Option<&'static str> {
        match self {
            Self::MakeLocal(args) if args.name.is_none() => Some("the plugin"),
            Self::RemoveLocal(args) if args.name.is_none() => Some("the plugin"),
            _ => None,
        }
    }

    pub fn history(&self) -> Vec<String> {
        let mut words = vec![self.word().to_string()];
        match self {
            Self::MakeLocal(args) => words.extend(args.name.clone()),
            Self::RemoveLocal(args) => words.extend(args.name.clone()),
            Self::Todo(args) => words.extend(args.account.clone()),
            Self::Ls => {}
        }
        words
    }
}

impl ConnectorsArgs {
    pub fn action(&self) -> ConnectorsAction {
        self.action.clone().unwrap_or(ConnectorsAction::Ls)
    }
}

impl PluginsArgs {
    pub fn action(&self) -> PluginsAction {
        self.action.clone().unwrap_or(PluginsAction::Ls)
    }
}
