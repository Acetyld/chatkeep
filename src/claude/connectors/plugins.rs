//! Plugins: the ones each account has on Anthropic's side, as the app cached them, next to
//! the plugins Claude Code installed on this machine for every account.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::args::PluginFrom;
use super::tool::ClaudeCli;
use super::{People, from_millis, reach_warning};
use crate::claude::{Layout, Runtime, config, desktop};
use crate::engine::Report;
use crate::engine::fsops::{copy_tree, remove_path, write_atomic};
use crate::ui;

/// The folder in `local-agent-mode-sessions` that holds account skills instead of an account.
pub const SKILLS_DIR: &str = "skills-plugin";
/// The marketplace chatkeep keeps for plugins it copied from the app's cache.
pub const STORE_NAME: &str = "chatkeep-local";

/// A plugin as one account has it.
#[derive(Debug, Clone)]
pub struct Seen {
    /// `ACCOUNT/ORGANIZATION`.
    pub member: String,
    pub enabled: Option<bool>,
    /// The copy of the plugin the app keeps on this machine, when it has one.
    pub cached: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct LocalPlugin {
    /// `NAME@MARKETPLACE`, as Claude Code names an installed plugin.
    pub id: String,
    pub name: String,
    pub marketplace: String,
    pub version: Option<String>,
    pub enabled: bool,
}

/// Where a plugin can be installed from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// The repository of the marketplace it comes from.
    Upstream(String),
    /// The copy the app cached: an uploaded plugin has nothing else.
    Cached(PathBuf),
}

