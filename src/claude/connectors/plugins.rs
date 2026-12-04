//! Plugins: the ones each account has on Anthropic's side, as the app cached them, next to
//! the plugins Claude Code installed on this machine for every account.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::address::clean;
use super::args::PluginFrom;
use super::tool::ClaudeCli;
use super::{People, reach_warning, record_time};
use crate::claude::sync::{self, LocalChange};
use crate::claude::{Layout, Runtime, config, desktop};
use crate::engine::Report;
use crate::engine::fsops::{remove_path, write_atomic};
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
    /// The copy of the plugin the app keeps on this machine, when it is safe to copy.
    pub cached: Option<PathBuf>,
    /// How many links that copy holds. They stay inside the plugin and are left out of
    /// chatkeep's own copy.
    pub links: usize,
    /// Why the copy the app keeps cannot be used, when it cannot.
    pub refused: Option<String>,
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
    /// A copy of this plugin in chatkeep's marketplace that Claude Code has not installed:
    /// what a removal that stopped half way left behind.
    /// The name of that copy in the store: a plain folder name chatkeep read from the store
    /// itself, never one taken from another file.
    pub leftover: Option<String>,
    /// Another plugin whose copy already sits in chatkeep's marketplace under this
    /// plugin's install name.
    pub namesake: Option<String>,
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
        if self.leftover.is_some() {
            return Some(
                "An earlier removal did not finish. Remove it once more first.".to_string(),
            );
        }
        if self.accounts.is_empty() {
            return Some("No account has this plugin.".to_string());
        }
        if self.install_name.is_none() {
            return Some(
                "chatkeep cannot tell what this plugin is called in its marketplace.".to_string(),
            );
        }
        if let (Some(holder), None) = (&self.namesake, &self.upstream) {
            return Some(format!(
                "Another plugin of this name is installed from a copy already: {holder}. Remove that one first."
            ));
        }
        if self.origin().is_none() {
            if let Some(reason) = self.accounts.iter().find_map(|seen| seen.refused.clone()) {
                return Some(reason);
            }
            return Some(
                "chatkeep found no address to install it from and no copy on this machine."
                    .to_string(),
            );
        }
        None
    }

    /// Whether `remove-local` has something to do for it.
    pub fn can_remove(&self) -> bool {
        match &self.local {
            Some(local) => removable_id(&local.id),
            None => self.leftover.is_some(),
        }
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
        let store = store_dir(&rt.layout);
        attach_local(
            &mut rows,
            local_plugins(&rt.layout)?,
            &store_origins(&store),
        );
        mark_copies(&mut rows, &store);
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
        let spec = spec.trim();
        let found: Vec<&Row> = self.rows.iter().filter(|row| row.matches(spec)).collect();
        match found.as_slice() {
            [row] => Ok(row),
            [] => Err(ui::hinted(
                format!("no plugin is called {}", clean(spec)),
                "chatkeep claude plugins ls shows the names.",
            )),
            several => bail!(
                "{} matches several: {}. Pass one of those.",
                clean(spec),
                several
                    .iter()
                    .map(|row| row.key.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

/// A plugin name chatkeep hands to Claude Code and uses as a folder name: letters, digits,
/// `-`, `_` and `.`, starting with a letter or a digit so it is never read as a flag, and
/// without `..`.
fn safe_name(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_alphanumeric())
        && !name.contains("..")
        && !name.ends_with('.')
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
}

/// An id of an installed plugin that chatkeep hands to Claude Code and may delete a copy
/// for: a safe name, and a marketplace name without a path in it.
fn removable_id(id: &str) -> bool {
    let (name, marketplace) = id.split_once('@').unwrap_or((id, ""));
    safe_name(name)
        && !marketplace.starts_with('-')
        && !marketplace.contains(['/', '\\'])
        && !marketplace.contains("..")
}

/// An upstream address chatkeep hands to Claude Code: https, and nothing in it that could be
/// a secret. It is written out again by the parser.
fn clean_upstream(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw.trim()).ok()?;
    let plain = url.scheme() == "https"
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();
    plain.then(|| url.to_string().trim_end_matches('/').to_string())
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

/// A plugin folder of the app's cache that is safe to copy from.
struct SafeCopy {
    dir: PathBuf,
    /// Links that stay inside the plugin: left out of chatkeep's copy.
    links: usize,
}

/// Check that `dir` really is a plugin in the app's own cache. Its real path has to lie in
/// the real cache folder, it may not be a link itself, and nothing in it may link to a place
/// outside the plugin: a copy would otherwise carry a door to other files into Claude Code.
fn safe_copy(dir: &Path, cache: &Path) -> std::result::Result<SafeCopy, String> {
    let outside = "The copy the app names does not lie in the app's own cache.";
    let cache = cache.canonicalize().map_err(|_| outside.to_string())?;
    let is_link = fs::symlink_metadata(dir).map_or(true, |meta| meta.file_type().is_symlink());
    if is_link {
        return Err("The copy in the app's cache is a link to another folder.".to_string());
    }
    let real = dir.canonicalize().map_err(|_| outside.to_string())?;
    if !real.starts_with(&cache) || real == cache {
        return Err(outside.to_string());
    }
    if !is_plugin_dir(&real) {
        return Err("The copy in the app's cache holds no plugin.".to_string());
    }
    let mut links = 0;
    for entry in walkdir::WalkDir::new(&real).follow_links(false) {
        let entry = entry.map_err(|_| "The copy in the app's cache cannot be read.".to_string())?;
        if !entry.path_is_symlink() {
            // A pipe, a socket or a device is nothing to copy: reading one can hang, or
            // read from somewhere else.
            let kind = entry.file_type();
            if !kind.is_dir() && !kind.is_file() {
                return Err(
                    "The copy in the app's cache holds something that is not a plain file."
                        .to_string(),
                );
            }
            continue;
        }
        let stays = entry
            .path()
            .canonicalize()
            .is_ok_and(|target| target.starts_with(&real));
        if !stays {
            return Err(
                "The copy in the app's cache holds a link to a file outside the plugin."
                    .to_string(),
            );
        }
        links += 1;
    }
    Ok(SafeCopy { dir: real, links })
}

/// Open `path` for reading without following a link at its end, so a file swapped for a
/// link between the check and the copy is refused instead of read.
fn open_plain(path: &Path) -> Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Not blocking: a pipe put there in the meantime must not make the open hang.
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options
        .open(path)
        .with_context(|| format!("failed to open {}", path.display()))?;
    if !file.metadata()?.is_file() {
        bail!("{} is not a plain file", path.display());
    }
    Ok(file)
}

/// Copy the folders and plain files of `from` to `dest`. Links are not copied, and nothing
/// is read through one: each file is opened without following links and has to be a plain
/// file once it is open. A file with several names is copied as its content, into a file of
/// its own.
fn copy_plain(from: &Path, dest: &Path) -> Result<()> {
    for entry in walkdir::WalkDir::new(from).follow_links(false) {
        let entry = entry?;
        let target = dest.join(entry.path().strip_prefix(from)?);
        let kind = entry.file_type();
        if kind.is_dir() {
            fs::create_dir_all(&target)
                .with_context(|| format!("failed to create {}", target.display()))?;
        } else if kind.is_file() {
            let mut source = open_plain(entry.path())?;
            let mut copy = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)
                .with_context(|| format!("failed to create {}", target.display()))?;
            std::io::copy(&mut source, &mut copy)
                .with_context(|| format!("failed to copy {}", entry.path().display()))?;
        } else if !kind.is_symlink() {
            bail!("{} is not a plain file", entry.path().display());
        }
    }
    Ok(())
}

/// The copy a plugin list names for the plugin `name`: a folder directly in the account's
/// own `rpm` cache, holding a plugin that calls itself `name`.
fn listed_copy(
    dir: &Path,
    rpm: &Path,
    cache: &Path,
    name: &str,
) -> std::result::Result<SafeCopy, String> {
    let copy = safe_copy(dir, cache)?;
    let own = rpm
        .canonicalize()
        .is_ok_and(|rpm| copy.dir.parent() == Some(rpm.as_path()));
    if !own {
        return Err("The copy the app names is not in this account's own cache.".to_string());
    }
    if declared_name(&copy.dir).as_deref() != Some(name) {
        return Err("The copy the app names holds another plugin.".to_string());
    }
    Ok(copy)
}

type SeenAt = BTreeMap<String, Option<SystemTime>>;

fn seen(
    member: &str,
    enabled: Option<bool>,
    copy: Option<std::result::Result<SafeCopy, String>>,
) -> Seen {
    let (cached, links, refused) = match copy {
        Some(Ok(copy)) => (Some(copy.dir), copy.links, None),
        Some(Err(reason)) => (None, 0, Some(reason)),
        None => (None, 0, None),
    };
    Seen {
        member: member.to_string(),
        enabled,
        cached,
        links,
        refused,
    }
}

fn empty_row(key: String, name: String) -> Row {
    Row {
        key,
        name,
        install_name: None,
        display_name: None,
        marketplace: None,
        kind: None,
        upstream: None,
        accounts: Vec::new(),
        missing_in: Vec::new(),
        local: None,
        leftover: None,
        namesake: None,
    }
}

/// What the app cached about the plugins of each account: the manifest of its plugin sync
/// (`rpm/manifest.json`) and the list its Code tab shows (`plugin-list`).
fn account_plugins(layout: &Layout, people: &People) -> Result<(SeenAt, Vec<Row>)> {
    let mut seen_at = SeenAt::new();
    let mut rows: BTreeMap<String, Row> = BTreeMap::new();
    let Some(root) = layout.desktop_dir.as_ref() else {
        return Ok((seen_at, Vec::new()));
    };
    let cache = root.join("local-agent-mode-sessions");
    let text = |entry: &Value, key: &str| {
        entry
            .get(key)
            .and_then(Value::as_str)
            .map(clean)
            .filter(|value| !value.is_empty())
    };
    for member in &people.members {
        let id = member.id();
        let rpm = cache
            .join(&member.account)
            .join(&member.organization)
            .join("rpm");
        if let Some(manifest) = read_json(&rpm.join("manifest.json")) {
            seen_at.insert(
                id.clone(),
                manifest
                    .get("lastUpdated")
                    .and_then(Value::as_i64)
                    .and_then(record_time),
            );
            let plugins = manifest.get("plugins").and_then(Value::as_array);
            for plugin in plugins.into_iter().flatten() {
                let Some(name) = text(plugin, "name") else {
                    continue;
                };
                let marketplace = text(plugin, "marketplaceName");
                let key = format!("{name}@{}", marketplace.as_deref().unwrap_or("unknown"));
                // The folder is named after the plugin's id; one that is no plain name is
                // not looked for at all.
                let copy = text(plugin, "id")
                    .filter(|folder| safe_name(folder))
                    .map(|folder| rpm.join(folder))
                    .filter(|dir| fs::symlink_metadata(dir).is_ok())
                    .map(|dir| safe_copy(&dir, &cache));
                let found = seen(&id, None, copy);
                let install_name = found
                    .cached
                    .as_deref()
                    .and_then(declared_name)
                    .or_else(|| found.cached.is_none().then(|| plain_name(&name)).flatten());
                let row = rows
                    .entry(key.clone())
                    .or_insert_with(|| empty_row(key, name));
                row.display_name = row
                    .display_name
                    .take()
                    .or_else(|| text(plugin, "displayName"));
                row.marketplace = row.marketplace.take().or(marketplace);
                row.kind = row.kind.take().or_else(|| text(plugin, "marketplaceKind"));
                if row.upstream.is_none() {
                    row.upstream = plugin
                        .get("upstreamRepoUrl")
                        .and_then(Value::as_str)
                        .and_then(clean_upstream);
                }
                if row.install_name.is_none() {
                    row.install_name = install_name;
                }
                row.accounts.push(found);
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
                // The folder the list names has to be a plugin folder of this account's own
                // cache, and the plugin in it has to be the one the list says it is.
                let copy = plugin
                    .get("installPath")
                    .and_then(Value::as_str)
                    .map(|path| listed_copy(Path::new(path), &rpm, &cache, &name));
                let found = seen(&id, enabled, copy);
                let install_name = found
                    .cached
                    .as_deref()
                    .and_then(declared_name)
                    .or_else(|| found.cached.is_none().then(|| plain_name(&name)).flatten());
                let row = rows
                    .entry(key.clone())
                    .or_insert_with(|| empty_row(key, name));
                row.marketplace = row.marketplace.take().or(marketplace);
                if row.install_name.is_none() {
                    row.install_name = install_name;
                }
                match row.accounts.iter_mut().find(|seen| seen.member == id) {
                    Some(seen) => {
                        seen.enabled = enabled;
                        if seen.cached.is_none() && found.cached.is_some() {
                            seen.cached = found.cached;
                            seen.links = found.links;
                            seen.refused = None;
                        }
                    }
                    None => row.accounts.push(found),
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
    for (raw, installs) in plugins.into_iter().flatten() {
        let user = installs
            .as_array()
            .into_iter()
            .flatten()
            .find(|install| install.get("scope").and_then(Value::as_str) == Some("user"));
        let Some(install) = user else {
            continue;
        };
        let id = clean(raw);
        let (name, marketplace) = id.split_once('@').unwrap_or((id.as_str(), ""));
        found.push(LocalPlugin {
            name: name.to_string(),
            marketplace: marketplace.to_string(),
            version: install.get("version").and_then(Value::as_str).map(clean),
            enabled: !switched_off(raw),
            id: id.clone(),
        });
    }
    Ok(found)
}

/// Whether Claude Code knows chatkeep's marketplace.
fn marketplace_known(layout: &Layout) -> bool {
    read_json(
        &layout
            .config_dir
            .join("plugins")
            .join("known_marketplaces.json"),
    )
    .is_some_and(|known| known.get(STORE_NAME).is_some())
}

/// Give each local plugin to the account plugin it was installed for. A copy chatkeep made
/// belongs to the row chatkeep wrote down for it; a plugin from a marketplace to the row of
/// the same id, or to the only row of that name. Two account plugins of one name are never
/// both called local because one of them is.
fn attach_local(rows: &mut Vec<Row>, local: Vec<LocalPlugin>, origins: &BTreeMap<String, String>) {
    for plugin in local {
        let named = |rows: &[Row]| -> Vec<usize> {
            rows.iter()
                .enumerate()
                .filter(|(_, row)| {
                    row.local.is_none()
                        && !row.accounts.is_empty()
                        && row.install_name.as_deref() == Some(plugin.name.as_str())
                })
                .map(|(index, _)| index)
                .collect()
        };
        let position = if plugin.marketplace == STORE_NAME {
            match origins.get(&plugin.name) {
                Some(key) => rows.iter().position(|row| &row.key == key),
                None => match named(rows).as_slice() {
                    [only] => Some(*only),
                    _ => None,
                },
            }
        } else {
            rows.iter()
                .position(|row| row.key == plugin.id)
                .or_else(|| match named(rows).as_slice() {
                    [only] => Some(*only),
                    _ => None,
                })
        };
        match position {
            Some(index) => rows[index].local = Some(plugin),
            None => {
                let mut row = empty_row(plugin.id.clone(), plugin.name.clone());
                row.install_name = Some(plugin.name.clone());
                row.marketplace = Some(plugin.marketplace.clone()).filter(|name| !name.is_empty());
                row.local = Some(plugin);
                rows.push(row);
            }
        }
    }
}

/// Mark what chatkeep's marketplace holds beyond the installed plugins: a copy a removal
/// left behind, and a copy that takes the name another plugin would need.
fn mark_copies(rows: &mut Vec<Row>, store: &Path) {
    let origins = store_origins(store);
    for name in store_plugins(store) {
        let owner = origins.get(&name).cloned();
        let installed = rows.iter().any(|row| {
            row.local
                .as_ref()
                .is_some_and(|local| local.marketplace == STORE_NAME && local.name == name)
        });
        let own = rows.iter().position(|row| Some(&row.key) == owner.as_ref());
        if !installed {
            match own {
                Some(index) => rows[index].leftover = Some(name.clone()),
                None => {
                    let mut row = empty_row(format!("{name}@{STORE_NAME}"), name.clone());
                    row.install_name = Some(name.clone());
                    row.marketplace = Some(STORE_NAME.to_string());
                    row.leftover = Some(name.clone());
                    rows.push(row);
                }
            }
        }
        let holder = owner.unwrap_or_else(|| format!("{name}@{STORE_NAME}"));
        for (index, row) in rows.iter_mut().enumerate() {
            let takes = row.install_name.as_deref() == Some(name.as_str())
                && Some(index) != own
                && row.key != holder
                && row.local.is_none();
            if takes {
                row.namesake = Some(holder.clone());
            }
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
                .map(clean)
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
        .filter(|name| safe_name(name))
        .collect();
    names.sort();
    names
}

/// Which account plugin each copy in the store was made from, by the copy's name. Two
/// plugins can share a name; this is how chatkeep knows whose copy it holds.
fn store_origins(store: &Path) -> BTreeMap<String, String> {
    read_json(&store.join("origins.json"))
        .and_then(|json| serde_json::from_value(json).ok())
        .unwrap_or_default()
}

/// Write the marketplace file, and whose copies they are, for what the store holds now.
fn write_store(store: &Path, origins: &BTreeMap<String, String>) -> Result<()> {
    let names = store_plugins(store);
    let plugins: Vec<Value> = names
        .iter()
        .map(|name| {
            let manifest = read_json(
                &store
                    .join("plugins")
                    .join(name)
                    .join(".claude-plugin")
                    .join("plugin.json"),
            );
            let description = manifest
                .as_ref()
                .and_then(|manifest| manifest.get("description")?.as_str())
                .map(clean)
                .unwrap_or_else(|| "Copied from an account by chatkeep.".to_string());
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
    )?;
    let kept: BTreeMap<&String, &String> = origins
        .iter()
        .filter(|(name, _)| names.contains(name))
        .collect();
    write_atomic(
        &store.join("origins.json"),
        serde_json::to_string_pretty(&kept)?.as_bytes(),
    )
}

/// Delete the copy of `name`, and the whole store once it holds no copy. Nothing outside
/// the store is ever deleted: the name has to be a plain folder name, and the folder it
/// leads to has to really lie in the store's own `plugins` folder.
fn drop_copy(store: &Path, name: &str) -> Result<()> {
    if !safe_name(name) {
        bail!("chatkeep does not delete a copy with that name");
    }
    let copies = store.join("plugins");
    let target = copies.join(name);
    if fs::symlink_metadata(&target).is_ok() {
        let inside = match (target.canonicalize(), copies.canonicalize()) {
            (Ok(real), Ok(copies)) => real.parent() == Some(copies.as_path()),
            _ => false,
        };
        let is_link = fs::symlink_metadata(&target).is_ok_and(|meta| meta.file_type().is_symlink());
        if is_link {
            // A link is taken away itself; what it points at is not chatkeep's.
            fs::remove_file(&target)
                .with_context(|| format!("failed to remove {}", target.display()))?;
        } else if inside {
            remove_path(&target)?;
        } else {
            bail!("{} does not lie in chatkeep's own folder", target.display());
        }
    }
    if store_plugins(store).is_empty() {
        // The store itself goes only when it is the folder chatkeep made, not a link.
        let own = fs::symlink_metadata(store).is_ok_and(|meta| meta.is_dir());
        if own { remove_path(store) } else { Ok(()) }
    } else {
        write_store(store, &store_origins(store))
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
    /// The id the plugin has to have afterwards (install), or to have lost (removal), when
    /// chatkeep knows it beforehand.
    expect_id: Option<String>,
    expect_present: bool,
}

#[derive(Debug, Clone)]
enum Step {
    /// Put a copy of the cached plugin in chatkeep's marketplace, for the plugin of `key`.
    Copy {
        from: PathBuf,
        name: String,
        key: String,
    },
    Run(Vec<String>),
    /// Let Claude Code forget chatkeep's marketplace, when it knows it and no copy is left
    /// but `name`.
    Forget {
        name: String,
    },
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

fn forget_command() -> Vec<String> {
    words(&["plugin", "marketplace", "remove", "--", STORE_NAME])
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
            expect_id: None,
            expect_present: true,
        });
    }
    if let Some(reason) = row.blocked() {
        bail!("{} cannot be made local. {reason}", row.title());
    }
    let name = row
        .install_name
        .clone()
        .filter(|name| safe_name(name))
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
                    Some(PluginFrom::Cached) => "a copy: the app keeps none that is safe to use",
                    _ => "its marketplace: chatkeep does not know its address",
                }
            ),
            "Leave --from out to let chatkeep choose.",
        ));
    };
    let mut steps = Vec::new();
    let mut expect_id = None;
    let install = match &origin {
        Origin::Upstream(url) => {
            report.applied.push(format!(
                "install {} for every account, from {url}",
                row.title()
            ));
            words(&[
                "plugin",
                "install",
                "--marketplace",
                url,
                "--scope",
                "user",
                "--",
                &name,
            ])
        }
        Origin::Cached(from) => {
            // One name is one plugin in a marketplace. A copy under this name that belongs
            // to another plugin stays what it is.
            if let Some(holder) = &row.namesake {
                return Err(ui::hinted(
                    format!(
                        "another plugin named {name} is installed from a copy already: {holder}"
                    ),
                    "Remove that one first: chatkeep claude plugins remove-local.",
                ));
            }
            let store = store_dir(&rt.layout);
            steps.push(Step::Copy {
                from: from.clone(),
                name: name.clone(),
                key: row.key.clone(),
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
            let links: usize = row
                .accounts
                .iter()
                .filter(|seen| seen.cached.as_ref() == Some(from))
                .map(|seen| seen.links)
                .sum();
            if links > 0 {
                report.warnings.push(format!(
                    "{} in the cached plugin {} left out of the copy.",
                    ui::plural(links, "link", "links"),
                    if links == 1 { "is" } else { "are" }
                ));
            }
            expect_id = Some(format!("{name}@{STORE_NAME}"));
            words(&[
                "plugin",
                "install",
                "--marketplace",
                &store.display().to_string(),
                "--scope",
                "user",
                "--",
                &name,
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
        expect_id,
        expect_present: true,
    })
}

pub fn plan_remove_local(rt: &Runtime, overview: &Overview, spec: &str) -> Result<Plan> {
    let row = overview.find(spec)?;
    if !row.can_remove() {
        return Err(ui::hinted(
            format!("{} is not installed on this machine", row.title()),
            "It lives in the accounts that have it: chatkeep claude plugins todo shows where to remove it.",
        ));
    }
    let mut report = Report::default();
    let mut steps = Vec::new();
    let mut commands = Vec::new();
    let store = store_dir(&rt.layout);
    let (name, from_store, expect_id) = match &row.local {
        Some(local) => {
            if !removable_id(&local.id) {
                bail!(
                    "{} has a name chatkeep does not hand to Claude Code",
                    local.id
                );
            }
            let uninstall = words(&["plugin", "uninstall", "--scope", "user", "--", &local.id]);
            commands.push(ClaudeCli::line(&uninstall));
            steps.push(Step::Run(uninstall));
            report
                .applied
                .push(format!("uninstall local plugin {}", local.id));
            (
                local.name.clone(),
                local.marketplace == STORE_NAME,
                Some(local.id.clone()),
            )
        }
        // Nothing is installed any more; only what an earlier removal left behind goes.
        None => (
            row.leftover.clone().context("there is no copy to remove")?,
            true,
            None,
        ),
    };
    if !safe_name(&name) {
        bail!(
            "{} has a name chatkeep does not use as a folder name",
            row.title()
        );
    }
    if from_store {
        let last = !store_plugins(&store).into_iter().any(|other| other != name);
        if last && marketplace_known(&rt.layout) {
            commands.push(ClaudeCli::line(&forget_command()));
        }
        steps.push(Step::Forget { name: name.clone() });
        steps.push(Step::Drop { name: name.clone() });
        if store.join("plugins").join(&name).exists() {
            report.applied.push(format!(
                "delete chatkeep's copy in {}",
                ui::home_relative(&store.join("plugins").join(&name).display().to_string())
            ));
        }
    }
    if !overview.people.members.is_empty() && row.local.is_some() {
        report.warnings.push(
            "Every account on this machine loses it in Claude Code. Accounts that have it themselves keep it."
                .to_string(),
        );
    }
    Ok(Plan {
        title: "Remove local plugin",
        plugin: name,
        commands,
        steps,
        report,
        affected: affected(&overview.people),
        nothing: false,
        origin: None,
        copy_is_left: false,
        expect_id,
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
    let ids = |layout: &Layout| -> Result<BTreeSet<String>> {
        Ok(local_plugins(layout)?
            .into_iter()
            .map(|plugin| plugin.id)
            .collect())
    };
    let before = ids(&rt.layout)?;
    let mut copied: Option<String> = None;
    for step in &plan.steps {
        match step {
            Step::Copy { from, name, key } => {
                let dest = store.join("plugins").join(name);
                if fs::symlink_metadata(&dest).is_ok() {
                    bail!("chatkeep already keeps a copy named {name}; remove that one first");
                }
                // The cache is checked once more at the moment of the copy: it may have
                // changed since the plan was shown.
                let cache = rt
                    .layout
                    .desktop_dir
                    .as_ref()
                    .context("the desktop app has no data folder")?
                    .join("local-agent-mode-sessions");
                let safe = safe_copy(from, &cache).map_err(anyhow::Error::msg)?;
                copy_plain(&safe.dir, &dest)?;
                copied = Some(name.clone());
                let mut origins = store_origins(&store);
                origins.insert(name.clone(), key.clone());
                write_store(&store, &origins)?;
            }
            Step::Run(args) => {
                if let Err(err) = cli.run(args, false) {
                    // A copy nothing was installed from must not stay behind as a plugin
                    // Claude Code could offer, and neither must a marketplace that only
                    // this run made Claude Code learn.
                    if let Some(name) = &copied {
                        drop_copy(&store, name)?;
                        if store_plugins(&store).is_empty() && marketplace_known(&rt.layout) {
                            cli.run(&forget_command(), false)
                                .context("the install failed, and the marketplace chatkeep added for it could not be removed")?;
                        }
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
            Step::Forget { name } => {
                let last = !store_plugins(&store)
                    .into_iter()
                    .any(|other| &other != name);
                if last && marketplace_known(&rt.layout) {
                    cli.run(&forget_command(), false)?;
                }
            }
            Step::Drop { name } => drop_copy(&store, name)?,
        }
    }
    let after = ids(&rt.layout)?;
    let done = match (&plan.expect_id, plan.expect_present) {
        (Some(id), true) => after.contains(id),
        // The marketplace decides the id, so it is the one that is new and has the name.
        (None, true) => after
            .difference(&before)
            .any(|id| id.split('@').next() == Some(plan.plugin.as_str())),
        (Some(id), false) => !after.contains(id),
        (None, false) => true,
    };
    if !done {
        bail!(
            "claude said it was done, but plugin {} is {} installed",
            plan.plugin,
            if plan.expect_present { "not" } else { "still" }
        );
    }
    sync::log_local(
        &rt.layout.chatkeep_home,
        if plan.expect_present {
            LocalChange::MadeLocal
        } else {
            LocalChange::RemovedLocal
        },
        "plugin",
        &plan.plugin,
    );
    Ok(plan.report.clone())
}
