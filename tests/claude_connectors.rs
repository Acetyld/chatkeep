//! Connectors and plugins across desktop app accounts, on a fake home: fake chat records and
//! plugin caches, and a fake `claude` command that writes down how it was called.

#![cfg(unix)]

mod common;

use chatkeep::claude::connectors::args::{ConnectorLocalArgs, PluginFrom, Transport};
use chatkeep::claude::connectors::todo::{self, Action, Kind};
use chatkeep::claude::connectors::tool::{BIN_ENV, ClaudeCli};
use chatkeep::claude::connectors::{plugins, servers};
use chatkeep::claude::identity;
use chatkeep::cli::{Cli, Tools, WriteFlags, dispatch_with};
use chatkeep::json;
use clap::Parser;
use common::claude_home::Home;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

const A: &str = "aaaaaaaa-1111-4111-8111-111111111111";
const B: &str = "bbbbbbbb-2222-4222-8222-222222222222";
const C: &str = "cccccccc-3333-4333-8333-333333333333";
const PLANE: &str = "https://mcp.plane.so/http/mcp";
const STAFF: &str = "https://staff-mcp.example.test/mcp";
const SECRET: &str = "https://hooks.example.test/mcp?token=s3cr3t-value";
const UPSTREAM: &str = "https://github.com/anthropics/knowledge-work-plugins";

/// A `claude` that appends its arguments to `calls.log` in the data folder it is pointed at
/// and changes the settings there the way the real one does. A file named `fail` makes it
/// refuse; one named `lie` makes it report success without doing anything.
const FAKE: &str = r#"#!/bin/sh
dir="$CLAUDE_CONFIG_DIR"
mkdir -p "$dir/plugins"
printf '%s\n' "$*" >> "$dir/calls.log"
if [ -f "$dir/fail" ]; then
  echo "refused: $*" >&2
  exit 1