impl Origin {
    pub fn word(&self) -> &'static str {
        match self {
            Self::Upstream(_) => "upstream",
            Self::Cached(_) => "cached",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Row {
    /// `NAME@MARKETPLACE`.
    pub key: String,
    /// The name the account's list gives it. For a plugin from a catalog that is an id.
    pub name: String,
    /// The name the plugin has in its marketplace and gets in Claude Code, when chatkeep can
    /// tell: the one its own manifest declares, else `name` when that is no id.
    pub install_name: Option<String>,
    pub display_name: Option<String>,
    pub marketplace: Option<String>,
    /// How the account got it, in the app's own word: `anthropic_catalog`, `account_uploads`.
    pub kind: Option<String>,
    pub upstream: Option<String>,
    pub accounts: Vec<Seen>,
    /// The accounts whose plugins are known and that do not have this one.
    pub missing_in: Vec<String>,
    pub local: Option<LocalPlugin>,
}

impl Row {
    pub fn title(&self) -> &str {
        self.display_name.as_deref().unwrap_or(&self.name)
    }

    fn cached(&self) -> Option<Origin> {
        self.accounts
            .iter()
            .find_map(|seen| seen.cached.clone())
            .map(Origin::Cached)
    }

    fn upstream(&self) -> Option<Origin> {
        self.upstream.clone().map(Origin::Upstream)
    }

    /// Where it is installed from when the user does not choose: its marketplace, so it can
    /// be updated, else the copy the app keeps.
    pub fn origin(&self) -> Option<Origin> {
        self.upstream().or_else(|| self.cached())
    }

    /// Every place it can be installed from.
    pub fn origins(&self) -> Vec<Origin> {
        self.upstream().into_iter().chain(self.cached()).collect()
    }

    /// Why this row cannot be made local, in a sentence for a tooltip.
    pub fn blocked(&self) -> Option<String> {
        if let Some(local) = &self.local {
            return Some(format!("Already local as {}.", local.id));
        }
        if self.accounts.is_empty() {
            return Some("No account has this plugin.".to_string());
        }
        if self.install_name.is_none() {
            return Some(
                "chatkeep cannot tell what this plugin is called in its marketplace.".to_string(),
            );
        }
        if self.origin().is_none() {
            return Some(
                "chatkeep found no address to install it from and no copy on this machine."
                    .to_string(),
            );
        }
        None
    }

    fn matches(&self, spec: &str) -> bool {
        let same = |text: &str| text.eq_ignore_ascii_case(spec);
        same(&self.key)
            || same(&self.name)
            || self.install_name.as_deref().is_some_and(same)
            || self.display_name.as_deref().is_some_and(same)
            || self.local.as_ref().is_some_and(|local| same(&local.id))
    }
}

/// The account skills the app cached for one account.
#[derive(Debug, Clone)]
pub struct Skills {
    pub member: String,
    pub total: usize,
    /// The ones the user or the organization made; the rest come from Anthropic.
    pub own: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Overview {
    pub people: People,
    /// Per account whose plugins are known: when the app last refreshed them.
    pub seen_at: BTreeMap<String, Option<SystemTime>>,
    pub rows: Vec<Row>,
    pub skills: Vec<Skills>,
    /// How many skills `~/.claude/skills` holds: local, for every account.
    pub local_skills: usize,
    pub cli: Option<PathBuf>,
}

impl Overview {
    pub fn load(rt: &Runtime) -> Result<Self> {
        let people = People::load(rt)?;
        let (seen_at, mut rows) = account_plugins(&rt.layout, &people)?;
        attach_local(&mut rows, local_plugins(&rt.layout)?);
        rows.sort_by(|a, b| {
            a.title()
                .to_lowercase()
                .cmp(&b.title().to_lowercase())
                .then_with(|| a.key.cmp(&b.key))
        });
        Ok(Self {
            skills: account_skills(&rt.layout),
            // A skill may be a link to a folder elsewhere, so every entry counts that leads to
            // a skill file.
            local_skills: fs::read_dir(rt.layout.config_dir.join("skills"))
                .map(|entries| {
                    entries
                        .flatten()
                        .filter(|entry| entry.path().join("SKILL.md").is_file())
                        .count()
                })
                .unwrap_or(0),
            people,
            seen_at,
            rows,
            cli: super::tool::find(&rt.layout),
        })
    }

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
                format!("no plugin is called {spec}"),
                "chatkeep claude plugins ls shows the names.",
            )),
            several => bail!(
                "{spec} matches several: {}. Pass one of those.",
                several
                    .iter()
                    .map(|row| row.key.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

/// A plugin name that is safe as a folder name in chatkeep's own marketplace.
fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
}

/// An upstream address chatkeep hands to Claude Code: https, and nothing in it that could be
/// a secret.
fn clean_upstream(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw.trim()).ok()?;
    let plain = url.scheme() == "https"
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();
    plain.then(|| raw.trim().to_string())
}

/// The name a cached plugin gives itself in its manifest.
fn declared_name(dir: &Path) -> Option<String> {
    read_json(&dir.join(".claude-plugin").join("plugin.json"))?
        .get("name")?
        .as_str()
        .filter(|name| safe_name(name))
        .map(str::to_string)
}

/// The listed name, when it is a name and not the id a catalog lists a plugin under.
fn plain_name(name: &str) -> Option<String> {
    (safe_name(name) && uuid::Uuid::parse_str(name).is_err()).then(|| name.to_string())
}

fn is_plugin_dir(dir: &Path) -> bool {
    dir.join(".claude-plugin").join("plugin.json").is_file()
}

fn read_json(file: &Path) -> Option<Value> {
    serde_json::from_str(&fs::read_to_string(file).ok()?).ok()
}

type SeenAt = BTreeMap<String, Option<SystemTime>>;

/// What the app cached about the plugins of each account: the manifest of its plugin sync
/// (`rpm/manifest.json`) and the list its Code tab shows (`plugin-list`).
fn account_plugins(layout: &Layout, people: &People) -> Result<(SeenAt, Vec<Row>)> {
    let mut seen_at = SeenAt::new();
    let mut rows: BTreeMap<String, Row> = BTreeMap::new();
    let Some(root) = layout.desktop_dir.as_ref() else {
        return Ok((seen_at, Vec::new()));
    };
    for member in &people.members {
        let id = member.id();
        let rpm = root
            .join("local-agent-mode-sessions")
            .join(&member.account)
            .join(&member.organization)
            .join("rpm");
        let text = |entry: &Value, key: &str| {
            entry
                .get(key)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        if let Some(manifest) = read_json(&rpm.join("manifest.json")) {
            seen_at.insert(
                id.clone(),
                manifest
                    .get("lastUpdated")
                    .and_then(Value::as_i64)
                    .and_then(from_millis),
            );
            let plugins = manifest.get("plugins").and_then(Value::as_array);
            for plugin in plugins.into_iter().flatten() {
                let Some(name) = text(plugin, "name") else {
                    continue;
                };
                let marketplace = text(plugin, "marketplaceName");
                let key = format!("{name}@{}", marketplace.as_deref().unwrap_or("unknown"));
                let cached = text(plugin, "id")
                    .filter(|folder| safe_name(folder))
                    .map(|folder| rpm.join(folder))
                    .filter(|dir| is_plugin_dir(dir));
                let install_name = cached
                    .as_deref()
                    .and_then(declared_name)
                    .or_else(|| plain_name(&name));
                let row = rows.entry(key.clone()).or_insert_with(|| Row {
                    key,
                    name,
                    install_name: None,
                    display_name: text(plugin, "displayName"),
                    marketplace,
                    kind: text(plugin, "marketplaceKind"),
                    upstream: None,
                    accounts: Vec::new(),
                    missing_in: Vec::new(),
                    local: None,
                });
                if row.upstream.is_none() {
                    row.upstream = text(plugin, "upstreamRepoUrl")
                        .as_deref()
                        .and_then(clean_upstream);
                }
                if row.install_name.is_none() {
                    row.install_name = install_name;
                }
                row.accounts.push(Seen {
                    member: id.clone(),
                    enabled: None,
                    cached,
                });
            }
        }
        let list = root
            .join("plugin-list")
            .join(&member.account)
            .join(&member.organization)
            .join("plugins.json");
        if let Some(listed) = read_json(&list) {
            seen_at
                .entry(id.clone())
                .or_insert_with(|| fs::metadata(&list).and_then(|meta| meta.modified()).ok());
            let plugins = listed.get("plugins").and_then(Value::as_array);
            for plugin in plugins.into_iter().flatten() {
                let Some(key) = text(plugin, "id") else {
                    continue;
                };
                let (name, marketplace) = match key.split_once('@') {
                    Some((name, marketplace)) => (name.to_string(), Some(marketplace.to_string())),
                    None => (key.clone(), None),
                };
                let enabled = plugin.get("enabled").and_then(Value::as_bool);
                // The list names a folder; only one inside the app's own data counts.
                let cached = text(plugin, "installPath")
                    .map(PathBuf::from)
                    .filter(|dir| dir.starts_with(root) && is_plugin_dir(dir));
                let install_name = cached
                    .as_deref()
                    .and_then(declared_name)
                    .or_else(|| plain_name(&name));
                let row = rows.entry(key.clone()).or_insert_with(|| Row {
                    key,
                    name,
                    install_name: None,
                    display_name: None,
                    marketplace,
                    kind: None,
                    upstream: None,
                    accounts: Vec::new(),
                    missing_in: Vec::new(),
                    local: None,
                });
                if row.install_name.is_none() {
                    row.install_name = install_name;
                }
                match row.accounts.iter_mut().find(|seen| seen.member == id) {
                    Some(seen) => {
                        seen.enabled = enabled;
                        if seen.cached.is_none() {
                            seen.cached = cached;
                        }
                    }
                    None => row.accounts.push(Seen {
                        member: id.clone(),
                        enabled,
                        cached,
                    }),
                }
            }
        }
    }
    for row in rows.values_mut() {
        row.missing_in = seen_at
            .keys()
            .filter(|id| !row.accounts.iter().any(|seen| &seen.member == *id))
            .cloned()
            .collect();
    }
    Ok((seen_at, rows.into_values().collect()))
}

/// The plugins Claude Code installed for the user, so for every account on this machine.
pub fn local_plugins(layout: &Layout) -> Result<Vec<LocalPlugin>> {
    let installed = layout
        .config_dir
        .join("plugins")
        .join("installed_plugins.json");
    let Some(json) = config::read(&installed)? else {
        return Ok(Vec::new());
    };
    let switched_off = |id: &str| {
        read_json(&layout.config_dir.join("settings.json"))
            .and_then(|settings| settings.get("enabledPlugins")?.get(id)?.as_bool())
            == Some(false)
    };
    let mut found = Vec::new();
    let plugins = json.get("plugins").and_then(Value::as_object);
    for (id, installs) in plugins.into_iter().flatten() {
        let user = installs
            .as_array()
            .into_iter()
            .flatten()
            .find(|install| install.get("scope").and_then(Value::as_str) == Some("user"));
        let Some(install) = user else {
            continue;
        };
        let (name, marketplace) = id.split_once('@').unwrap_or((id.as_str(), ""));
        found.push(LocalPlugin {
            id: id.clone(),
            name: name.to_string(),
            marketplace: marketplace.to_string(),
            version: install
                .get("version")
                .and_then(Value::as_str)
                .map(str::to_string),
            enabled: !switched_off(id),
        });
    }
    Ok(found)
}

/// A local plugin belongs to the account plugin of the same name: installed from the cached
/// copy it sits in chatkeep's own marketplace, so the marketplace differs.
fn attach_local(rows: &mut Vec<Row>, local: Vec<LocalPlugin>) {
    for plugin in local {
        let exact = rows.iter().position(|row| row.key == plugin.id);
        let by_name = || {
            rows.iter().position(|row| {
                row.local.is_none()
                    && (row.install_name.as_deref() == Some(plugin.name.as_str())
                        || row.name == plugin.name)
            })
        };
        match exact.or_else(by_name) {
            Some(index) => rows[index].local = Some(plugin),
            None => rows.push(Row {
                key: plugin.id.clone(),
                name: plugin.name.clone(),
                install_name: Some(plugin.name.clone()),
                display_name: None,
                marketplace: Some(plugin.marketplace.clone()).filter(|name| !name.is_empty()),
                kind: None,
                upstream: None,
                accounts: Vec::new(),
                missing_in: Vec::new(),
                local: Some(plugin),
            }),
        }
    }
}

/// The skills cache: `skills-plugin/<organization>/<account>/manifest.json`.
fn account_skills(layout: &Layout) -> Vec<Skills> {
    let Some(root) = layout.desktop_dir.as_ref() else {
        return Vec::new();
    };
    let root = root.join("local-agent-mode-sessions").join(SKILLS_DIR);
    let mut found = Vec::new();
    for organization in desktop::subdirs(&root).unwrap_or_default() {
        for account in desktop::subdirs(&organization).unwrap_or_default() {
            let Some(manifest) = read_json(&account.join("manifest.json")) else {
                continue;
            };
            let skills: Vec<&Value> = manifest
                .get("skills")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .collect();
            let mut own: Vec<String> = skills
                .iter()
                .filter(|skill| {
                    skill.get("creatorType").and_then(Value::as_str) != Some("anthropic")
                })
                .filter_map(|skill| skill.get("name")?.as_str())
                .map(str::to_string)
                .collect();
            own.sort();
            found.push(Skills {
                member: format!(
                    "{}/{}",
                    desktop::name_of(&account),
                    desktop::name_of(&organization)
                ),
                total: skills.len(),
                own,
            });
        }
    }
    found.sort_by(|a, b| a.member.cmp(&b.member));
    found
}

/// chatkeep's own marketplace: the plugins it copied from the app's cache. Claude Code reads
/// a folder marketplace in place, so the copies have to stay where they are.
pub fn store_dir(layout: &Layout) -> PathBuf {
    layout.chatkeep_home.join("claude-plugins")
}

fn store_plugins(store: &Path) -> Vec<String> {
    let mut names: Vec<String> = desktop::subdirs(&store.join("plugins"))
        .unwrap_or_default()
        .iter()
        .filter(|dir| is_plugin_dir(dir))
        .map(|dir| desktop::name_of(dir))
        .collect();
    names.sort();
    names
}

/// Write the marketplace file for the copies the store holds now.
fn write_store(store: &Path) -> Result<()> {
    let plugins: Vec<Value> = store_plugins(store)
        .into_iter()
        .map(|name| {
            let manifest = read_json(
                &store
                    .join("plugins")
                    .join(&name)
                    .join(".claude-plugin")
                    .join("plugin.json"),
            );
            let description = manifest
                .as_ref()
                .and_then(|manifest| manifest.get("description")?.as_str())
                .unwrap_or("Copied from an account by chatkeep.")
                .to_string();
            json!({
                "name": name,
                "source": format!("./plugins/{name}"),
                "description": description,
            })
        })
        .collect();
    let marketplace = json!({
        "name": STORE_NAME,
        "owner": {"name": "chatkeep"},
        "metadata": {
            "description": "Plugins chatkeep copied from an account, so every account on this machine can use them.",
        },
        "plugins": plugins,
    });
    write_atomic(
        &store.join(".claude-plugin").join("marketplace.json"),
        serde_json::to_string_pretty(&marketplace)?.as_bytes(),
    )
}

/// Delete the copy of `name`, and the whole store once it holds no copy.
fn drop_copy(store: &Path, name: &str) -> Result<()> {
    remove_path(&store.join("plugins").join(name))?;
    if store_plugins(store).is_empty() {
        remove_path(store)
    } else {
        write_store(store)
    }
}

/// A change to the local plugins, ready to show and to run.
#[derive(Debug, Clone)]
pub struct Plan {
    pub title: &'static str,
    pub plugin: String,
    /// What Claude Code is asked to do, one command per line.
    pub commands: Vec<String>,
    steps: Vec<Step>,
    pub report: Report,
    pub affected: Vec<String>,
    pub nothing: bool,
    pub origin: Option<Origin>,
    /// Whether a failed install from the marketplace can be tried again from the app's copy.
    copy_is_left: bool,
    expect_present: bool,
}

#[derive(Debug, Clone)]
enum Step {
    /// Put a copy of the cached plugin in chatkeep's marketplace.
    Copy {
        from: PathBuf,
        name: String,
    },
    Run(Vec<String>),
    /// Take the copy out of chatkeep's marketplace again.
    Drop {
        name: String,
    },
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

pub fn plan_make_local(
    rt: &Runtime,
    overview: &Overview,
    spec: &str,
    from: Option<PluginFrom>,
) -> Result<Plan> {
    let row = overview.find(spec)?;
    let mut report = Report::default();
    if let Some(local) = &row.local {
        report
            .skipped
            .push(format!("{} is local already, as {}", row.title(), local.id));
        return Ok(Plan {
            title: "Make plugin local",
            plugin: local.name.clone(),
            commands: Vec::new(),
            steps: Vec::new(),
            report,
            affected: affected(&overview.people),
            nothing: true,
            origin: None,
            copy_is_left: false,
            expect_present: true,
        });
    }
    if let Some(reason) = row.blocked() {
        bail!("{} cannot be made local. {reason}", row.title());
    }
    let name = row
        .install_name
        .clone()
        .context("the plugin has no name to install it under")?;
    let origin = match from {
        None => row.origin(),
        Some(PluginFrom::Upstream) => row.upstream(),
        Some(PluginFrom::Cached) => row.cached(),
    };
    let Some(origin) = origin else {
        return Err(ui::hinted(
            format!(
                "{} cannot be installed from {}",
                row.title(),
                match from {
                    Some(PluginFrom::Cached) => "a copy: the app keeps none on this machine",
                    _ => "its marketplace: chatkeep does not know its address",
                }
            ),
            "Leave --from out to let chatkeep choose.",
        ));
    };
    let mut steps = Vec::new();
    let install = match &origin {
        Origin::Upstream(url) => {
            report.applied.push(format!(
                "install {} for every account, from {url}",
                row.title()
            ));
            words(&[
                "plugin",
                "install",
                &name,
                "--marketplace",
                url,
                "--scope",
                "user",
            ])
        }
        Origin::Cached(from) => {
            let store = store_dir(&rt.layout);
            steps.push(Step::Copy {
                from: from.clone(),
                name: name.clone(),
            });
            report.applied.push(format!(
                "copy {} from the app's cache to {}",
                row.title(),
                ui::home_relative(&store.join("plugins").join(&name).display().to_string())
            ));
            report.applied.push(format!(
                "install {} for every account, from that copy",
                row.title()
            ));
            report.warnings.push(
                "The copy is the version the app cached. It does not follow later uploads: remove it and make it local again to update it."
                    .to_string(),
            );
            words(&[
                "plugin",
                "install",
                &name,
                "--marketplace",
                &store.display().to_string(),
                "--scope",
                "user",
            ])
        }
    };
    steps.push(Step::Run(install.clone()));
    report.warnings.extend(reach_warning(&overview.people));
    if !row.accounts.is_empty() {
        report.warnings.push(format!(
            "These accounts keep their own copy: {}. Under them its skills and tools may show twice.",
            overview
                .people
                .labels(&row.accounts.iter().map(|seen| seen.member.clone()).collect::<Vec<_>>())
                .join(", ")
        ));
    }
    Ok(Plan {
        title: "Make plugin local",
        plugin: name,
        commands: vec![ClaudeCli::line(&install)],
        steps,
        report,
        affected: affected(&overview.people),
        nothing: false,
        copy_is_left: matches!(origin, Origin::Upstream(_)) && row.cached().is_some(),
        origin: Some(origin),
        expect_present: true,
    })
}

pub fn plan_remove_local(rt: &Runtime, overview: &Overview, spec: &str) -> Result<Plan> {
    let row = overview.find(spec)?;
    let Some(local) = &row.local else {
        return Err(ui::hinted(
            format!("{} is not installed on this machine", row.title()),
            "It lives in the accounts that have it: chatkeep claude plugins todo shows where to remove it.",
        ));
    };
    let mut report = Report::default();
    let uninstall = words(&["plugin", "uninstall", &local.id, "--scope", "user"]);
    let mut steps = vec![Step::Run(uninstall.clone())];
    let mut commands = vec![ClaudeCli::line(&uninstall)];
    report
        .applied
        .push(format!("uninstall local plugin {}", local.id));
    if local.marketplace == STORE_NAME {
        let store = store_dir(&rt.layout);
        let others = store_plugins(&store)
            .into_iter()
            .any(|name| name != local.name);
        if !others {
            // The last copy goes, so Claude Code forgets the marketplace before its folder
            // is deleted.
            let forget = words(&["plugin", "marketplace", "remove", STORE_NAME]);
            commands.push(ClaudeCli::line(&forget));
            steps.push(Step::Run(forget));
        }
        steps.push(Step::Drop {
            name: local.name.clone(),
        });
        report.applied.push(format!(
            "delete chatkeep's copy in {}",
            ui::home_relative(
                &store
                    .join("plugins")
                    .join(&local.name)
                    .display()
                    .to_string()
            )
        ));
    }
    if !overview.people.members.is_empty() {
        report.warnings.push(
            "Every account on this machine loses it in Claude Code. Accounts that have it themselves keep it."
                .to_string(),
        );
    }
    Ok(Plan {
        title: "Remove local plugin",
        plugin: local.name.clone(),
        commands,
        steps,
        report,
        affected: affected(&overview.people),
        nothing: false,
        origin: None,
        copy_is_left: false,
        expect_present: false,
    })
}

/// Run `plan`, then read Claude Code's list again: the plan is done only when the plugin is
/// really installed, or really gone. A dry run does nothing.
pub fn apply(rt: &Runtime, cli: Option<&ClaudeCli>, plan: &Plan) -> Result<Report> {
    if rt.dry_run || plan.nothing {
        return Ok(plan.report.clone());
    }
    let cli = cli.context("the claude command was not found")?;
    let store = store_dir(&rt.layout);
    let mut copied: Option<String> = None;
    for step in &plan.steps {
        match step {
            Step::Copy { from, name } => {
                let dest = store.join("plugins").join(name);
                // A copy left by an earlier try is replaced: the plugin is not installed, or
                // the plan would have said so.
                remove_path(&dest)?;
                copy_tree(from, &dest)?;
                copied = Some(name.clone());
                write_store(&store)?;
            }
            Step::Run(args) => {
                if let Err(err) = cli.run(args, &[]) {
                    // A copy nothing was installed from must not stay behind as a plugin
                    // Claude Code could offer.
                    if let Some(name) = &copied {
                        drop_copy(&store, name)?;
                    }
                    if plan.copy_is_left {
                        return Err(ui::hinted(
                            format!("{err:#}"),
                            "The app keeps a copy of this plugin: run it again with --from cached.",
                        ));
                    }
                    return Err(err);
                }
            }
            Step::Drop { name } => drop_copy(&store, name)?,
        }
    }
    let present = local_plugins(&rt.layout)?
        .iter()
        .any(|plugin| plugin.name == plan.plugin);
    if present != plan.expect_present {
        bail!(
            "claude said it was done, but plugin {} is {} installed",
            plan.plugin,
            if present { "still" } else { "not" }
        );
    }
    Ok(plan.report.clone())
}