fi
[ -f "$dir/lie" ] && exit 0
case "$1 $2" in
  "mcp add")
    printf '{"mcpServers":{"%s":{"type":"%s","url":"%s"}}}' "$7" "$4" "$8" > "$dir/.claude.json" ;;
  "mcp remove")
    printf '{}' > "$dir/.claude.json" ;;
  "plugin install")
    case "$5" in /*) market=chatkeep-local ;; *) market=knowledge-work-plugins ;; esac
    printf '{"version":2,"plugins":{"%s@%s":[{"scope":"user","version":"1.0.0"}]}}' "$3" "$market" \
      > "$dir/plugins/installed_plugins.json" ;;
  "plugin uninstall")
    printf '{"version":2,"plugins":{}}' > "$dir/plugins/installed_plugins.json" ;;
esac
exit 0
"#;

/// The fake `claude`, written once and named in `CHATKEEP_CLAUDE_BIN`, so a command that
/// looks the command up itself finds it and never the real one.
fn fake_claude() -> PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap().keep();
        let bin = dir.join("claude");
        fs::write(&bin, FAKE).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        // Set before any test starts a child process; every test asks for it first.
        unsafe { std::env::set_var(BIN_ENV, &bin) };
        bin
    })
    .clone()
}

struct Fixture {
    home: Home,
    cli: ClaudeCli,
}

impl Fixture {
    /// A home whose `.claude.json` sits in the data folder, as `CLAUDE_CONFIG_DIR` puts it.
    fn new() -> Self {
        let bin = fake_claude();
        let mut home = Home::new();
        home.rt.layout.config_file = home.rt.layout.config_dir.join(".claude.json");
        fs::create_dir_all(&home.rt.layout.config_dir).unwrap();
        let cli = ClaudeCli::at(bin, &home.rt.layout);
        Self { home, cli }
    }

    fn app(&self) -> PathBuf {
        self.home.rt.layout.desktop_dir.clone().unwrap()
    }

    fn data(&self) -> &Path {
        &self.home.rt.layout.config_dir
    }

    /// A chat record of `account`, written `age_minutes` ago, with the connectors it holds.
    fn record(&self, account: &str, org: &str, name: &str, age_minutes: u64, connectors: Value) {
        let dir = self
            .app()
            .join("claude-code-sessions")
            .join(account)
            .join(org);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join(format!("local_{name}.json"));
        let at = SystemTime::now() - Duration::from_secs(age_minutes * 60);
        let millis = at
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let mut body = json!({"sessionId": format!("local_{name}"), "lastActivityAt": millis});
        if !connectors.is_null() {
            body["remoteMcpServersConfig"] = connectors;
        }
        fs::write(&file, body.to_string()).unwrap();
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(at)
            .unwrap();
    }

    fn local_servers(&self, servers: Value) {
        fs::write(
            &self.home.rt.layout.config_file,
            json!({"numStartups": 3, "mcpServers": servers}).to_string(),
        )
        .unwrap();
    }

    /// The plugin sync manifest of an account, with a cached copy of every plugin in `cached`.
    fn account_plugins(&self, account: &str, org: &str, plugins: Value, cached: &[(&str, &str)]) {
        let rpm = self
            .app()
            .join("local-agent-mode-sessions")
            .join(account)
            .join(org)
            .join("rpm");
        fs::create_dir_all(&rpm).unwrap();
        fs::write(
            rpm.join("manifest.json"),
            json!({"lastUpdated": 1_796_000_000_000_i64, "plugins": plugins}).to_string(),
        )
        .unwrap();
        for (id, name) in cached {
            let dir = rpm.join(id);
            fs::create_dir_all(dir.join(".claude-plugin")).unwrap();
            fs::create_dir_all(dir.join("skills/hello")).unwrap();
            fs::write(
                dir.join(".claude-plugin/plugin.json"),
                json!({"name": name, "version": "1.4.1", "description": "Mail"}).to_string(),
            )
            .unwrap();
            fs::write(dir.join("skills/hello/SKILL.md"), "hello").unwrap();
        }
    }

    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.data().join("calls.log"))
            .map(|text| text.lines().map(str::to_string).collect())
            .unwrap_or_default()
    }

    fn name(&self, account: &str, name: &str) {
        identity::set_name(&self.home.rt, account, Some(name)).unwrap();
    }

    fn servers(&self) -> servers::Overview {
        servers::Overview::load(&self.home.rt).unwrap()
    }

    fn plugins(&self) -> plugins::Overview {
        plugins::Overview::load(&self.home.rt).unwrap()
    }

    fn run(&self, args: &[&str]) -> anyhow::Result<()> {
        let tools = Tools::new(None, Some(self.home.rt.clone()));
        let argv = std::iter::once("chatkeep").chain(args.iter().copied());
        dispatch_with(Cli::parse_from(argv), &tools)
    }

    fn json(&self, args: &[&str]) -> (Value, i32) {
        let tools = Tools::new(None, Some(self.home.rt.clone()));
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        let response = json::respond(&args, || Ok(tools.clone()));
        let body = serde_json::from_str(&response.body.to_string()).unwrap();
        (body, response.code)
    }
}

fn connector(uuid: &str, name: &str, url: &str) -> Value {
    json!({"uuid": uuid, "name": name, "url": url, "tools": [{"name": "list"}]})
}

/// Work has Plane and the staff server, Home has Plane, the staff server under another name
/// and one of Anthropic's own; nothing is known about Spare. Its-a-plan and a command server
/// are local in Claude Code, a second command server in the desktop app.
fn three_accounts() -> Fixture {
    let fx = Fixture::new();
    fx.record(
        A,
        "org-a",
        "old",
        600,
        json!([connector("u-old", "Gone", "https://gone.test/mcp")]),
    );
    fx.record(
        A,
        "org-a",
        "new",
        30,
        json!([
            connector("u-a1", "Plane", PLANE),
            connector("u-a2", "Staff", STAFF)
        ]),
    );
    // A chat chatkeep copied from another account carries no connectors: it says nothing.
    fx.record(A, "org-a", "copied", 1, Value::Null);
    fx.record(
        B,
        "org-b",
        "one",
        120,
        json!([
            connector("u-b1", "Plane", PLANE),
            connector("u-b2", "Staff MCP", &format!("{STAFF}/")),
            connector("u-b3", "Staff MCP", "https://other.example.test/mcp"),
            connector(
                "u-b4",
                "Claude Docs",
                "https://api.anthropic.com/v1/pages/mcp"
            ),
        ]),
    );
    fx.record(C, "org-c", "bare", 5, Value::Null);
    fx.local_servers(json!({
        "its-a-plan": {"type": "http", "url": "https://projects.example.test/api/mcp"},
        "whatsapp": {"type": "stdio", "command": "/bin/uv", "env": {"KEY": "ENV-SECRET"}},
    }));
    fs::write(
        fx.app().join("claude_desktop_config.json"),
        json!({"mcpServers": {"books": {"command": "/Applications/Books/bridge", "args": ["--key", "ARG-SECRET"]}}})
            .to_string(),
    )
    .unwrap();
    fx.home.signed_in(B);
    fx.name(A, "Work");
    fx.name(B, "Home");
    fx.name(C, "Spare");
    fx
}

fn row<'a>(overview: &'a servers::Overview, name: &str) -> &'a servers::Row {
    overview.find(name).unwrap()
}

fn make(connector: &str) -> ConnectorLocalArgs {
    ConnectorLocalArgs {
        flags: WriteFlags {
            dry_run: false,
            yes: true,
        },
        connector: Some(connector.to_string()),
        name: None,
        url: None,
        transport: None,
    }
}

fn error(result: anyhow::Result<impl Sized>) -> String {
    match result {
        Ok(_) => panic!("expected an error"),
        Err(err) => chatkeep::ui::error_text(chatkeep::ui::Theme::plain(), &err),
    }
}

#[test]
fn the_overview_joins_accounts_by_address_and_reads_the_newest_record() {
    let fx = three_accounts();
    let overview = fx.servers();

    let plane = row(&overview, "Plane");
    assert_eq!(plane.accounts.len(), 2);
    assert!(plane.missing_in.is_empty());
    assert!(plane.local.is_empty());
    assert_eq!(plane.url(), Some(PLANE));

    // One server under two names is one row, named as most accounts name it.
    let staff = row(&overview, STAFF);
    assert_eq!(staff.accounts.len(), 2);
    assert_eq!(staff.name, "Staff");
    // The other server called "Staff MCP" stays its own row, missing in Work.
    let other = row(&overview, "https://other.example.test/mcp");
    assert_eq!(other.missing_in, vec![format!("{A}/org-a")]);

    // The older record of Work is not read once a newer one holds connectors.
    assert!(overview.find("Gone").is_err());
    // An account without any connector list is unknown, not "missing everything".
    assert_eq!(overview.unknown(), vec![format!("{C}/org-c")]);
    assert!(
        overview
            .rows
            .iter()
            .all(|row| !row.missing_in.contains(&format!("{C}/org-c")))
    );
    let seen = overview.seen_at[&format!("{A}/org-a")].unwrap();
    let age = SystemTime::now().duration_since(seen).unwrap();
    assert!(
        age > Duration::from_secs(29 * 60) && age < Duration::from_secs(31 * 60),
        "{age:?}"
    );

    // Anthropic's own connectors come last and cannot be made local.
    let docs = overview.rows.last().unwrap();
    assert_eq!(docs.name, "Claude Docs");
    assert!(docs.built_in && docs.missing_in.is_empty());
    assert!(docs.blocked().unwrap().contains("Anthropic"));

    // Local servers show with where they are set up.
    let plan = row(&overview, "its-a-plan");
    assert_eq!(plan.local[0].source, servers::Source::ClaudeCode);
    assert_eq!(plan.local[0].transport, "http");
    assert_eq!(row(&overview, "whatsapp").local[0].transport, "stdio");
    assert_eq!(
        row(&overview, "books").local[0].source,
        servers::Source::DesktopConfig
    );
}

#[test]
fn nothing_that_could_be_a_secret_reaches_the_output() {
    let fx = three_accounts();
    fx.record(
        A,
        "org-a",
        "newest",
        2,
        json!([connector("u-s", "Hooks", SECRET)]),
    );
    let (body, code) = fx.json(&["claude", "connectors", "ls", "--json"]);
    assert_eq!(code, 0, "{body:#}");
    let (todo, _) = fx.json(&["claude", "connectors", "todo", "--json"]);
    let text = fx.servers();
    let shown = chatkeep::claude::connectors::render::connectors(
        chatkeep::ui::Theme::plain(),
        &text,
        Some(200),
    );
    for output in [body.to_string(), todo.to_string(), shown] {
        for secret in ["s3cr3t", "ENV-SECRET", "ARG-SECRET", "/bin/uv", "bridge"] {
            assert!(!output.contains(secret), "{secret} in {output}");
        }
    }
    let hooks = body["results"][0]["data"]["connectors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "Hooks")
        .unwrap();
    assert_eq!(hooks["url"], "https://hooks.example.test/mcp?...");
    assert_eq!(hooks["url_masked"], true);
    assert_eq!(hooks["needs_url"], true);
}

#[test]
fn a_hidden_address_is_only_made_local_when_the_user_types_it() {
    let fx = three_accounts();
    fx.record(
        A,
        "org-a",
        "newest",
        2,
        json!([connector("u-s", "Hooks", SECRET)]),
    );
    let overview = fx.servers();
    let message = error(servers::plan_make_local(&overview, &make("Hooks")));
    assert!(message.contains("partly hidden"), "{message}");
    assert!(message.contains("--url"), "{message}");
    assert!(fx.calls().is_empty());

    let mut args = make("Hooks");
    args.url = Some(SECRET.to_string());
    let plan = servers::plan_make_local(&overview, &args).unwrap();
    assert!(!plan.command.contains("s3cr3t"), "{}", plan.command);
    assert!(!format!("{:?}", plan.report).contains("s3cr3t"));
    servers::apply(&fx.home.rt, Some(&fx.cli), &plan).unwrap();
    assert_eq!(
        fx.calls(),
        vec![format!(
            "mcp add --transport http --scope user hooks {SECRET}"
        )]
    );
}

#[test]
fn a_failing_claude_is_reported_without_the_typed_address() {
    let fx = three_accounts();
    fx.record(
        A,
        "org-a",
        "newest",
        2,
        json!([connector("u-s", "Hooks", SECRET)]),
    );
    fs::write(fx.data().join("fail"), "").unwrap();
    let mut args = make("Hooks");
    args.url = Some(SECRET.to_string());
    let plan = servers::plan_make_local(&fx.servers(), &args).unwrap();
    let message = error(servers::apply(&fx.home.rt, Some(&fx.cli), &plan));
    assert!(message.contains("claude mcp add failed"), "{message}");
    assert!(message.contains("(hidden)"), "{message}");
    assert!(!message.contains("s3cr3t"), "{message}");
}

#[test]
fn making_a_connector_local_goes_through_claude_and_is_checked() {
    let fx = three_accounts();
    let overview = fx.servers();

    // A dry run shows the plan and who it reaches, and touches nothing.
    let before = fs::read_to_string(&fx.home.rt.layout.config_file).unwrap();
    let mut dry = fx.home.rt.clone();
    dry.dry_run = true;
    let plan = servers::plan_make_local(&overview, &make("plane")).unwrap();
    let report = servers::apply(&dry, None, &plan).unwrap();
    assert_eq!(
        report.applied,
        vec![format!("add Plane as local server plane (http, {PLANE})")]
    );
    assert!(
        report.warnings[0].contains("every account on this machine: Home, Spare, Work")
            && report.warnings[0].contains("3 organizations"),
        "{:?}",
        report.warnings
    );
    assert!(
        report.warnings[1].contains("Work, Home"),
        "{:?}",
        report.warnings
    );
    assert!(fx.calls().is_empty());
    assert_eq!(
        fs::read_to_string(&fx.home.rt.layout.config_file).unwrap(),
        before
    );
    assert_eq!(plan.affected, vec!["Work", "Home", "Spare"]);

    // The real run asks claude, at user scope, and reads the settings back.
    servers::apply(&fx.home.rt, Some(&fx.cli), &plan).unwrap();
    assert_eq!(
        fx.calls(),
        vec![format!(
            "mcp add --transport http --scope user plane {PLANE}"
        )]
    );
    let overview = fx.servers();
    let plane = row(&overview, "Plane");
    assert_eq!(plane.in_claude_code().unwrap().name, "plane");
    assert_eq!(plane.duplicate_in().len(), 2);
    assert!(plane.blocked().unwrap().contains("Already local as plane"));

    // A second time there is nothing to do, and claude is not asked.
    let again = servers::plan_make_local(&overview, &make("Plane")).unwrap();
    assert!(again.nothing);
    let report = servers::apply(&fx.home.rt, Some(&fx.cli), &again).unwrap();
    assert_eq!(report.skipped, vec!["Plane is local already, as plane"]);
    assert_eq!(fx.calls().len(), 1);
}

#[test]
fn a_claude_that_says_done_without_doing_it_is_not_believed() {
    let fx = three_accounts();
    fs::write(fx.data().join("lie"), "").unwrap();
    let plan = servers::plan_make_local(&fx.servers(), &make("Plane")).unwrap();
    let message = error(servers::apply(&fx.home.rt, Some(&fx.cli), &plan));
    assert!(
        message.contains("claude said it was done, but plane is not in"),
        "{message}"
    );
}

#[test]
fn names_and_transports_follow_what_claude_code_accepts() {
    let fx = three_accounts();
    fx.record(
        A,
        "org-a",
        "newest",
        2,
        json!([
            connector("u-1", "Tracker Feed", "https://tracker.example.test/sse"),
            connector("u-2", "Plane", PLANE)
        ]),
    );
    let overview = fx.servers();

    // An address that ends in /sse is added as sse; the flag decides otherwise.
    let plan = servers::plan_make_local(&overview, &make("Tracker Feed")).unwrap();
    assert!(
        plan.command.contains("--transport sse") && plan.local_name == "tracker-feed",
        "{}",
        plan.command
    );
    // A name another local server has is refused, whatever its case.
    let mut args = make("Plane");
    args.name = Some("ITS-A-PLAN".to_string());
    let message = error(servers::plan_make_local(&overview, &args));
    assert!(
        message.contains("exists already") && message.contains("--name"),
        "{message}"
    );

    args.name = Some("Plane Test".to_string());
    assert!(error(servers::plan_make_local(&overview, &args)).contains("letters, digits"));
    args.name = Some("plane_2".to_string());
    args.transport = Some(Transport::Sse);
    let plan = servers::plan_make_local(&overview, &args).unwrap();
    assert_eq!(
        plan.command,
        format!("claude mcp add --transport sse --scope user plane_2 {PLANE}")
    );

    let message = error(servers::plan_make_local(&overview, &make("Claude Docs")));
    assert!(message.contains("cannot be made local"), "{message}");
    assert!(error(servers::plan_make_local(&overview, &make("nope"))).contains("no connector"));
    let mut args = make("Plane");
    args.url = Some("mcp.plane.so".to_string());
    assert!(error(servers::plan_make_local(&overview, &args)).contains("https://"));
}

#[test]
fn removing_a_local_server_goes_through_claude_too() {
    let fx = three_accounts();
    let overview = fx.servers();
    let plan = servers::plan_remove_local(&overview, "its-a-plan").unwrap();
    assert_eq!(plan.command, "claude mcp remove --scope user its-a-plan");

    let mut dry = fx.home.rt.clone();
    dry.dry_run = true;
    servers::apply(&dry, None, &plan).unwrap();
    assert!(fx.calls().is_empty());

    servers::apply(&fx.home.rt, Some(&fx.cli), &plan).unwrap();
    assert_eq!(fx.calls(), vec!["mcp remove --scope user its-a-plan"]);
    assert!(fx.servers().find("its-a-plan").is_err());

    // What the desktop app set up, or what only an account has, is not chatkeep's to remove.
    let overview = three_accounts().servers();
    let message = error(servers::plan_remove_local(&overview, "books"));
    assert!(
        message.contains("desktop app settings") && message.contains("Settings, Developer"),
        "{message}"
    );
    let message = error(servers::plan_remove_local(&overview, "Plane"));
    assert!(
        message.contains("not local") && message.contains("connectors todo"),
        "{message}"
    );
}

/// Work has Engineering from Anthropic's catalog; Home has it too, plus an uploaded Spark
/// whose copy the app cached. Nothing is known about Spare.
fn with_plugins() -> Fixture {
    let fx = three_accounts();
    let engineering = json!({
        "id": "plugin_eng", "name": "engineering", "displayName": "Engineering",
        "marketplaceName": "knowledge-work-plugins", "marketplaceKind": "anthropic_catalog",
        "upstreamRepoUrl": UPSTREAM,
    });
    // A catalog can list a plugin under an id; its own manifest then holds its name.
    let design = json!({
        "id": "plugin_design", "name": "afe29730-8d0c-470c-801a-a52a510c0510",
        "displayName": "Design", "marketplaceName": "plugin-directory",
        "marketplaceKind": "other_catalog", "upstreamRepoUrl": UPSTREAM,
    });
    let nameless = json!({
        "id": "plugin_nameless", "name": "72eeaff8-c485-497c-a74d-f1d213168605",
        "displayName": "Finance", "marketplaceName": "plugin-directory",
        "marketplaceKind": "other_catalog", "upstreamRepoUrl": UPSTREAM,
    });
    fx.account_plugins(
        A,
        "org-a",
        json!([engineering, design, nameless]),
        &[("plugin_eng", "engineering"), ("plugin_design", "design")],
    );
    fx.account_plugins(
        B,
        "org-b",
        json!([engineering, {
            "id": "plugin_spark", "name": "spark", "displayName": "Spark",
            "marketplaceName": "My Uploads", "marketplaceKind": "account_uploads",
        }, {
            "id": "plugin_lost", "name": "lost", "marketplaceName": "My Uploads",
            "marketplaceKind": "account_uploads",
        }]),
        &[("plugin_spark", "spark")],
    );
    let list = fx.app().join("plugin-list").join(B).join("org-b");
    fs::create_dir_all(&list).unwrap();
    fs::write(
        list.join("plugins.json"),
        json!({"plugins": [{"id": "spark@My Uploads", "name": "spark", "enabled": false}]})
            .to_string(),
    )
    .unwrap();
    let skills = fx
        .app()
        .join("local-agent-mode-sessions/skills-plugin/org-b")
        .join(B);
    fs::create_dir_all(&skills).unwrap();
    fs::write(
        skills.join("manifest.json"),
        json!({"skills": [
            {"name": "docs", "creatorType": "anthropic"},
            {"name": "house-style", "creatorType": "user"},
        ]})
        .to_string(),
    )
    .unwrap();
    fs::create_dir_all(fx.data().join("skills/mine")).unwrap();
    fs::write(fx.data().join("skills/mine/SKILL.md"), "x").unwrap();
    fx
}

#[test]
fn the_plugin_overview_reads_the_caches_of_every_account() {
    let fx = with_plugins();
    let overview = fx.plugins();
    let engineering = overview.find("Engineering").unwrap();
    assert_eq!(engineering.key, "engineering@knowledge-work-plugins");
    assert_eq!(engineering.accounts.len(), 2);
    assert!(engineering.missing_in.is_empty());
    assert_eq!(
        engineering.origin(),
        Some(plugins::Origin::Upstream(UPSTREAM.to_string()))
    );

    let spark = overview.find("spark").unwrap();
    assert_eq!(spark.missing_in, vec![format!("{A}/org-a")]);
    assert_eq!(spark.accounts[0].enabled, Some(false));
    assert!(matches!(spark.origin(), Some(plugins::Origin::Cached(_))));
    assert_eq!(spark.kind.as_deref(), Some("account_uploads"));

    // An uploaded plugin without a cached copy has nothing to install from.
    let lost = overview.find("lost").unwrap();
    assert!(lost.blocked().unwrap().contains("no copy on this machine"));
    assert!(
        error(plugins::plan_make_local(
            &fx.home.rt,
            &overview,
            "lost",
            None
        ))
        .contains("cannot be made local")
    );

    // A plugin a catalog lists under an id is installed under the name its manifest gives.
    let design = overview.find("Design").unwrap();
    assert_eq!(design.install_name.as_deref(), Some("design"));
    let plan = plugins::plan_make_local(&fx.home.rt, &overview, "design", None).unwrap();
    assert_eq!(
        plan.commands,
        vec![format!(
            "claude plugin install design --marketplace {UPSTREAM} --scope user"
        )]
    );
    // Without a copy to read the name from, there is nothing safe to ask claude for.
    assert!(
        overview
            .find("Finance")
            .unwrap()
            .blocked()
            .unwrap()
            .contains("called")
    );

    assert_eq!(overview.unknown(), vec![format!("{C}/org-c")]);
    assert_eq!(overview.local_skills, 1);
    assert_eq!(overview.skills[0].member, format!("{B}/org-b"));
    assert_eq!(overview.skills[0].total, 2);
    assert_eq!(overview.skills[0].own, vec!["house-style"]);
    // The skills folder is no account.
    assert!(
        overview
            .people
            .members
            .iter()
            .all(|member| member.account != "skills-plugin")
    );
}

#[test]
fn a_catalog_plugin_is_installed_from_its_marketplace() {
    let fx = with_plugins();
    let plan = plugins::plan_make_local(&fx.home.rt, &fx.plugins(), "engineering", None).unwrap();
    assert_eq!(
        plan.commands,
        vec![format!(
            "claude plugin install engineering --marketplace {UPSTREAM} --scope user"
        )]
    );
    let mut dry = fx.home.rt.clone();
    dry.dry_run = true;
    let report = plugins::apply(&dry, None, &plan).unwrap();
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("every account on this machine"))
    );
    assert!(fx.calls().is_empty());

    plugins::apply(&fx.home.rt, Some(&fx.cli), &plan).unwrap();
    assert_eq!(
        fx.calls(),
        vec![format!(
            "plugin install engineering --marketplace {UPSTREAM} --scope user"
        )]
    );
    let overview = fx.plugins();
    let local = overview.find("engineering").unwrap().local.clone().unwrap();
    assert_eq!(local.id, "engineering@knowledge-work-plugins");
    assert!(
        plugins::plan_make_local(&fx.home.rt, &overview, "engineering", None)
            .unwrap()
            .nothing
    );

    // The marketplace can refuse; the copy the app keeps is the way out, on request.
    fs::write(fx.data().join("fail"), "").unwrap();
    let design = plugins::plan_make_local(&fx.home.rt, &overview, "Design", None).unwrap();
    let message = error(plugins::apply(&fx.home.rt, Some(&fx.cli), &design));
    assert!(message.contains("--from cached"), "{message}");
    fs::remove_file(fx.data().join("fail")).unwrap();
    let cached =
        plugins::plan_make_local(&fx.home.rt, &overview, "Design", Some(PluginFrom::Cached))
            .unwrap();
    assert_eq!(
        cached.origin.as_ref().map(|origin| origin.word()),
        Some("cached")
    );
    assert!(
        cached.commands[0].contains("claude-plugins"),
        "{:?}",
        cached.commands
    );
    let message = error(plugins::plan_make_local(
        &fx.home.rt,
        &overview,
        "spark",
        Some(PluginFrom::Upstream),
    ));
    assert!(message.contains("does not know its address"), "{message}");

    let plan = plugins::plan_remove_local(&fx.home.rt, &overview, "Engineering").unwrap();
    assert_eq!(
        plan.commands,
        vec!["claude plugin uninstall engineering@knowledge-work-plugins --scope user"]
    );
    plugins::apply(&fx.home.rt, Some(&fx.cli), &plan).unwrap();
    assert!(fx.plugins().find("engineering").unwrap().local.is_none());
    assert!(
        error(plugins::plan_remove_local(
            &fx.home.rt,
            &fx.plugins(),
            "engineering"
        ))
        .contains("not installed")
    );
}

#[test]
fn an_uploaded_plugin_is_installed_from_a_copy_chatkeep_keeps() {
    let fx = with_plugins();
    let store = plugins::store_dir(&fx.home.rt.layout);
    let plan = plugins::plan_make_local(&fx.home.rt, &fx.plugins(), "Spark", None).unwrap();
    assert_eq!(
        plan.origin.as_ref().map(|origin| origin.word()),
        Some("cached")
    );

    // A dry run copies nothing.
    let mut dry = fx.home.rt.clone();
    dry.dry_run = true;
    plugins::apply(&dry, None, &plan).unwrap();
    assert!(!store.exists());

    plugins::apply(&fx.home.rt, Some(&fx.cli), &plan).unwrap();
    assert_eq!(
        fx.calls(),
        vec![format!(
            "plugin install spark --marketplace {} --scope user",
            store.display()
        )]
    );
    assert!(store.join("plugins/spark/skills/hello/SKILL.md").is_file());
    let marketplace: Value = serde_json::from_str(
        &fs::read_to_string(store.join(".claude-plugin/marketplace.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(marketplace["name"], "chatkeep-local");
    assert_eq!(
        marketplace["plugins"],
        json!([{"name": "spark", "source": "./plugins/spark", "description": "Mail"}])
    );
    let overview = fx.plugins();
    assert_eq!(
        overview.find("spark").unwrap().local.as_ref().unwrap().id,
        "spark@chatkeep-local"
    );

    // Removing it uninstalls it, lets claude forget the marketplace, and deletes the copy.
    let plan = plugins::plan_remove_local(&fx.home.rt, &overview, "spark@chatkeep-local").unwrap();
    plugins::apply(&fx.home.rt, Some(&fx.cli), &plan).unwrap();
    assert_eq!(
        fx.calls()[1..],
        [
            "plugin uninstall spark@chatkeep-local --scope user".to_string(),
            "plugin marketplace remove chatkeep-local".to_string()
        ]
    );
    assert!(!store.exists());
}

#[test]
fn a_copy_nothing_was_installed_from_does_not_stay_behind() {
    let fx = with_plugins();
    fs::write(fx.data().join("fail"), "").unwrap();
    let plan = plugins::plan_make_local(&fx.home.rt, &fx.plugins(), "spark", None).unwrap();
    let message = error(plugins::apply(&fx.home.rt, Some(&fx.cli), &plan));
    assert!(
        message.contains("claude plugin install failed"),
        "{message}"
    );
    assert!(!plugins::store_dir(&fx.home.rt.layout).exists());
}

#[test]
fn the_to_do_list_says_what_to_change_in_claude_per_account() {
    let fx = with_plugins();
    fx.record(
        A,
        "org-a",
        "newest",
        2,
        json!([
            connector("u-a1", "Plane", PLANE),
            connector("u-s", "Hooks", SECRET),
        ]),
    );
    let servers = fx.servers();
    let plugins = fx.plugins();
    let list = todo::build(&servers.people, Some(&servers), Some(&plugins));
    let of = |label: &str| list.iter().find(|account| account.label == label).unwrap();

    // Work lacks the staff servers and Spark; the link fills in the app's own dialog.
    let work = of("Work");
    assert!(!work.signed_in);
    let staff = work
        .items
        .iter()
        .find(|item| {
            item.name == "Staff MCP" && item.url.as_deref() == Some(&format!("{STAFF}/")[..])
        })
        .unwrap();
    assert_eq!((staff.action, staff.kind), (Action::Add, Kind::Connector));
    assert_eq!(
        staff.web_url,
        "https://claude.ai/customize/connectors?modal=add-custom-connector&connectorName=Staff%20MCP&connectorUrl=https%3A%2F%2Fstaff-mcp.example.test%2Fmcp%2F"
    );
    assert_eq!(staff.app_url, "claude://claude.ai/customize/connectors");
    assert!(staff.reason.contains("Home"), "{}", staff.reason);
    let spark = work.items.iter().find(|item| item.name == "Spark").unwrap();
    assert_eq!(spark.kind, Kind::Plugin);
    assert_eq!((spark.action, spark.name.as_str()), (Action::Add, "Spark"));
    assert!(spark.steps.contains("Upload plugin"), "{}", spark.steps);
    assert_eq!(spark.web_url, "https://claude.ai/customize/plugins");

    // Home lacks the connector with a hidden address: no link carries it.
    let home = of("Home");
    assert!(home.signed_in);
    let hooks = home.items.iter().find(|item| item.name == "Hooks").unwrap();
    assert!(hooks.url_masked);
    assert_eq!(hooks.web_url, "https://claude.ai/customize/connectors");
    assert!(!format!("{hooks:?}").contains("s3cr3t"));
    // Anthropic's own connector is never something to add.
    assert!(
        list.iter()
            .all(|account| account.items.iter().all(|item| item.name != "Claude Docs"))
    );
    // Nothing is known about Spare, so nothing is asked of it.
    assert!(of("Spare").items.is_empty());

    // Once Plane is local, the accounts that have it are told they can drop their own.
    let plan = servers::plan_make_local(&servers, &make("Plane")).unwrap();
    servers::apply(&fx.home.rt, Some(&fx.cli), &plan).unwrap();
    let servers = fx.servers();
    let list = todo::build(&servers.people, Some(&servers), None);
    let home = list.iter().find(|account| account.label == "Home").unwrap();
    let drop = home
        .items
        .iter()
        .find(|item| item.action == Action::Remove)
        .unwrap();
    assert_eq!(drop.name, "Plane");
    assert_eq!(
        drop.web_url,
        "https://claude.ai/customize/connectors?connector=u-b1"
    );
    assert!(
        drop.reason.contains("twice") && drop.reason.contains("Chat and Cowork"),
        "{}",
        drop.reason
    );
}

#[test]
fn the_commands_ask_before_they_write() {
    let mut fx = three_accounts();
    fx.home.rt.yes = false;
    // Without a terminal and without -y, a write stops before claude is asked.
    let message = error(fx.run(&["claude", "connectors", "make-local", "Plane"]));
    assert!(message.contains("-y"), "{message}");
    assert!(fx.calls().is_empty());

    fx.run(&["claude", "connectors", "make-local", "Plane", "-n"])
        .unwrap();
    assert!(fx.calls().is_empty());

    fx.run(&[
        "claude",
        "connectors",
        "make-local",
        "Plane",
        "--name",
        "plane-work",
        "-y",
    ])
    .unwrap();
    assert_eq!(
        fx.calls(),
        vec![format!(
            "mcp add --transport http --scope user plane-work {PLANE}"
        )]
    );
    fx.run(&["claude", "connectors", "remove-local", "plane-work", "-y"])
        .unwrap();
    assert_eq!(fx.calls()[1], "mcp remove --scope user plane-work");

    // Reads need neither flag; a bare `connectors` is the overview.
    for args in [
        &["claude", "connectors"][..],
        &["claude", "connectors", "list"],
        &["claude", "connectors", "todo", "--account", "work"],
        &["claude", "plugins"],
        &["claude", "plugins", "todo"],
    ] {
        fx.run(args).unwrap();
    }
    assert!(
        error(fx.run(&["claude", "connectors", "todo", "--account", "zzzz"]))
            .contains("no account zzzz")
    );

    // The history keeps the command, never an address the user typed.
    let mut args = vec![
        "claude",
        "connectors",
        "make-local",
        "Plane",
        "--url",
        SECRET,
        "-y",
    ];
    fx.run(&args).unwrap();
    args.clear();
    let history = fs::read_to_string(fx.home.rt.layout.history_file()).unwrap();
    assert!(
        history.contains("\"claude connectors\"") && history.contains("make-local"),
        "{history}"
    );
    assert!(!history.contains("s3cr3t"), "{history}");
}

#[test]
fn every_command_answers_in_json() {
    let fx = with_plugins();
    let data = |args: &[&str]| {
        let (body, code) = fx.json(args);
        assert_eq!(code, 0, "{body:#}");
        assert_eq!(body["ok"], true);
        assert_eq!(body["results"][0]["tool"], "claude");
        (
            body["command"].as_str().unwrap().to_string(),
            body["dry_run"].clone(),
            body["results"][0]["data"].clone(),
        )
    };

    let (command, _, list) = data(&["claude", "connectors", "--json"]);
    assert_eq!(command, "claude connectors ls");
    assert_eq!(
        list["accounts"][0],
        json!({
            "account": A, "organization": "org-a", "member": format!("{A}/org-a"),
            "label": "Work", "name": "Work", "email": null, "signed_in": false,
            "known": true, "seen_at": list["accounts"][0]["seen_at"],
        })
    );
    assert!(
        list["accounts"][0]["seen_at"]
            .as_str()
            .unwrap()
            .ends_with('Z')
    );
    assert_eq!(list["accounts"][2]["known"], false);
    assert_eq!(list["accounts"][2]["seen_at"], Value::Null);
    assert!(list["claude_command"].as_str().unwrap().ends_with("claude"));
    let plane = list["connectors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "Plane")
        .unwrap();
    assert_eq!(
        *plane,
        json!({
            "key": PLANE, "name": "Plane", "url": PLANE, "url_masked": false, "built_in": false,
            "accounts": [
                {"member": format!("{A}/org-a"), "name": "Plane", "uuid": "u-a1"},
                {"member": format!("{B}/org-b"), "name": "Plane", "uuid": "u-b1"},
            ],
            "missing_in": [], "duplicate_in": [], "local": [],
            "suggested_name": "plane", "can_make_local": true, "make_local_blocked": null,
            "needs_url": false, "can_remove_local": false,
            "remove_local_blocked": "Not local on this machine.",
        })
    );
    let local = list["connectors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "its-a-plan")
        .unwrap();
    assert_eq!(
        local["local"],
        json!([{"name": "its-a-plan", "source": "claude_code", "transport": "http", "removable": true}])
    );
    assert_eq!(local["can_remove_local"], true);
    assert_eq!(local["make_local_blocked"], "Already local as its-a-plan.");

    let (command, _, list) = data(&["claude", "plugins", "ls", "--json"]);
    assert_eq!(command, "claude plugins ls");
    let spark = list["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "spark")
        .unwrap();
    assert_eq!(
        *spark,
        json!({
            "key": "spark@My Uploads", "name": "spark", "install_name": "spark", "title": "Spark",
            "marketplace": "My Uploads", "kind": "account_uploads", "upstream_url": null,
            "accounts": [{"member": format!("{B}/org-b"), "enabled": false, "cached": true}],
            "missing_in": [format!("{A}/org-a")], "local": null, "sources": ["cached"],
            "can_make_local": true, "make_local_blocked": null,
            "can_remove_local": false, "remove_local_blocked": "Not installed on this machine.",
        })
    );
    assert_eq!(
        list["skills"],
        json!({"local": 1, "accounts": [{"member": format!("{B}/org-b"), "total": 2, "own": ["house-style"]}]})
    );

    let (command, _, list) = data(&["claude", "plugins", "todo", "--account", "Work", "--json"]);
    assert_eq!(command, "claude plugins todo");
    assert_eq!(list["unknown_accounts"], json!([format!("{C}/org-c")]));
    assert_eq!(list["accounts"].as_array().unwrap().len(), 1);
    let items = list["accounts"][0]["items"].as_array().unwrap();
    assert_eq!(
        *items.iter().find(|item| item["name"] == "Spark").unwrap(),
        json!({
            "action": "add", "kind": "plugin", "name": "Spark", "url": null, "url_masked": false,
            "reason": "These accounts have it: Home.",
            "steps": "Customize, Plugins, Add plugin, Upload plugin. Upload the same file of Spark the other account got.",
            "web_url": "https://claude.ai/customize/plugins",
            "app_url": "claude://claude.ai/customize/plugins",
        })
    );

    // A write needs -n or -y, and its name.
    let (body, code) = fx.json(&["claude", "connectors", "make-local", "Plane", "--json"]);
    assert_eq!(
        (code, body["error"]["kind"].as_str()),
        (1, Some("needs_confirmation"))
    );
    let (body, _) = fx.json(&["claude", "plugins", "remove-local", "-y", "--json"]);
    assert_eq!(body["error"]["kind"], "missing_argument");
    let (body, _) = fx.json(&["claude", "connectors", "make-local", "-n", "--json"]);
    assert_eq!(body["error"]["kind"], "missing_argument");

    let (command, dry_run, plan) = data(&[
        "claude",
        "connectors",
        "make-local",
        "Plane",
        "-n",
        "--json",
    ]);
    assert_eq!(
        (command.as_str(), dry_run),
        ("claude connectors make-local", json!(true))
    );
    assert_eq!(plan["title"], "Make connector local");
    assert_eq!(plan["local_name"], "plane");
    assert_eq!(
        plan["command"],
        format!("claude mcp add --transport http --scope user plane {PLANE}")
    );
    assert_eq!(plan["affected_accounts"], json!(["Work", "Home", "Spare"]));
    assert!(plan["next_step"].as_str().unwrap().contains("/mcp"));
    assert_eq!(plan["warnings"].as_array().unwrap().len(), 2);
    assert!(fx.calls().is_empty());

    let (_, dry_run, done) = data(&[
        "claude",
        "plugins",
        "make-local",
        "engineering",
        "-y",
        "--json",
    ]);
    assert_eq!(dry_run, json!(false));
    assert_eq!(done["plugin"], "engineering");
    assert_eq!(done["source"], "upstream");
    assert_eq!(
        done["commands"],
        json!([format!(
            "claude plugin install engineering --marketplace {UPSTREAM} --scope user"
        )])
    );
    assert_eq!(fx.calls().len(), 1);
    let (_, _, done) = data(&[
        "claude",
        "plugins",
        "make-local",
        "Design",
        "--from",
        "cached",
        "-n",
        "--json",
    ]);
    assert_eq!(done["source"], "cached");
    let (_, _, done) = data(&[
        "claude",
        "plugins",
        "remove-local",
        "engineering",
        "-y",
        "--json",
    ]);
    assert_eq!(done["title"], "Remove local plugin");
    let (_, _, done) = data(&[
        "claude",
        "connectors",
        "remove-local",
        "its-a-plan",
        "-n",
        "--json",
    ]);
    assert_eq!(done["command"], "claude mcp remove --scope user its-a-plan");
    assert_eq!(done["next_step"], Value::Null);
}
