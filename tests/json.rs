//! `--json`: every command answers with one JSON document, on fake Cursor and Claude Code homes.

mod common;

use std::fs;
use std::path::Path;
use std::sync::Arc;

use chatkeep::cli::Tools;
use chatkeep::cursor::uri::normalize_path;
use chatkeep::engine::index::{Config, Spawner};
use chatkeep::json;
use clap::Parser;
use serde_json::{Value, json};

use common::claude_home;
use common::*;

fn respond(tools: &Tools, args: &[&str]) -> (Value, i32) {
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let response = json::respond(&args, || Ok(tools.clone()));
    // What the binary prints is exactly this document, so it must survive a round trip.
    let text = response.body.to_string();
    let parsed: Value = serde_json::from_str(&text).unwrap();
    (parsed, response.code)
}

fn ok(tools: &Tools, args: &[&str]) -> Value {
    let (body, code) = respond(tools, args);
    assert_eq!(code, 0, "{body:#}");
    assert_eq!(body["ok"], true, "{body:#}");
    body
}

fn failed(tools: &Tools, args: &[&str]) -> (Value, i32) {
    let (body, code) = respond(tools, args);
    assert_ne!(code, 0, "{body:#}");
    assert_eq!(body["ok"], false, "{body:#}");
    (body, code)
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// A folder as Cursor writes it, which on Windows means a lowercase drive letter.
fn cursor_text(path: &Path) -> String {
    text(&normalize_path(path))
}

fn cursor_only(home: &Home, running: bool) -> Tools {
    Tools::new(Some(runtime(&home.layout, running, false)), None)
}

/// Two folder workspaces: `app` with chats A and B, `gone` (deleted folder) with chat C.
fn two_workspaces(home: &Home) -> (std::path::PathBuf, std::path::PathBuf) {
    let app = home.root.join("app");
    let gone = home.root.join("gone");
    fs::create_dir_all(&app).unwrap();
    write_folder_workspace(&home.layout, "hash-app", &app);
    write_folder_workspace(&home.layout, "hash-gone", &gone);
    chat(
        &home.layout,
        A,
        "hash-app",
        &folder_identity("hash-app", &app),
    );
    chat(
        &home.layout,
        B,
        "hash-app",
        &folder_identity("hash-app", &app),
    );
    chat(
        &home.layout,
        C,
        "hash-gone",
        &folder_identity("hash-gone", &gone),
    );
    (app, gone)
}

#[test]
fn ls_lists_every_workspace_with_its_fields() {
    let home = cursor_home();
    let (app, gone) = two_workspaces(&home);
    let body = ok(&cursor_only(&home, false), &["ls", "--json"]);
    assert_eq!(body["command"], "ls");
    assert_eq!(body["dry_run"], false);
    let results = body["results"].as_array().unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["tool"], "cursor");
    let data = &results[0]["data"];
    assert_eq!(data["index_as_of"], Value::Null);
    let projects = data["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 2);
    // Missing destinations come first, as in the table.
    assert_eq!(projects[0]["id"], "hash-gone");
    assert_eq!(projects[0]["destination"], "missing");
    assert_eq!(projects[0]["destination_missing"], true);
    assert_eq!(projects[0]["path"], cursor_text(&gone));
    let row = &projects[1];
    assert_eq!(row["tool"], "cursor");
    assert_eq!(row["id"], "hash-app");
    assert_eq!(row["kind"], "folder");
    assert_eq!(row["path"], cursor_text(&app));
    assert_eq!(row["uri"], uri(&app));
    assert_eq!(row["install"], "default");
    assert_eq!(row["profile_label"], "default");
    assert_eq!(row["chats"], 2);
    assert_eq!(row["subagents"], 0);
    assert_eq!(row["archived"], 0);
    assert!(row["size_bytes"].is_u64());
    assert_eq!(row["destination"], "present");
    assert_eq!(row["last_active"], "2023-11-14T22:15:00Z");
    assert!(
        Path::new(row["storage_dir"].as_str().unwrap()).is_absolute(),
        "{row}"
    );
}

/// A background refresh that never starts: the test reads what the index holds.
struct NoRefresh;

impl Spawner for NoRefresh {
    fn spawn(&self, _home: &Path) -> anyhow::Result<()> {
        Ok(())
    }
}

/// When each project of `ls --json` was last active, by id.
fn last_active(body: &Value) -> Vec<(String, Value)> {
    body["results"][0]["data"]["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["id"].as_str().unwrap().to_string(),
                row["last_active"].clone(),
            )
        })
        .collect()
}

#[test]
fn ls_from_the_index_knows_when_each_workspace_was_last_active() {
    let home = cursor_home();
    let (app, _) = two_workspaces(&home);
    let mut rt = runtime(&home.layout, false, false);
    rt.index = Some(Config::new(Arc::new(NoRefresh)));
    let tools = Tools::new(Some(rt), None);
    let expected = vec![
        ("hash-gone".to_string(), json!("2023-11-14T22:15:00Z")),
        ("hash-app".to_string(), json!("2023-11-14T22:15:00Z")),
    ];
    // The first run builds the index, the second reads from it.
    assert_eq!(last_active(&ok(&tools, &["ls", "--json"])), expected);
    let body = ok(&tools, &["ls", "--json"]);
    assert!(
        body["results"][0]["data"]["index_as_of"].is_string(),
        "{body}"
    );
    assert_eq!(last_active(&body), expected);

    // A chat that changes shows after the index is refreshed (in the background, or here by
    // --fresh), and the refreshed index then has it too.
    global(&home.layout)
        .execute(
            "UPDATE composerHeaders SET lastUpdatedAt = 1800000000000 WHERE composerId = ?1",
            [B],
        )
        .unwrap();
    let changed = vec![
        ("hash-gone".to_string(), json!("2023-11-14T22:15:00Z")),
        ("hash-app".to_string(), json!("2027-01-15T08:00:00Z")),
    ];
    let body = ok(&tools, &["ls", "--fresh", "--json"]);
    assert_eq!(body["results"][0]["data"]["index_as_of"], Value::Null);
    assert_eq!(last_active(&body), changed);
    let body = ok(&tools, &["ls", "--json"]);
    assert!(
        body["results"][0]["data"]["index_as_of"].is_string(),
        "{body}"
    );
    assert_eq!(last_active(&body), changed);
    let body = ok(&tools, &["ls", "--json", &text(&app)]);
    let detail = &body["results"][0]["data"]["details"][0];
    assert_eq!(detail["project"]["last_active"], "2027-01-15T08:00:00Z");
    assert_eq!(detail["last_active"], "2027-01-15T08:00:00Z");

    // A chat Cursor recorded no update for counts from when it was created.
    global(&home.layout)
        .execute(
            "UPDATE composerHeaders SET lastUpdatedAt = NULL WHERE composerId = ?1",
            [C],
        )
        .unwrap();
    let body = ok(&tools, &["ls", "--fresh", "--json"]);
    assert_eq!(
        last_active(&body)[0],
        ("hash-gone".to_string(), json!("2023-11-14T22:13:20Z"))
    );
}

#[test]
fn ls_of_one_workspace_lists_its_chats() {
    let home = cursor_home();
    let (app, _) = two_workspaces(&home);
    let body = ok(&cursor_only(&home, false), &["ls", &text(&app), "--json"]);
    let details = body["results"][0]["data"]["details"].as_array().unwrap();
    assert_eq!(details.len(), 1);
    let detail = &details[0];
    assert_eq!(detail["project"]["id"], "hash-app");
    assert_eq!(detail["project"]["chats"], 2);
    assert_eq!(detail["last_active"], "2023-11-14T22:15:00Z");
    let chats = detail["chats"].as_array().unwrap();
    let mut ids: Vec<&str> = chats
        .iter()
        .map(|chat| chat["id"].as_str().unwrap())
        .collect();
    ids.sort();
    assert_eq!(ids, [A, B]);
    let first = &chats[0];
    assert_eq!(first["created_at"], "2023-11-14T22:13:20Z");
    assert_eq!(first["updated_at"], "2023-11-14T22:15:00Z");
    assert_eq!(first["archived"], false);
    assert_eq!(first["subagent"], false);
    assert_eq!(first["tokens"]["input"], 0);
}

#[test]
fn stats_returns_the_counts() {
    let home = cursor_home();
    two_workspaces(&home);
    let body = ok(&cursor_only(&home, false), &["stats", "--json"]);
    let data = &body["results"][0]["data"];
    assert_eq!(data["installations"], 1);
    assert_eq!(data["workspaces"], 2);
    assert_eq!(data["chats"], 3);
    assert_eq!(
        data["by_kind"],
        json!([{"kind": "folder", "workspaces": 2}])
    );
    assert_eq!(data["per_month"], json!([{"month": "2023-11", "chats": 3}]));
    assert_eq!(data["usage"]["conversations"], 3);
    assert_eq!(data["profiles"][0]["root"], text(&home.layout.cursor_root));
    assert!(data["global_db_bytes"].is_u64());
}

#[test]
fn history_returns_each_logged_command() {
    let home = cursor_home();
    let log = home.layout.history_file();
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    fs::write(
        &log,
        concat!(
            r#"{"at":"2026-09-24T12:00:00+02:00","command":"mv","args":["/a","/b"],"outcome":"ok","duration_ms":12}"#,
            "\n",
            "not json\n",
        ),
    )
    .unwrap();
    let body = ok(&cursor_only(&home, false), &["history", "--json"]);
    let data = &body["results"][0];
    assert_eq!(data["tool"], Value::Null);
    assert_eq!(data["data"]["unreadable"], 1);
    assert_eq!(
        data["data"]["entries"],
        json!([{
            "at": "2026-09-24T10:00:00Z",
            "command": "mv",
            "args": ["/a", "/b"],
            "outcome": "ok",
            "duration_ms": 12,
        }])
    );
}

#[test]
fn mv_dry_run_returns_the_plan_and_changes_nothing() {
    let home = cursor_home();
    let (app, _) = two_workspaces(&home);
    let dest = home.root.join("moved");
    fs::create_dir_all(&dest).unwrap();
    let before = snapshot(&home);
    let body = ok(
        &cursor_only(&home, false),
        &["mv", "-n", "--json", &text(&app), &text(&dest)],
    );
    assert_eq!(body["command"], "mv");
    assert_eq!(body["dry_run"], true);
    let data = &body["results"][0]["data"];
    assert_eq!(data["title"], "Move");
    assert!(!data["applied"].as_array().unwrap().is_empty(), "{data}");
    assert!(data["warnings"].is_array());
    assert!(data["skipped"].is_array());
    assert!(data["rewritten_keys"].is_array());
    assert_same(&before, &snapshot(&home), "a dry run");
}

#[test]
fn a_write_needs_yes_or_dry_run() {
    let home = cursor_home();
    let (app, _) = two_workspaces(&home);
    let before = snapshot(&home);
    let (body, code) = failed(
        &cursor_only(&home, false),
        &["mv", "--json", &text(&app), "/elsewhere"],
    );
    assert_eq!(code, 1);
    assert_eq!(body["command"], "mv");
    assert_eq!(body["error"]["kind"], "needs_confirmation");
    assert_same(&before, &snapshot(&home), "a refused run");
}

#[test]
fn a_missing_argument_is_named_instead_of_asked() {
    let home = cursor_home();
    let (body, _) = failed(&cursor_only(&home, false), &["mv", "--json"]);
    assert_eq!(body["error"]["kind"], "missing_argument");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("FROM and TO"),
        "{body}"
    );
    let (body, _) = failed(&cursor_only(&home, false), &["queue", "rm", "--json"]);
    assert_eq!(body["error"]["kind"], "missing_argument");
}

#[test]
fn parse_errors_and_terminal_only_commands_answer_in_json() {
    let home = cursor_home();
    let tools = cursor_only(&home, false);
    let (body, code) = failed(&tools, &["--json", "mv", "--bogus"]);
    assert_eq!(code, 2);
    assert_eq!(body["command"], Value::Null);
    assert_eq!(body["error"]["kind"], "usage");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--bogus")
    );
    for args in [
        &["update", "--json"][..],
        &["claude", "sync", "watch", "--json"],
        &["--json", "mv", "-h"],
    ] {
        let (body, _) = failed(&tools, args);
        assert_eq!(body["error"]["kind"], "unsupported_in_json", "{args:?}");
    }
    let body = ok(&tools, &["--json", "--version"]);
    assert_eq!(
        body["results"][0]["data"]["version"],
        env!("CARGO_PKG_VERSION")
    );
}

#[test]
fn an_open_cursor_answers_with_the_arguments_to_queue() {
    let home = cursor_home();
    let (app, _) = two_workspaces(&home);
    let dest = home.root.join("moved");
    fs::create_dir_all(&dest).unwrap();
    let (body, code) = failed(
        &cursor_only(&home, true),
        &["mv", "-y", "--json", &text(&app), &text(&dest)],
    );
    assert_eq!(code, 75);
    assert_eq!(body["error"]["kind"], "tool_running");
    assert_eq!(
        body["error"]["queue_args"],
        json!(["mv", "-y", text(&app), text(&dest)])
    );
}

#[test]
fn queue_add_stores_the_entry_and_list_shows_it() {
    let home = cursor_home();
    let (app, _) = two_workspaces(&home);
    let dest = home.root.join("moved");
    fs::create_dir_all(&dest).unwrap();
    let tools = cursor_only(&home, true);
    let body = ok(
        &tools,
        &[
            "--json",
            "queue",
            "add",
            "--",
            "mv",
            "-y",
            &text(&app),
            &text(&dest),
        ],
    );
    assert_eq!(body["command"], "queue add");
    let entry = &body["results"][0]["data"]["entry"];
    assert_eq!(entry["position"], 1);
    assert_eq!(entry["status"], "pending");
    assert_eq!(entry["argv"], json!(["mv", "-y", text(&app), text(&dest)]));
    assert_eq!(entry["tool"], Value::Null);
    assert!(entry["created_at"].as_str().unwrap().ends_with('Z'));
    let id = entry["id"].as_str().unwrap().to_string();

    let body = ok(&tools, &["queue", "list", "--json"]);
    let entries = body["results"][0]["data"]["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["id"], id.as_str());
    assert_eq!(entries[0]["interrupted"], false);

    let body = ok(&tools, &["queue", "rm", "-n", "--json", &id]);
    assert_eq!(body["dry_run"], true);
    assert_eq!(body["results"][0]["data"]["title"], "Queue remove");
    let body = ok(&tools, &["queue", "list", "--json"]);
    assert_eq!(
        body["results"][0]["data"]["entries"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

/// Workspace `source-hash` with chat A that touched `api`, B that touched `web`, and C that
/// touched neither.
fn monorepo(home: &Home) -> (std::path::PathBuf, std::path::PathBuf) {
    let source = home.root.join("source");
    let api = home.root.join("api");
    let web = home.root.join("web");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(api.join("src")).unwrap();
    fs::create_dir_all(web.join("src")).unwrap();
    write_folder_workspace(&home.layout, "source-hash", &source);
    let identity = folder_identity("source-hash", &source);
    let api_file = native(&api, "src/main.rs");
    fs::write(&api_file, "fn main() {}\n").unwrap();
    let web_file = native(&web, "src/new.ts");
    for id in [A, B, C] {
        insert_header(
            &home.layout,
            id,
            "source-hash",
            false,
            &json!({"name": id, "workspaceIdentifier": identity}),
        );
    }
    kv_text(
        &home.layout,
        &format!("ofsContent:{A}:{}", uri(&api_file)),
        "body",
    );
    kv_text(
        &home.layout,
        &format!("composerData:{B}"),
        &json!({"workspaceIdentifier": identity, "newlyCreatedFiles": [web_file.display().to_string()]})
            .to_string(),
    );
    for id in [A, C] {
        kv_text(
            &home.layout,
            &format!("composerData:{id}"),
            &json!({"workspaceIdentifier": identity}).to_string(),
        );
    }
    (api, web)
}

fn split_chats(body: &Value) -> Vec<(String, Vec<String>, Vec<String>)> {
    body["results"][0]["data"]["chats"]
        .as_array()
        .unwrap()
        .iter()
        .map(|chat| {
            let paths = |key: &str| -> Vec<String> {
                chat[key]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|path| path.as_str().unwrap().to_string())
                    .collect()
            };
            (
                chat["id"].as_str().unwrap().to_string(),
                paths("suggested"),
                paths("targets"),
            )
        })
        .collect()
}

#[test]
fn split_dry_run_shows_the_suggestion_and_assign_changes_it() {
    let home = cursor_home();
    let (api, web) = monorepo(&home);
    let tools = cursor_only(&home, false);
    let (api, web) = (cursor_text(&api), cursor_text(&web));
    let before = snapshot(&home);

    let body = ok(
        &tools,
        &["split", "-n", "--json", "source-hash", &api, &web],
    );
    assert_eq!(body["command"], "split");
    assert_eq!(
        split_chats(&body),
        [
            (A.to_string(), vec![api.clone()], vec![api.clone()]),
            (B.to_string(), vec![web.clone()], vec![web.clone()]),
            (C.to_string(), vec![], vec![]),
        ]
    );
    let warnings = body["results"][0]["data"]["warnings"].as_array().unwrap();
    assert!(
        warnings[0].as_str().unwrap().contains("--assign"),
        "{warnings:?}"
    );

    let assign_c = format!("{C}={web}");
    let assign_a = format!("{A}=");
    let body = ok(
        &tools,
        &[
            "split",
            "-n",
            "--json",
            "source-hash",
            &api,
            &web,
            "--assign",
            &assign_c,
            "--assign",
            &assign_a,
        ],
    );
    assert_eq!(
        split_chats(&body),
        [
            (A.to_string(), vec![api.clone()], vec![]),
            (B.to_string(), vec![web.clone()], vec![web.clone()]),
            (C.to_string(), vec![], vec![web.clone()]),
        ]
    );
    assert!(
        body["results"][0]["data"]["warnings"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_same(&before, &snapshot(&home), "split dry runs");

    // A real run cannot leave a chat without a target.
    let (body, _) = failed(
        &tools,
        &["split", "-y", "--json", "source-hash", &api, &web],
    );
    assert_eq!(body["error"]["kind"], "missing_argument");
    let (body, _) = failed(
        &tools,
        &[
            "split",
            "-n",
            "--json",
            "source-hash",
            &api,
            &web,
            "--assign",
            &format!("{C}=/not/a/target"),
        ],
    );
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not one of the split targets")
    );
}

const ACCOUNT_A: &str = "aaaaaaaa-1111-4111-8111-111111111111";
const ACCOUNT_B: &str = "bbbbbbbb-2222-4222-8222-222222222222";

/// Accounts A and B of the desktop app, each listing the one chat, B signed in, both in
/// profile `work`.
fn two_accounts(home: &claude_home::Home) {
    let app = home.folder("app");
    home.session(&app, claude_home::SESSION);
    home.desktop_entry(ACCOUNT_A, "org-a", "one", claude_home::SESSION, &app);
    home.desktop_entry(ACCOUNT_B, "org-b", "two", claude_home::SESSION, &app);
    home.signed_in(ACCOUNT_B);
    chatkeep::claude::sync::set_profile(
        &home.rt,
        "work",
        &["aaaa".to_string(), "bbbb".to_string()],
    )
    .unwrap();
}

#[test]
fn claude_accounts_and_sync_profiles_are_listed() {
    let home = claude_home::Home::new();
    two_accounts(&home);
    let tools = Tools::new(None, Some(home.rt.clone()));

    let body = ok(&tools, &["claude", "accounts", "ls", "--json"]);
    assert_eq!(body["command"], "claude accounts ls");
    assert_eq!(body["results"][0]["tool"], "claude");
    let accounts = body["results"][0]["data"]["accounts"].as_array().unwrap();
    assert_eq!(accounts.len(), 2);
    let b = accounts
        .iter()
        .find(|account| account["account"] == ACCOUNT_B)
        .unwrap();
    assert_eq!(b["organization"], "org-b");
    assert_eq!(b["member"], format!("{ACCOUNT_B}/org-b"));
    assert_eq!(b["chats"], 1);
    assert_eq!(b["on_disk"], 1);
    assert_eq!(b["signed_in"], true);
    assert_eq!(b["label"], "bbbbbbbb");

    let body = ok(&tools, &["claude", "sync", "profiles", "--json"]);
    let profiles = body["results"][0]["data"]["profiles"].as_array().unwrap();
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0]["name"], "work");
    let members: Vec<&str> = profiles[0]["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|member| member["member"].as_str().unwrap())
        .collect();
    assert_eq!(
        members,
        [format!("{ACCOUNT_A}/org-a"), format!("{ACCOUNT_B}/org-b")]
    );
    assert!(body["results"][0]["data"]["auto"]["state"].is_string());

    let body = ok(&tools, &["claude", "sync", "log", "--last", "5", "--json"]);
    assert!(body["results"][0]["data"]["entries"].is_array());
}

/// The `app` part of `claude accounts ls`, as the given home is now.
fn app_of(home: &claude_home::Home) -> Value {
    let tools = Tools::new(None, Some(home.rt.clone()));
    let body = ok(&tools, &["claude", "accounts", "ls", "--json"]);
    body["results"][0]["data"]["app"].clone()
}

#[test]
fn claude_accounts_ls_says_the_app_is_quit() {
    let home = claude_home::Home::new();
    two_accounts(&home);
    let app = app_of(&home);
    assert_eq!(app["running"], false);
    assert!(app["open"].is_null());
    // Nothing is open while the app is quit: that is known.
    assert_eq!(app["open_known"], true);
}

#[test]
fn claude_accounts_ls_names_the_list_the_app_has_open() {
    let mut home = claude_home::Home::new();
    two_accounts(&home);
    home.app_open_with(ACCOUNT_B, "org-b");
    let app = app_of(&home);
    assert_eq!(app["running"], true);
    assert_eq!(app["open"], format!("{ACCOUNT_B}/org-b"));
    assert_eq!(app["open_known"], true);
}

#[test]
fn claude_accounts_ls_says_when_the_open_list_is_not_known() {
    // The app runs, but its log does not say which organization it loaded.
    let mut home = claude_home::Home::new();
    two_accounts(&home);
    home.app_started(7, ACCOUNT_B, claude_home::APP_START);
    home.app_log("main.log", &[claude_home::Home::earlier_run()]);
    let app = app_of(&home);
    assert_eq!(app["running"], true);
    assert!(app["open"].is_null());
    assert_eq!(app["open_known"], false);

    // A log in another account than the settings name is not believed either.
    let mut home = claude_home::Home::new();
    two_accounts(&home);
    home.app_started(7, ACCOUNT_B, claude_home::APP_START);
    let mut lines = vec![claude_home::Home::earlier_run()];
    lines.extend(
        home.load_lines(ACCOUNT_A, "org-a")
            .into_iter()
            .map(|line| (claude_home::APP_START + 1, line)),
    );
    home.app_log("main.log", &lines);
    let app = app_of(&home);
    assert_eq!(app["running"], true);
    assert!(app["open"].is_null());
    assert_eq!(app["open_known"], false);

    // A note about the start of another process: the log may be of an earlier run.
    let mut home = claude_home::Home::new();
    two_accounts(&home);
    home.app_open_with(ACCOUNT_B, "org-b");
    home.running(vec![claude_home::process(8, claude_home::DESKTOP_APP)]);
    let app = app_of(&home);
    assert_eq!(app["running"], true);
    assert_eq!(app["open_known"], false);
}

/// A process table that cannot be read, as on a platform chatkeep cannot list processes on.
struct NoProcessTable;

impl chatkeep::cursor::process::ProcessSource for NoProcessTable {
    fn processes(&self) -> anyhow::Result<Vec<chatkeep::cursor::process::ProcessInfo>> {
        anyhow::bail!("the process table is incomplete")
    }
}

#[test]
fn claude_accounts_ls_lists_the_accounts_when_the_processes_cannot_be_read() {
    let mut home = claude_home::Home::new();
    two_accounts(&home);
    home.rt.processes = Arc::new(NoProcessTable);
    let tools = Tools::new(None, Some(home.rt.clone()));
    let body = ok(&tools, &["claude", "accounts", "ls", "--json"]);
    let data = &body["results"][0]["data"];
    assert_eq!(data["accounts"].as_array().unwrap().len(), 2, "{data:#}");
    // Whether the app runs, and what it has open, is not known.
    assert!(data["app"]["running"].is_null(), "{data:#}");
    assert!(data["app"]["open"].is_null(), "{data:#}");
    assert_eq!(data["app"]["open_known"], false);
    assert_eq!(data["app"]["error"], "the process table is incomplete");

    // The sync itself still refuses to run without knowing.
    let (body, _) = failed(&tools, &["claude", "sync", "--json", "-y"]);
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("the process table is incomplete"),
        "{body:#}"
    );
}

#[test]
fn claude_accounts_ls_has_no_error_when_the_processes_can_be_read() {
    let home = claude_home::Home::new();
    two_accounts(&home);
    let app = app_of(&home);
    assert!(app.as_object().unwrap().contains_key("error"), "{app:#}");
    assert!(app["error"].is_null());
}

#[test]
fn claude_sync_pending_and_decide_answer_in_json() {
    let home = claude_home::Home::new();
    two_accounts(&home);
    let tools = Tools::new(None, Some(home.rt.clone()));
    ok(&tools, &["claude", "sync", "--json", "-y"]);
    let body = ok(&tools, &["claude", "sync", "pending", "--json"]);
    assert_eq!(body["command"], "claude sync pending");
    let profiles = body["results"][0]["data"]["profiles"].as_array().unwrap();
    assert_eq!(profiles[0]["name"], "work");
    assert_eq!(profiles[0]["chats"].as_array().unwrap().len(), 0);

    // A deletes the chat: it waits, and says where it went and where it still is.
    let a_dir = home
        .rt
        .layout
        .desktop_sessions_dir()
        .unwrap()
        .join(ACCOUNT_A)
        .join("org-a");
    for item in std::fs::read_dir(&a_dir).unwrap().flatten() {
        std::fs::remove_file(item.path()).unwrap();
    }
    ok(&tools, &["claude", "sync", "--json", "-y"]);
    let body = ok(&tools, &["claude", "sync", "pending", "work", "--json"]);
    let chat = &body["results"][0]["data"]["profiles"][0]["chats"][0];
    assert_eq!(chat["chat"], claude_home::SESSION);
    assert_eq!(chat["kind"], "chat");
    assert_eq!(chat["deleted_in"][0], format!("{ACCOUNT_A}/org-a"));
    assert_eq!(chat["listed_in"][0], format!("{ACCOUNT_B}/org-b"));
    assert_eq!(chat["remove_waits"], false);
    assert!(chat["title"].is_string());
    // What only an environment has is there for every row, empty.
    assert!(chat["environment"].is_null());
    assert_eq!(
        body["results"][0]["data"]["profiles"][0]["conflicts"],
        json!([])
    );

    // A decision needs a chat, and -y or -n like every other write.
    failed(
        &tools,
        &["claude", "sync", "decide", "work", "--json", "-y"],
    );
    failed(
        &tools,
        &[
            "claude",
            "sync",
            "decide",
            "work",
            "--keep",
            claude_home::SESSION,
            "--json",
        ],
    );
    let body = ok(
        &tools,
        &[
            "claude",
            "sync",
            "decide",
            "work",
            "--keep",
            claude_home::SESSION,
            "--json",
            "-n",
        ],
    );
    assert_eq!(body["command"], "claude sync decide");
    assert_eq!(body["dry_run"], true);
    // With --exact the start of the id names nothing: an error, and nothing changes.
    let start = &claude_home::SESSION[..8];
    let (body, code) = failed(
        &tools,
        &[
            "claude", "sync", "decide", "work", "--exact", "--keep", start, "--json", "-y",
        ],
    );
    assert_eq!(code, 1);
    assert_eq!(body["error"]["kind"], "failed");
    assert_eq!(
        body["error"]["message"],
        format!(
            "no chat, scheduled task or environment {start:?} waits for a decision in profile work"
        )
    );
    let body = ok(&tools, &["claude", "sync", "pending", "--json"]);
    assert_eq!(
        body["results"][0]["data"]["profiles"][0]["chats"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    ok(
        &tools,
        &[
            "claude",
            "sync",
            "decide",
            "work",
            "--keep",
            claude_home::SESSION,
            "--json",
            "-y",
        ],
    );
    let body = ok(&tools, &["claude", "sync", "pending", "--json"]);
    assert_eq!(
        body["results"][0]["data"]["profiles"][0]["chats"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn claude_sync_pending_counts_what_waits_for_the_desktop_app() {
    let mut home = claude_home::Home::new();
    two_accounts(&home);
    let tools = Tools::new(None, Some(home.rt.clone()));
    ok(&tools, &["claude", "sync", "--json", "-y"]);
    // Nothing waits: the list is there, empty.
    let body = ok(&tools, &["claude", "sync", "pending", "--json"]);
    assert_eq!(
        body["results"][0]["data"]["profiles"][0]["waiting"],
        json!([])
    );

    // The app is open with B, and A renames a chat both list: the change for B waits.
    home.app_open_with(ACCOUNT_B, "org-b");
    let a_dir = home
        .rt
        .layout
        .desktop_sessions_dir()
        .unwrap()
        .join(ACCOUNT_A)
        .join("org-a");
    for item in std::fs::read_dir(&a_dir).unwrap().flatten() {
        let mut entry: Value =
            serde_json::from_str(&std::fs::read_to_string(item.path()).unwrap()).unwrap();
        entry["title"] = json!("Renamed in A");
        std::fs::write(item.path(), entry.to_string()).unwrap();
    }
    let tools = Tools::new(None, Some(home.rt.clone()));
    let body = ok(&tools, &["claude", "sync", "pending", "--json"]);
    let profile = &body["results"][0]["data"]["profiles"][0];
    assert_eq!(
        profile["waiting"],
        json!([{
            "account": format!("{ACCOUNT_B}/org-b"),
            "changes": 1,
            "reason": "app_open",
        }])
    );
    // It needs no decision.
    assert_eq!(profile["chats"], json!([]));

    // A profile that cannot be read has the list too.
    std::fs::remove_dir_all(&a_dir).unwrap();
    let body = ok(&tools, &["claude", "sync", "pending", "--json"]);
    let profile = &body["results"][0]["data"]["profiles"][0];
    assert!(profile["error"].is_string(), "{profile:#}");
    assert_eq!(profile["waiting"], json!([]));
}

/// The desktop app's page storage is only written on Unix.
#[cfg(unix)]
#[test]
fn claude_sync_pending_decide_and_log_cover_environments() {
    use common::page_store as page;

    let home = claude_home::Home::new();
    two_accounts(&home);
    let (member_a, member_b) = (format!("{ACCOUNT_A}/org-a"), format!("{ACCOUNT_B}/org-b"));
    let rich = json!({"id": "a1", "name": "Api", "createdAt": 1000,
        "lastUsedAt": 1_700_000_000_000u64,
        "target": {"kind": "local", "cwd": "/work/a", "additionalFolders": ["/work/lib"],
            "folderSettings": {"/work/lib": {"worktree": true, "branch": "main"}}},
        "settings": {"modelId": "opus", "effort": "high", "worktree": true, "fastMode": false}});
    page::create(
        &home,
        &[
            (
                ACCOUNT_A,
                vec![rich, page::local("a2", "Site", "/work/site", 5000)],
            ),
            (
                ACCOUNT_B,
                vec![
                    page::local("b1", "Api", "/work/b", 2000),
                    page::local("b2", "Site", "/work/site", 7000),
                ],
            ),
        ],
    );
    let tools = Tools::new(None, Some(home.rt.clone()));
    ok(&tools, &["claude", "sync", "--json", "-y"]);
    page::delete(&home, ACCOUNT_A, "Site");

    let mut body = ok(&tools, &["claude", "sync", "pending", "work", "--json"]);
    // The fingerprint is opaque: its own tests pin what changes it.
    let fingerprint = body["results"][0]["data"]["profiles"][0]["conflicts"][0]
        .as_object_mut()
        .unwrap()
        .shift_remove("fingerprint")
        .unwrap();
    assert!(fingerprint.is_string());
    let profile = &body["results"][0]["data"]["profiles"][0];
    assert_eq!(
        profile["conflicts"],
        json!([{
            "key": "env:api",
            "kind": "environment",
            "title": "Api",
            "agreed_before": false,
            "waits": false,
            "differs": ["cwd", "folders", "folder_settings", "model", "effort", "worktree", "fast_mode"],
            "also_changes": [],
            "versions": [
                {
                    "accounts": [member_a],
                    "environment": {
                        "name": "Api",
                        "target": "local",
                        "cwd": "/work/a",
                        "folders": ["/work/lib"],
                        "folder_settings": {"/work/lib": {"worktree": true, "branch": "main"}},
                        "model": "opus",
                        "effort": "high",
                        "worktree": true,
                        "fast_mode": false,
                        "last_used": "2023-11-14T22:13:20Z"
                    }
                },
                {
                    "accounts": [member_b],
                    "environment": {
                        "name": "Api",
                        "target": "local",
                        "cwd": "/work/b",
                        "folders": [],
                        "folder_settings": {},
                        "model": null,
                        "effort": null,
                        "worktree": null,
                        "fast_mode": null,
                        "last_used": "1970-01-01T00:00:02Z"
                    }
                }
            ]
        }])
    );
    assert_eq!(
        profile["chats"],
        json!([{
            "kind": "environment",
            "chat": "env:site",
            "title": "Site",
            "deleted_in": [member_a],
            "listed_in": [member_b],
            "remove_waits": false,
            "environment": {
                "name": "Site",
                "target": "local",
                "cwd": "/work/site",
                "folders": [],
                "folder_settings": {},
                "model": null,
                "effort": null,
                "worktree": null,
                "fast_mode": null,
                "last_used": "1970-01-01T00:00:07Z"
            }
        }])
    );

    // The watcher only notes what waits; its note names the environment.
    let mut last = String::new();
    chatkeep::claude::sync::watch_round(&home.rt, None, &mut last).unwrap();

    // A choice is a write like any other: it needs -y or -n.
    let choice = format!("env:api={member_b}");
    let decide = ["claude", "sync", "decide", "work", "--use", choice.as_str()];
    failed(&tools, &[&decide[..], &["--json"]].concat());
    let body = ok(&tools, &[&decide[..], &["--json", "-n"]].concat());
    assert_eq!(body["dry_run"], true);
    assert_eq!(page::names(&home, ACCOUNT_A), ["Api"]);
    let body = ok(
        &tools,
        &[&decide[..], &["--keep", "env:site", "--json", "-y"]].concat(),
    );
    assert_eq!(body["command"], "claude sync decide");
    assert_eq!(
        body["results"][0]["data"]["applied"],
        json!([
            format!("update 1 environment (work) -> {ACCOUNT_A}"),
            format!("keep 1 environment (work) in {ACCOUNT_B}")
        ])
    );
    let body = ok(&tools, &["claude", "sync", "pending", "--json"]);
    let profile = &body["results"][0]["data"]["profiles"][0];
    assert_eq!(profile["conflicts"], json!([]));
    assert_eq!(profile["chats"], json!([]));

    let body = ok(&tools, &["claude", "sync", "log", "--last", "20", "--json"]);
    let entries: Vec<&Value> = body["results"][0]["data"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["kind"] == "environment")
        .collect();
    let said: Vec<(&str, &str, &Value)> = entries
        .iter()
        .map(|entry| {
            (
                entry["action"].as_str().unwrap(),
                entry["chat"].as_str().unwrap_or_default(),
                &entry["account"],
            )
        })
        .collect();
    assert_eq!(
        said,
        [
            ("note", "env:api", &Value::Null),
            ("note", "env:site", &Value::Null),
            ("update", "env:api", &json!(member_a)),
            ("keep", "env:site", &json!(member_b)),
        ]
    );
    assert_eq!(entries[0]["source"], "watch");
    assert!(
        entries[0]["title"]
            .as_str()
            .unwrap()
            .starts_with("environment Api differs between the accounts"),
        "{}",
        entries[0]
    );
    assert_eq!(entries[2]["changed"], json!(["target", "settings"]));
    assert_eq!(entries[2]["title"], "Api");

    // The backup of that write can be put back, as a write that needs -y or -n too.
    let restore = ["claude", "sync", "restore-environments", "--json"];
    failed(&tools, &restore);
    let body = ok(&tools, &[&restore[..], &["-n"]].concat());
    assert_eq!(body["command"], "claude sync restore-environments");
    assert_eq!(body["dry_run"], true);
    assert_eq!(
        page::preset(&home, ACCOUNT_A, "Api").unwrap()["target"]["cwd"],
        "/work/b"
    );
    // The plan names the backup and when it was taken; nothing is kept aside yet.
    let planned = &body["results"][0]["data"]["backup"];
    let taken = chrono::DateTime::parse_from_rfc3339(planned["taken_at"].as_str().unwrap());
    assert!((chrono::Utc::now() - taken.unwrap().to_utc()).num_seconds() < 600);
    assert!(planned["path"].as_str().unwrap().contains("environments"));
    assert!(planned["kept_path"].is_null());
    let body = ok(&tools, &[&restore[..], &["-y"]].concat());
    let data = &body["results"][0]["data"];
    let applied = data["applied"][0].as_str().unwrap();
    assert!(
        applied.starts_with(
            "put all page storage of the Claude app, of every account, back to how it was on"
        ),
        "{applied}"
    );
    assert_eq!(data["backup"]["path"], planned["path"]);
    assert_eq!(data["backup"]["taken_at"], planned["taken_at"]);
    let kept = data["backup"]["kept_path"].as_str().unwrap();
    assert_ne!(kept, planned["path"].as_str().unwrap());
    assert!(Path::new(kept).join("backup.json").is_file());
    assert_eq!(
        page::preset(&home, ACCOUNT_A, "Api").unwrap()["target"]["cwd"],
        "/work/a"
    );
}

/// The `error` of a refused `claude sync restore-environments`, with `extra` arguments.
fn restore_refused(home: &claude_home::Home, extra: &[&str]) -> Value {
    let tools = Tools::new(None, Some(home.rt.clone()));
    let args = [
        &["claude", "sync", "restore-environments", "--json"][..],
        extra,
    ]
    .concat();
    let (body, code) = failed(&tools, &args);
    assert_eq!(code, 1, "{body:#}");
    assert_eq!(body["error"]["kind"], "failed", "{body:#}");
    body["error"].clone()
}

#[test]
fn every_error_has_a_reason_which_is_null_unless_documented() {
    let home = claude_home::Home::new();
    two_accounts(&home);
    let tools = Tools::new(None, Some(home.rt.clone()));
    let (body, _) = failed(
        &tools,
        &["claude", "sync", "decide", "work", "--json", "-y"],
    );
    let error = body["error"].as_object().unwrap();
    assert!(error.contains_key("reason"), "{body:#}");
    assert!(error["reason"].is_null(), "{body:#}");
    let (body, _) = failed(&tools, &["claude", "bogus", "--json"]);
    assert!(body["error"].as_object().unwrap()["reason"].is_null());
}

#[test]
fn a_restore_without_page_storage_is_refused_with_its_reason() {
    let home = claude_home::Home::new();
    two_accounts(&home);
    for extra in [&["-y"][..], &["-n"][..]] {
        let error = restore_refused(&home, extra);
        assert_eq!(error["reason"], "no_environments");
        assert_eq!(
            error["message"],
            "The Claude desktop app has no saved environments on this computer."
        );
    }
}

/// The desktop app's page storage is only written on Unix.
#[cfg(unix)]
#[test]
fn a_restore_without_a_backup_or_while_the_app_runs_is_refused_with_its_reason() {
    use common::page_store as page;

    let mut home = claude_home::Home::new();
    two_accounts(&home);
    page::create(
        &home,
        &[(ACCOUNT_A, vec![page::local("a1", "Api", "/work/api", 2000)])],
    );
    let error = restore_refused(&home, &["-y"]);
    assert_eq!(error["reason"], "no_backup");
    assert_eq!(
        error["message"],
        "There is no backup of the saved environments to put back."
    );

    home.running(vec![claude_home::process(4242, claude_home::DESKTOP_APP)]);
    let error = restore_refused(&home, &["-y"]);
    assert_eq!(error["reason"], "app_running");
    assert_eq!(
        error["message"],
        "The Claude desktop app is running (pid 4242). Quit it first."
    );
}

/// The desktop app's page storage is only written on Unix.
#[cfg(unix)]
#[test]
fn a_restore_puts_back_only_the_backup_that_was_shown() {
    use common::page_store as page;

    let home = claude_home::Home::new();
    two_accounts(&home);
    page::create(
        &home,
        &[
            (ACCOUNT_A, vec![page::local("a1", "Api", "/work/api", 2000)]),
            (ACCOUNT_B, Vec::new()),
        ],
    );
    let tools = Tools::new(None, Some(home.rt.clone()));
    ok(&tools, &["claude", "sync", "--json", "-y"]);
    assert_eq!(page::names(&home, ACCOUNT_B), ["Api"]);

    // The dry run names the backup by its id: the name of its folder.
    let restore = ["claude", "sync", "restore-environments", "--json"];
    let body = ok(&tools, &[&restore[..], &["-n"]].concat());
    let shown = body["results"][0]["data"]["backup"].clone();
    let id = shown["id"].as_str().unwrap().to_string();
    assert_eq!(
        Path::new(shown["path"].as_str().unwrap())
            .file_name()
            .unwrap()
            .to_string_lossy(),
        id
    );
    // A dry run that names it agrees.
    let body = ok(
        &tools,
        &[&restore[..], &["--backup", id.as_str(), "-n"]].concat(),
    );
    assert_eq!(body["results"][0]["data"]["backup"]["id"], id.as_str());

    // Another sync makes a newer backup before the real run.
    page::move_to(&home, ACCOUNT_A, "Api", "/work/moved");
    ok(&tools, &["claude", "sync", "--json", "-y"]);
    assert_eq!(
        page::preset(&home, ACCOUNT_B, "Api").unwrap()["target"]["cwd"],
        "/work/moved"
    );
    let backups = home.rt.layout.backup_root().join("environments");
    let count = fs::read_dir(&backups).unwrap().count();

    for extra in [&["-y"][..], &["-n"][..]] {
        let error = restore_refused(&home, &[&["--backup", id.as_str()][..], extra].concat());
        assert_eq!(error["reason"], "backup_changed", "{error:#}");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains(&id), "{message}");
    }
    // Nothing changed: no storage put back, no backup made.
    assert_eq!(
        page::preset(&home, ACCOUNT_B, "Api").unwrap()["target"]["cwd"],
        "/work/moved"
    );
    assert_eq!(fs::read_dir(&backups).unwrap().count(), count);

    // The newest one, named, is put back.
    let body = ok(&tools, &[&restore[..], &["-n"]].concat());
    let newest = body["results"][0]["data"]["backup"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(newest, id);
    let body = ok(
        &tools,
        &[&restore[..], &["--backup", newest.as_str(), "-y"]].concat(),
    );
    assert_eq!(body["results"][0]["data"]["backup"]["id"], newest.as_str());
    assert_eq!(
        page::preset(&home, ACCOUNT_B, "Api").unwrap()["target"]["cwd"],
        "/work/api"
    );
}

#[cfg(unix)]
/// Every file under the fake home with its bytes: the lists, chatkeep's records and sync
/// log, and the app's page storage. Not chatkeep's history of commands, which notes every
/// write command that ran, also one that was refused.
fn whole_home(home: &claude_home::Home) -> std::collections::BTreeMap<String, Vec<u8>> {
    let history = home.rt.layout.chatkeep_home.join("history.jsonl");
    walkdir::WalkDir::new(&home.root)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file() && entry.path() != history)
        .map(|entry| {
            (
                entry.path().display().to_string(),
                fs::read(entry.path()).unwrap(),
            )
        })
        .collect()
}

/// Accounts A and B in profile `work`. They hold environment Api in different folders and
/// never agreed on it. Site was in step, and A deleted it since, so it waits for a decision.
#[cfg(unix)]
fn api_differs(home: &claude_home::Home) {
    use common::page_store as page;

    two_accounts(home);
    page::create(
        home,
        &[
            (
                ACCOUNT_A,
                vec![
                    page::local("a1", "Api", "/work/a", 3000),
                    page::local("a2", "Site", "/work/site", 1000),
                ],
            ),
            (
                ACCOUNT_B,
                vec![
                    page::local("b1", "Api", "/work/b", 2000),
                    page::local("b2", "Site", "/work/site", 1000),
                ],
            ),
        ],
    );
    let tools = Tools::new(None, Some(home.rt.clone()));
    ok(&tools, &["claude", "sync", "--json", "-y"]);
    page::delete(home, ACCOUNT_A, "Site");
}

#[cfg(unix)]
/// The conflicts of profile `work`, as `claude sync pending` gives them.
fn conflicts(home: &claude_home::Home) -> Vec<Value> {
    let tools = Tools::new(None, Some(home.rt.clone()));
    let body = ok(&tools, &["claude", "sync", "pending", "work", "--json"]);
    body["results"][0]["data"]["profiles"][0]["conflicts"]
        .as_array()
        .unwrap()
        .clone()
}

#[cfg(unix)]
/// The fingerprint of conflict `key` as `claude sync pending` gives it now.
fn fingerprint(home: &claude_home::Home, key: &str) -> String {
    conflicts(home)
        .iter()
        .find(|conflict| conflict["key"] == key)
        .unwrap_or_else(|| panic!("no conflict {key}"))["fingerprint"]
        .as_str()
        .unwrap()
        .to_string()
}

#[cfg(unix)]
#[test]
fn claude_sync_pending_gives_every_conflict_a_fingerprint() {
    use common::page_store as page;

    let home = claude_home::Home::new();
    api_differs(&home);
    let first = fingerprint(&home, "env:api");
    assert_eq!(first.len(), 64, "{first}");
    assert!(first.chars().all(|c| c.is_ascii_hexdigit()), "{first}");
    // Read again, nothing changed: the same.
    assert_eq!(fingerprint(&home, "env:api"), first);
    // Only a session started with it: the order stays, so the same.
    page::edit(&home, ACCOUNT_A, |state| {
        state["presets"][0]["lastUsedAt"] = json!(4000);
    });
    assert_eq!(fingerprint(&home, "env:api"), first);
    // Another folder: another fingerprint.
    page::move_to(&home, ACCOUNT_B, "Api", "/work/c");
    assert_ne!(fingerprint(&home, "env:api"), first);
}

#[cfg(unix)]
/// `claude sync decide work` with `args`, as JSON.
fn decide_json(home: &claude_home::Home, args: &[&str]) -> (Value, i32) {
    let tools = Tools::new(None, Some(home.rt.clone()));
    let all = [&["claude", "sync", "decide", "work", "--json"][..], args].concat();
    respond(&tools, &all)
}

#[cfg(unix)]
#[test]
fn claude_sync_decide_with_the_fingerprint_shown_works_as_without_it() {
    use common::page_store as page;

    let use_a = format!("env:api={ACCOUNT_A}");
    for (decision, flag) in [
        (vec!["--use", use_a.as_str()], "-n"),
        (vec!["--use", use_a.as_str()], "-y"),
        (vec!["--keep-apart", "env:api"], "-y"),
        (vec!["--use", use_a.as_str(), "--keep", "env:site"], "-y"),
    ] {
        let plain = claude_home::Home::new();
        api_differs(&plain);
        let expecting = claude_home::Home::new();
        api_differs(&expecting);
        let expect = format!("env:api={}", fingerprint(&expecting, "env:api"));

        let (without, code) = decide_json(&plain, &[&decision[..], &[flag]].concat());
        assert_eq!(code, 0, "{without:#}");
        let (with, code) = decide_json(
            &expecting,
            &[
                &decision[..],
                &["--exact", "--expect", expect.as_str(), flag],
            ]
            .concat(),
        );
        assert_eq!(code, 0, "{with:#}");
        assert_eq!(with["results"], without["results"], "{decision:?} {flag}");
        for home in [&plain, &expecting] {
            assert_eq!(page::names(home, ACCOUNT_B), ["Api", "Site"]);
        }
        assert_eq!(
            page::preset(&expecting, ACCOUNT_B, "Api").unwrap()["target"],
            page::preset(&plain, ACCOUNT_B, "Api").unwrap()["target"],
            "{decision:?} {flag}"
        );
        assert_eq!(
            conflicts(&expecting),
            conflicts(&plain),
            "{decision:?} {flag}"
        );
    }
}

#[cfg(unix)]
#[test]
fn claude_sync_decide_with_a_stale_fingerprint_changes_nothing() {
    use common::page_store as page;

    let use_a = format!("env:api={ACCOUNT_A}");
    let decisions = [
        vec!["--use", use_a.as_str()],
        vec!["--keep-apart", "env:api"],
        vec!["--use", use_a.as_str(), "--keep", "env:site"],
        vec!["--keep-apart", "env:api", "--remove", "env:site"],
    ];
    for decision in &decisions {
        for flag in ["-n", "-y"] {
            let home = claude_home::Home::new();
            api_differs(&home);
            let shown = fingerprint(&home, "env:api");
            // B moves its Api after it was shown.
            page::move_to(&home, ACCOUNT_B, "Api", "/work/c");
            let before = whole_home(&home);
            let expect = format!("env:api={shown}");
            let (body, code) = decide_json(
                &home,
                &[&decision[..], &["--expect", expect.as_str(), flag]].concat(),
            );
            assert_eq!(code, 1, "{body:#}");
            assert_eq!(
                body["error"],
                json!({
                    "kind": "failed",
                    "message": "Api changed since it was shown. Look at it again before you choose.",
                    "hint": null,
                    "queue_args": null,
                    "reason": "conflict_changed",
                }),
                "{decision:?} {flag}"
            );
            let after = whole_home(&home);
            let changed: Vec<&String> = after
                .keys()
                .chain(before.keys())
                .filter(|path| after.get(*path) != before.get(*path))
                .collect();
            assert!(changed.is_empty(), "{decision:?} {flag}: {changed:?}");
        }
    }

    // A conflict that is gone, or a fingerprint that was never one, is refused alike.
    let home = claude_home::Home::new();
    api_differs(&home);
    let before = whole_home(&home);
    for expect in ["env:gone=00", "env:api=00"] {
        let (body, _) = decide_json(&home, &["--keep", "env:site", "--expect", expect, "-y"]);
        assert_eq!(body["error"]["reason"], "conflict_changed", "{body:#}");
    }
    assert!(whole_home(&home) == before);
    // Under --exact a key is matched in full here too.
    let shown = fingerprint(&home, "env:api");
    let expect = format!("env:ap={shown}");
    let (body, _) = decide_json(
        &home,
        &[
            "--exact",
            "--keep-apart",
            "env:api",
            "--expect",
            &expect,
            "-y",
        ],
    );
    assert_eq!(body["error"]["reason"], "conflict_changed", "{body:#}");
    assert_eq!(
        body["error"]["message"],
        "env:ap changed since it was shown. Look at it again before you choose."
    );
    assert!(whole_home(&home) == before);
}

#[cfg(unix)]
#[test]
fn claude_sync_decide_catches_a_sync_between_pending_and_the_choice() {
    use chatkeep::claude::sync;
    use common::page_store as page;

    let home = claude_home::Home::new();
    two_accounts(&home);
    let preset = |id: &str, name: &str, cwd: &str, model: &str| {
        json!({"id": id, "name": name, "createdAt": 1000, "lastUsedAt": 1000,
            "target": {"kind": "local", "cwd": cwd}, "settings": {"modelId": model}})
    };
    // Api differs; Tests is in step and starts in the folder of A's Api with another model.
    page::create(
        &home,
        &[
            (
                ACCOUNT_A,
                vec![
                    preset("a1", "Api", "/work/a", "opus"),
                    preset("a2", "Tests", "/work/a", "sonnet"),
                ],
            ),
            (
                ACCOUNT_B,
                vec![
                    preset("b1", "Api", "/work/b", "haiku"),
                    preset("b2", "Tests", "/work/a", "sonnet"),
                ],
            ),
        ],
    );
    let tools = Tools::new(None, Some(home.rt.clone()));
    ok(&tools, &["claude", "sync", "--json", "-y"]);
    page::delete(&home, ACCOUNT_A, "Tests");
    // Picking A's Api would change Tests in B: it starts in the same folder there.
    let shown = conflicts(&home);
    assert_eq!(shown[0]["also_changes"], json!(["Tests"]), "{shown:#?}");
    let expect = format!("env:api={}", shown[0]["fingerprint"].as_str().unwrap());

    // A sync in a terminal, told yes, takes Tests out of B too.
    let config = sync::load(&home.rt.layout.chatkeep_home).unwrap();
    let plan = sync::plan(&home.rt, "work", &config.profiles["work"]).unwrap();
    sync::execute(&home.rt, &plan, true, "manual").unwrap();
    assert_eq!(page::names(&home, ACCOUNT_B), ["Api"]);
    assert_eq!(conflicts(&home)[0]["also_changes"], json!([]));

    let before = whole_home(&home);
    let pick = format!("env:api={ACCOUNT_A}");
    for flag in ["-n", "-y"] {
        let (body, _) = decide_json(&home, &["--use", &pick, "--expect", &expect, flag]);
        assert_eq!(body["error"]["reason"], "conflict_changed", "{body:#}");
    }
    assert!(whole_home(&home) == before);
}

#[cfg(unix)]
const ACCOUNT_C: &str = "cccccccc-3333-4333-8333-333333333333";

/// Accounts A and B hold Api in different folders and never agreed on it. Account C has a
/// chat list too; it is in profile `work` when `c_in_profile` says so, and has a key in the
/// app's page storage, with no environment, when `c_in_store` says so.
#[cfg(unix)]
fn api_differs_with_c(home: &claude_home::Home, c_in_profile: bool, c_in_store: bool) {
    use common::page_store as page;

    two_accounts(home);
    let app = home.folder("app");
    home.desktop_entry(ACCOUNT_C, "org-c", "three", claude_home::SESSION, &app);
    let mut accounts = vec![
        (ACCOUNT_A, vec![page::local("a1", "Api", "/work/a", 3000)]),
        (ACCOUNT_B, vec![page::local("b1", "Api", "/work/b", 2000)]),
    ];
    if c_in_store {
        accounts.push((ACCOUNT_C, Vec::new()));
    }
    page::create(home, &accounts);
    set_work(home, c_in_profile);
}

#[cfg(unix)]
/// Profile `work` with A and B, and C too when `with_c` says so.
fn set_work(home: &claude_home::Home, with_c: bool) {
    let mut members = vec!["aaaa".to_string(), "bbbb".to_string()];
    if with_c {
        members.push("cccc".to_string());
    }
    chatkeep::claude::sync::set_profile(&home.rt, "work", &members).unwrap();
}

/// After `change`, the fingerprint of env:api differs from the one shown before it, and a
/// pick of A's Api with the one shown is refused and leaves every file as it was.
#[cfg(unix)]
fn shown_api_goes_stale(home: &claude_home::Home, change: impl FnOnce()) {
    shown_pick_goes_stale(home, ACCOUNT_A, change);
}

/// After `change`, the fingerprint of env:api differs from the one shown before it. A pick
/// of the version `account` holds with the one shown is refused by a dry run and a real run
/// alike, and leaves every file as it was. Shown again, the pick is taken: a refusal never
/// asks again for something that did not change since.
#[cfg(unix)]
fn shown_pick_goes_stale(home: &claude_home::Home, account: &str, change: impl FnOnce()) {
    let shown = fingerprint(home, "env:api");
    change();
    let now = fingerprint(home, "env:api");
    assert_ne!(now, shown);
    let before = whole_home(home);
    let pick = format!("env:api={account}");
    for flag in ["-n", "-y"] {
        let expect = format!("env:api={shown}");
        let (body, _) = decide_json(
            home,
            &["--exact", "--use", &pick, "--expect", &expect, flag],
        );
        assert_eq!(body["error"]["reason"], "conflict_changed", "{body:#}");
    }
    assert!(whole_home(home) == before);
    assert_eq!(fingerprint(home, "env:api"), now);
    let expect = format!("env:api={now}");
    for flag in ["-n", "-y"] {
        let (body, code) = decide_json(
            home,
            &["--exact", "--use", &pick, "--expect", &expect, flag],
        );
        assert_eq!(code, 0, "{flag}: {body:#}");
    }
}

#[cfg(unix)]
const ACCOUNT_D: &str = "dddddddd-4444-4444-8444-444444444444";

/// A cloud environment named Api the app keeps for an organization of `account`, or none.
#[cfg(unix)]
fn cloud_api(home: &claude_home::Home, account: &str, organization: &str, present: bool) {
    use common::page_store as page;

    if present {
        cloud_api_named(home, account, organization, "Api");
    } else {
        page::put_organisation(home, account, organization, Vec::new());
    }
}

/// The one cloud environment, named `name`, the app keeps for an organization of `account`.
#[cfg(unix)]
fn cloud_api_named(home: &claude_home::Home, account: &str, organization: &str, name: &str) {
    use common::page_store as page;

    page::put_organisation(
        home,
        account,
        organization,
        vec![
            json!({"id": "cloud1", "name": name, "createdAt": 1, "lastUsedAt": 1,
            "target": {"kind": "cloud", "environmentId": "e1"}}),
        ],
    );
}

#[cfg(unix)]
#[test]
fn claude_sync_decide_refuses_when_a_cloud_name_comes_to_an_account_a_pick_reaches() {
    use common::page_store as page;

    let home = claude_home::Home::new();
    api_differs_with_c(&home, true, true);
    shown_api_goes_stale(&home, || cloud_api(&home, ACCOUNT_C, "org-c", true));
    // The cloud environment has the name, so C does not get the pick.
    assert!(page::preset(&home, ACCOUNT_C, "Api").is_none());
}

#[cfg(unix)]
#[test]
fn claude_sync_decide_refuses_when_a_cloud_name_leaves_an_account_a_pick_reaches() {
    use common::page_store as page;

    let home = claude_home::Home::new();
    api_differs_with_c(&home, true, true);
    cloud_api(&home, ACCOUNT_C, "org-c", true);
    shown_api_goes_stale(&home, || cloud_api(&home, ACCOUNT_C, "org-c", false));
    assert_eq!(
        page::preset(&home, ACCOUNT_C, "Api").unwrap()["target"]["cwd"],
        "/work/a"
    );
}

/// A, B and C held Api alike at a sync; C deleted it since, and A and B each moved it, so it
/// is a conflict and deleted in C. D joins the profile without it.
#[cfg(unix)]
fn api_deleted_in_c_and_differs(home: &claude_home::Home) {
    use common::page_store as page;

    two_accounts(home);
    let app = home.folder("app");
    home.desktop_entry(ACCOUNT_C, "org-c", "three", claude_home::SESSION, &app);
    home.desktop_entry(ACCOUNT_D, "org-d", "four", claude_home::SESSION, &app);
    page::create(
        home,
        &[
            (ACCOUNT_A, vec![page::local("a1", "Api", "/work/a", 1000)]),
            (ACCOUNT_B, vec![page::local("b1", "Api", "/work/a", 1000)]),
            (ACCOUNT_C, vec![page::local("c1", "Api", "/work/a", 1000)]),
            (ACCOUNT_D, Vec::new()),
        ],
    );
    let members = |all: &[&str]| {
        all.iter()
            .map(|member| member.to_string())
            .collect::<Vec<_>>()
    };
    chatkeep::claude::sync::set_profile(&home.rt, "work", &members(&["aaaa", "bbbb", "cccc"]))
        .unwrap();
    let tools = Tools::new(None, Some(home.rt.clone()));
    ok(&tools, &["claude", "sync", "--json", "-y"]);
    page::delete(home, ACCOUNT_C, "Api");
    page::move_to(home, ACCOUNT_A, "Api", "/work/x");
    page::move_to(home, ACCOUNT_B, "Api", "/work/y");
    chatkeep::claude::sync::set_profile(
        &home.rt,
        "work",
        &members(&["aaaa", "bbbb", "cccc", "dddd"]),
    )
    .unwrap();
}

#[cfg(unix)]
#[test]
fn claude_sync_decide_refuses_when_a_keep_is_recorded_after_it_was_shown() {
    let home = claude_home::Home::new();
    api_deleted_in_c_and_differs(&home);
    shown_api_goes_stale(&home, || {
        let (body, code) = decide_json(&home, &["--keep", "env:api", "-y"]);
        assert_eq!(code, 0, "{body:#}");
    });
}

#[cfg(unix)]
#[test]
fn claude_sync_decide_refuses_when_a_recorded_keep_is_gone_after_it_was_shown() {
    let home = claude_home::Home::new();
    api_deleted_in_c_and_differs(&home);
    let (body, code) = decide_json(&home, &["--keep", "env:api", "-y"]);
    assert_eq!(code, 0, "{body:#}");
    let path = chatkeep::claude::sync::environments_path(&home.rt.layout.chatkeep_home);
    let records = fs::read_to_string(&path).unwrap();
    shown_api_goes_stale(&home, || {
        // Another chatkeep writes the records as they were before the keep.
        let mut value: Value = serde_json::from_str(&records).unwrap();
        for profile in value.as_object_mut().unwrap().values_mut() {
            if let Some(kept) = profile.get_mut("kept").and_then(Value::as_object_mut) {
                kept.remove("env:api");
            }
        }
        fs::write(&path, value.to_string()).unwrap();
    });
}

/// C holds `count` environments of its own and misses Api, which A and B hold differently.
#[cfg(unix)]
fn api_differs_and_c_holds(home: &claude_home::Home, count: usize) {
    use common::page_store as page;

    two_accounts(home);
    let app = home.folder("app");
    home.desktop_entry(ACCOUNT_C, "org-c", "three", claude_home::SESSION, &app);
    let many: Vec<Value> = (0..count)
        .map(|at| {
            page::local(
                &format!("c{at}"),
                &format!("Z{at}"),
                &format!("/work/z{at}"),
                10,
            )
        })
        .collect();
    page::create(
        home,
        &[
            (ACCOUNT_A, vec![page::local("a1", "Api", "/work/a", 3000)]),
            (ACCOUNT_B, vec![page::local("b1", "Api", "/work/b", 2000)]),
            (ACCOUNT_C, many),
        ],
    );
    set_work(home, true);
}

#[cfg(unix)]
#[test]
fn claude_sync_decide_refuses_when_an_account_a_pick_reaches_gets_room_for_it() {
    use common::page_store as page;

    let home = claude_home::Home::new();
    api_differs_and_c_holds(&home, chatkeep::claude::environments::MAX_PRESETS);
    shown_api_goes_stale(&home, || page::delete(&home, ACCOUNT_C, "Z7"));
    assert!(page::preset(&home, ACCOUNT_C, "Api").is_some());
}

#[cfg(unix)]
#[test]
fn claude_sync_decide_refuses_when_an_account_a_pick_reaches_runs_out_of_room() {
    use common::page_store as page;

    let home = claude_home::Home::new();
    api_differs_and_c_holds(&home, chatkeep::claude::environments::MAX_PRESETS - 1);
    shown_api_goes_stale(&home, || {
        page::add(
            &home,
            ACCOUNT_C,
            page::local("cx", "Full", "/work/full", 10),
        );
    });
    assert!(page::preset(&home, ACCOUNT_C, "Api").is_none());
}

/// A and B hold Api in /work/b and Tests in /work/a alike since a sync; C holds Api in
/// /work/a with another model, and B deleted Api since. Picking C's Api changes Tests along.
#[cfg(unix)]
fn api_of_c_meets_tests(home: &claude_home::Home) {
    use common::page_store as page;

    let preset = |id: &str, name: &str, cwd: &str, model: &str, used: u64| {
        json!({"id": id, "name": name, "createdAt": 1000, "lastUsedAt": used,
            "target": {"kind": "local", "cwd": cwd}, "settings": {"modelId": model}})
    };
    two_accounts(home);
    let app = home.folder("app");
    home.desktop_entry(ACCOUNT_C, "org-c", "three", claude_home::SESSION, &app);
    page::create(
        home,
        &[
            (
                ACCOUNT_A,
                vec![
                    preset("a1", "Api", "/work/b", "haiku", 2000),
                    preset("a2", "Tests", "/work/a", "sonnet", 1000),
                ],
            ),
            (
                ACCOUNT_B,
                vec![
                    preset("b1", "Api", "/work/b", "haiku", 2000),
                    preset("b2", "Tests", "/work/a", "sonnet", 1000),
                ],
            ),
            (
                ACCOUNT_C,
                vec![preset("c1", "Api", "/work/a", "opus", 3000)],
            ),
        ],
    );
    let tools = Tools::new(None, Some(home.rt.clone()));
    ok(&tools, &["claude", "sync", "--json", "-y"]);
    page::delete(home, ACCOUNT_B, "Api");
    set_work(home, true);
}

#[cfg(unix)]
#[test]
fn claude_sync_decide_refuses_when_a_neighbour_gets_a_change_of_its_own() {
    use common::page_store as page;

    let home = claude_home::Home::new();
    api_of_c_meets_tests(&home);
    shown_pick_goes_stale(&home, ACCOUNT_C, || {
        page::move_to(&home, ACCOUNT_B, "Tests", "/work/q");
    });
}

#[cfg(unix)]
#[test]
fn claude_sync_decide_refuses_when_a_change_of_a_neighbour_is_undone() {
    use common::page_store as page;

    let home = claude_home::Home::new();
    api_of_c_meets_tests(&home);
    page::move_to(&home, ACCOUNT_B, "Tests", "/work/q");
    shown_pick_goes_stale(&home, ACCOUNT_C, || {
        page::move_to(&home, ACCOUNT_B, "Tests", "/work/a");
    });
}

#[cfg(unix)]
#[test]
fn claude_sync_pending_gives_the_same_fingerprint_for_members_in_any_order() {
    use common::page_store as page;

    let home = claude_home::Home::new();
    let app = home.folder("app");
    home.session(&app, claude_home::SESSION);
    home.desktop_entry(ACCOUNT_A, "org-a", "one", claude_home::SESSION, &app);
    home.desktop_entry(ACCOUNT_B, "org-b", "two", claude_home::SESSION, &app);
    home.desktop_entry(ACCOUNT_A, "zz-second", "one-b", claude_home::SESSION, &app);
    home.signed_in(ACCOUNT_B);
    page::create(
        &home,
        &[
            (ACCOUNT_A, vec![page::local("a1", "Api", "/work/a", 3000)]),
            (ACCOUNT_B, vec![page::local("b1", "Api", "/work/b", 2000)]),
        ],
    );
    let a1 = format!("{ACCOUNT_A}/org-a");
    let a2 = format!("{ACCOUNT_A}/zz-second");
    let b = format!("{ACCOUNT_B}/org-b");
    let set = |members: [&String; 3]| {
        let members: Vec<String> = members.into_iter().cloned().collect();
        chatkeep::claude::sync::set_profile(&home.rt, "work", &members).unwrap();
    };
    set([&a1, &a2, &b]);
    let shown = fingerprint(&home, "env:api");
    set([&a2, &a1, &b]);
    assert_eq!(fingerprint(&home, "env:api"), shown);
    set([&b, &a1, &a2]);
    assert_eq!(fingerprint(&home, "env:api"), shown);
    // The pick shown is taken as it is.
    let (body, code) = decide_json(
        &home,
        &[
            "--exact",
            "--use",
            &format!("env:api={a1}"),
            "--expect",
            &format!("env:api={shown}"),
            "-y",
        ],
    );
    assert_eq!(code, 0, "{body:#}");
}

#[cfg(unix)]
#[test]
fn claude_sync_decide_refuses_when_a_cloud_name_comes_between_its_two_reads() {
    use common::page_store as page;

    let home = std::sync::Arc::new(claude_home::Home::new());
    api_differs_with_c(&home, true, true);
    let shown = fingerprint(&home, "env:api");
    let expect = format!("env:api={shown}");
    let pick = format!("env:api={ACCOUNT_A}");
    // A cloud environment is no list the plan compares before it writes, but it keeps C
    // from getting the pick: the decision then does something else than was checked. Look
    // number 3 is the start of the second read, as the test above shows with a change only
    // that read can see.
    let changed = home.clone();
    let mut rt = home.rt.clone();
    rt.processes = std::sync::Arc::new(ChangesOnLook {
        looks: Default::default(),
        at: 3,
        change: std::sync::Mutex::new(Some(Box::new(move || {
            cloud_api(&changed, ACCOUNT_C, "org-c", true);
        }))),
    });
    let tools = Tools::new(None, Some(rt));
    let (body, _) = respond(
        &tools,
        &[
            "claude", "sync", "decide", "work", "--json", "--use", &pick, "--expect", &expect, "-y",
        ],
    );
    assert_eq!(body["error"]["reason"], "conflict_changed", "{body:#}");
    assert!(page::preset(&home, ACCOUNT_B, "Api").unwrap()["target"]["cwd"] == "/work/b");
    assert!(page::preset(&home, ACCOUNT_C, "Api").is_none());
    // Shown again, the pick is taken.
    let expect = format!("env:api={}", fingerprint(&home, "env:api"));
    let (body, code) = decide_json(&home, &["--use", &pick, "--expect", &expect, "-y"]);
    assert_eq!(code, 0, "{body:#}");
}

#[cfg(unix)]
#[test]
fn a_sync_renames_a_copy_whose_old_name_a_cloud_environment_took_meanwhile() {
    use common::page_store as page;

    let home = claude_home::Home::new();
    two_accounts(&home);
    page::create(
        &home,
        &[
            (ACCOUNT_A, vec![page::local("a1", "Cloud", "/work/a", 1000)]),
            (ACCOUNT_B, vec![page::local("b1", "Cloud", "/work/a", 1000)]),
        ],
    );
    let tools = Tools::new(None, Some(home.rt.clone()));
    ok(&tools, &["claude", "sync", "--json", "-y"]);
    cloud_api_named(&home, ACCOUNT_B, "org-b", "Cloud");
    page::rename(&home, ACCOUNT_A, "Cloud", "Local");
    // The rename ends the clash in B, so the app takes B's new list.
    ok(&tools, &["claude", "sync", "--json", "-y"]);
    assert_eq!(page::names(&home, ACCOUNT_B), ["Local"]);
    let body = ok(&tools, &["claude", "sync", "items", "work", "--json"]);
    let keys: Vec<&str> = body["results"][0]["data"]["profiles"][0]["environments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["env:local"]);
}

#[cfg(unix)]
#[test]
fn a_list_the_app_would_refuse_stops_the_whole_write_and_says_why() {
    use common::page_store as page;

    let home = claude_home::Home::new();
    api_differs_with_c(&home, true, true);
    // C holds Docs of its own, and a cloud environment of that name.
    page::add(
        &home,
        ACCOUNT_C,
        page::local("c9", "Docs", "/work/docs", 10),
    );
    cloud_api_named(&home, ACCOUNT_C, "org-c", "Docs");
    let store = page::dir(&home).display().to_string();
    let lists = |home: &claude_home::Home| {
        whole_home(home)
            .into_iter()
            .filter(|(path, _)| path.starts_with(&store))
            .collect::<Vec<_>>()
    };
    let before = lists(&home);
    let pick = format!("env:api={ACCOUNT_A}");
    let (dry, code) = decide_json(&home, &["--use", &pick, "-n"]);
    assert_eq!(code, 0, "{dry:#}");
    let (body, code) = decide_json(&home, &["--use", &pick, "-y"]);
    assert_eq!(code, 0, "{body:#}");
    let refusal = format!(
        "environments were not changed: Account {ACCOUNT_C} would get two environments named \"Docs\" (names ignore case and outer spaces)."
    );
    for answer in [&dry, &body] {
        let data = &answer["results"][0]["data"];
        assert!(
            data["warnings"]
                .as_array()
                .unwrap()
                .contains(&json!(refusal)),
            "{data:#}"
        );
    }
    // Nothing is written for any account, also not for B, whose list the app would take.
    assert_eq!(
        page::preset(&home, ACCOUNT_B, "Api").unwrap()["target"]["cwd"],
        "/work/b"
    );
    assert!(page::preset(&home, ACCOUNT_C, "Api").is_none());
    assert!(lists(&home) == before);
}

#[cfg(unix)]
#[test]
fn claude_sync_decide_refuses_when_only_the_records_of_a_choice_change() {
    let home = claude_home::Home::new();
    api_differs(&home);
    let choices = every_choice(&home);
    let path = chatkeep::claude::sync::environments_path(&home.rt.layout.chatkeep_home);
    shown_api_goes_stale(&home, || {
        // Api changed along with another environment once: keeping its versions apart now
        // also takes that off the record. Nothing else any choice does changes.
        let mut records: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        records["work"]["touched"] = json!({"env:api": ["model"]});
        fs::write(&path, records.to_string()).unwrap();
        assert_eq!(every_choice(&home), choices);
    });
}

#[cfg(unix)]
#[test]
fn claude_sync_decide_refuses_when_a_folder_value_a_pick_replaces_changes() {
    use common::page_store as page;

    let home = claude_home::Home::new();
    api_differs(&home);
    // B keeps a model for /work/a with no environment of its own there; a pick of A's Api
    // starts there in B and takes that model away.
    shown_api_goes_stale(&home, || {
        page::edit(&home, ACCOUNT_B, |state| {
            state["placeDefaults"]["local::/work/a"] = json!({"modelId": "opus"});
        });
    });
}

/// A has two organizations in profile `work`, named in this order: `A/zz-second`,
/// `B/org-b`, `A/org-a`. A and B hold Api differently.
#[cfg(unix)]
fn api_differs_with_a_named_twice(home: &claude_home::Home) {
    use common::page_store as page;

    let app = home.folder("app");
    home.session(&app, claude_home::SESSION);
    home.desktop_entry(ACCOUNT_A, "org-a", "one", claude_home::SESSION, &app);
    home.desktop_entry(ACCOUNT_A, "zz-second", "one-b", claude_home::SESSION, &app);
    home.desktop_entry(ACCOUNT_B, "org-b", "two", claude_home::SESSION, &app);
    home.signed_in(ACCOUNT_B);
    page::create(
        home,
        &[
            (ACCOUNT_A, vec![page::local("a1", "Api", "/work/a", 3000)]),
            (ACCOUNT_B, vec![page::local("b1", "Api", "/work/b", 2000)]),
        ],
    );
    let members: Vec<String> = vec![
        format!("{ACCOUNT_A}/zz-second"),
        format!("{ACCOUNT_B}/org-b"),
        format!("{ACCOUNT_A}/org-a"),
    ];
    chatkeep::claude::sync::set_profile(&home.rt, "work", &members).unwrap();
}

#[cfg(unix)]
#[test]
fn members_of_an_account_keep_the_order_the_profile_names_them_in() {
    let home = claude_home::Home::new();
    api_differs_with_a_named_twice(&home);
    let (a_first, a_then) = (
        format!("{ACCOUNT_A}/zz-second"),
        format!("{ACCOUNT_A}/org-a"),
    );
    let shown = conflicts(&home);
    assert_eq!(
        shown[0]["versions"][0]["accounts"],
        json!([a_first, a_then])
    );
    let (body, code) = decide_json(&home, &["--keep-apart", "env:api", "-y"]);
    assert_eq!(code, 0, "{body:#}");
    // Kept apart: one line per account, under its first member.
    let tools = Tools::new(None, Some(home.rt.clone()));
    let body = ok(&tools, &["claude", "sync", "log", "--json"]);
    let kept: Vec<&str> = body["results"][0]["data"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["action"] == "keep")
        .map(|entry| entry["account"].as_str().unwrap())
        .collect();
    assert_eq!(kept, [a_first.as_str(), &format!("{ACCOUNT_B}/org-b")]);
}

#[cfg(unix)]
#[test]
fn claude_sync_decide_refuses_when_an_account_a_pick_reaches_nears_the_size_the_app_keeps() {
    use common::page_store as page;

    let home = claude_home::Home::new();
    api_differs_with_c(&home, true, true);
    // C's stored environments grow to just below what the app keeps per account: the store
    // would then refuse a pick that adds Api to C, and with it the whole write.
    shown_api_goes_stale(&home, || {
        page::edit(&home, ACCOUNT_C, |state| {
            state["padding"] =
                json!("x".repeat(chatkeep::claude::environments::MAX_JSON_BYTES - 200));
        });
    });
    assert!(page::preset(&home, ACCOUNT_C, "Api").is_none());
    assert_eq!(
        page::preset(&home, ACCOUNT_B, "Api").unwrap()["target"]["cwd"],
        "/work/b"
    );
}

#[cfg(unix)]
#[test]
fn claude_sync_decide_refuses_when_only_what_pending_shows_changes() {
    let home = claude_home::Home::new();
    api_differs(&home);
    let choices = every_choice(&home);
    let path = chatkeep::claude::sync::environments_path(&home.rt.layout.chatkeep_home);
    shown_api_goes_stale(&home, || {
        // Another chatkeep recorded that A and B once held one version of Api: the conflict
        // is now shown as agreed before, and no choice does anything else for it.
        let mut records: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        records["work"]["base"]["env:api"] =
            json!({"name": "Api", "target": {"kind": "local", "cwd": "/work/old"}});
        records["work"]["agreed"]["env:api"] = json!([ACCOUNT_A, ACCOUNT_B]);
        fs::write(&path, records.to_string()).unwrap();
        assert_eq!(conflicts(&home)[0]["agreed_before"], true);
        assert_eq!(every_choice(&home), choices);
    });
}

#[cfg(unix)]
#[test]
fn claude_sync_decide_refuses_when_two_picks_clash_only_in_its_second_read() {
    use common::page_store as page;

    let home = std::sync::Arc::new(claude_home::Home::new());
    two_accounts(&home);
    let app = home.folder("app");
    home.desktop_entry(ACCOUNT_C, "org-c", "three", claude_home::SESSION, &app);
    let preset = |id: &str, name: &str, cwd: &str, model: &str, used: u64| {
        json!({"id": id, "name": name, "createdAt": 1000, "lastUsedAt": used,
            "target": {"kind": "local", "cwd": cwd}, "settings": {"modelId": model}})
    };
    page::create(
        &home,
        &[
            (
                ACCOUNT_A,
                vec![
                    preset("a1", "Api", "/work/a", "opus", 3000),
                    preset("a2", "Tests", "/work/t", "haiku", 3000),
                ],
            ),
            (
                ACCOUNT_B,
                vec![
                    preset("b1", "Api", "/work/b", "haiku", 2000),
                    preset("b2", "Tests", "/work/a", "sonnet", 2000),
                ],
            ),
            // C holds neither, and has a cloud environment named Api.
            (ACCOUNT_C, Vec::new()),
        ],
    );
    cloud_api(&home, ACCOUNT_C, "org-c", true);
    set_work(&home, true);
    let api = format!("env:api={}", fingerprint(&home, "env:api"));
    let tests = format!("env:tests={}", fingerprint(&home, "env:tests"));
    let (pick_api, pick_tests) = (
        format!("env:api={ACCOUNT_A}"),
        format!("env:tests={ACCOUNT_B}"),
    );
    // A's Api and B's Tests start in /work/a with other models. While C has a cloud
    // environment named Api, only Tests goes to C. Between the two reads that cloud
    // environment goes: C then gets both, and the two picks cannot both hold there. No list
    // of the profile's accounts changes, so only what the decision does tells it.
    let (body, code) = decide_json(&home, &["--use", &pick_api, "--use", &pick_tests, "-n"]);
    assert_eq!(
        code, 0,
        "no clash while the cloud environment is there: {body:#}"
    );
    let changed = home.clone();
    let mut rt = home.rt.clone();
    rt.processes = std::sync::Arc::new(ChangesOnLook {
        looks: Default::default(),
        at: 3,
        change: std::sync::Mutex::new(Some(Box::new(move || {
            cloud_api(&changed, ACCOUNT_C, "org-c", false);
        }))),
    });
    let tools = Tools::new(None, Some(rt));
    let store = page::dir(&home).display().to_string();
    let lists = |home: &claude_home::Home| {
        whole_home(home)
            .into_iter()
            .filter(|(path, _)| !path.starts_with(&store))
            .collect::<Vec<_>>()
    };
    let before = lists(&home);
    let (body, code) = respond(
        &tools,
        &[
            "claude",
            "sync",
            "decide",
            "work",
            "--json",
            "--use",
            &pick_api,
            "--use",
            &pick_tests,
            "--expect",
            &api,
            "--expect",
            &tests,
            "-y",
        ],
    );
    assert_eq!(code, 1, "{body:#}");
    assert_eq!(body["error"]["reason"], "conflict_changed", "{body:#}");
    // Nothing picked, nothing recorded or logged.
    assert!(lists(&home) == before);
    assert_eq!(cwd_of(&home, ACCOUNT_A, "Tests"), "/work/t");
    assert_eq!(cwd_of(&home, ACCOUNT_B, "Api"), "/work/b");
    assert!(page::presets(&home, ACCOUNT_C).is_empty());
    // Asked again, the clash is said as it is.
    let (body, _) = decide_json(&home, &["--use", &pick_api, "--use", &pick_tests, "-y"]);
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("start in the same folder"),
        "{body:#}"
    );
}

/// Where the environment `name` of `account` starts.
#[cfg(unix)]
fn cwd_of(home: &claude_home::Home, account: &str, name: &str) -> String {
    use common::page_store as page;

    page::preset(home, account, name).unwrap()["target"]["cwd"]
        .as_str()
        .unwrap()
        .to_string()
}

#[cfg(unix)]
#[test]
fn claude_sync_decide_refuses_when_the_mirror_file_cannot_be_read_since() {
    use common::page_store as page;

    let home = claude_home::Home::new();
    api_differs(&home);
    shown_api_goes_stale(&home, || {
        fs::write(page::mirror(&home), "not what the app writes").unwrap();
    });
    // Shown again and taken, the write still says why it changed nothing.
    assert_eq!(cwd_of(&home, ACCOUNT_B, "Api"), "/work/b");
}

#[cfg(unix)]
#[test]
fn a_fingerprint_stays_when_only_the_size_of_a_value_too_large_moves() {
    use common::page_store as page;

    let home = claude_home::Home::new();
    api_differs_with_c(&home, true, true);
    page::add(&home, ACCOUNT_C, page::local("c1", "Docs", "/work/docs", 7));
    page::edit(&home, ACCOUNT_C, |state| {
        state["padding"] = json!("x".repeat(chatkeep::claude::environments::MAX_JSON_BYTES));
    });
    let shown = fingerprint(&home, "env:api");
    // The app uses Docs in C: the value grows by a few bytes, and is as much too large.
    page::edit(&home, ACCOUNT_C, |state| {
        state["presets"][0]["lastUsedAt"] = json!(1_796_000_000_000u64);
    });
    assert_eq!(fingerprint(&home, "env:api"), shown);
    // The dry run still names the size the write would have.
    let pick = format!("env:api={ACCOUNT_A}");
    let (body, _) = decide_json(
        &home,
        &[
            "--use",
            &pick,
            "--expect",
            &format!("env:api={shown}"),
            "-n",
        ],
    );
    let warnings = body["results"][0]["data"]["warnings"].to_string();
    assert!(warnings.contains("bytes"), "{body:#}");
}

/// What a dry run of every choice about env:api answers now: a pick of each version, and
/// keeping them apart.
#[cfg(unix)]
fn every_choice(home: &claude_home::Home) -> Vec<Value> {
    let conflict = conflicts(home)
        .into_iter()
        .find(|conflict| conflict["key"] == "env:api")
        .unwrap();
    let mut choices: Vec<Vec<String>> = conflict["versions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|version| {
            vec![
                "--use".to_string(),
                format!("env:api={}", version["accounts"][0].as_str().unwrap()),
            ]
        })
        .collect();
    choices.push(vec!["--keep-apart".to_string(), "env:api".to_string()]);
    choices
        .iter()
        .map(|choice| {
            let args: Vec<&str> = choice
                .iter()
                .map(String::as_str)
                .chain(["--exact", "-n"])
                .collect();
            let (body, _) = decide_json(home, &args);
            json!({"results": body["results"], "error": body["error"]})
        })
        .collect()
}

#[cfg(unix)]
/// A small generator of numbers, so the changes below are many and the same on every run.
struct Numbers(u64);

#[cfg(unix)]
impl Numbers {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        (self.0 >> 33) % bound
    }
}

#[cfg(unix)]
#[test]
fn a_fingerprint_stays_only_while_every_choice_does_the_same() {
    use common::page_store as page;

    let accounts = [ACCOUNT_A, ACCOUNT_B, ACCOUNT_C];
    let names = ["Api", "Tests", "Site"];
    let folders = ["/work/a", "/work/b", "/work/q"];
    let models = ["opus", "sonnet", "haiku"];
    let mut numbers = Numbers(7);
    let mut changed = 0;
    for round in 0..24 {
        let home = claude_home::Home::new();
        api_of_c_meets_tests(&home);
        page::add(
            &home,
            ACCOUNT_A,
            page::local("a3", "Site", "/work/site", 500),
        );
        let shown = fingerprint(&home, "env:api");
        let choices = every_choice(&home);
        let account = accounts[numbers.below(3) as usize];
        let name = names[numbers.below(3) as usize];
        let what = match numbers.below(7) {
            0 => {
                page::move_to(&home, account, name, folders[numbers.below(3) as usize]);
                "move"
            }
            1 => {
                let model = models[numbers.below(3) as usize];
                page::edit(&home, account, |state| {
                    for preset in state["presets"].as_array_mut().unwrap() {
                        if preset["name"] == name {
                            preset["settings"]["modelId"] = json!(model);
                        }
                    }
                });
                "model"
            }
            2 => {
                let used = numbers.below(5000);
                page::edit(&home, account, |state| {
                    for preset in state["presets"].as_array_mut().unwrap() {
                        if preset["name"] == name {
                            preset["lastUsedAt"] = json!(used);
                        }
                    }
                });
                "last used"
            }
            3 => {
                cloud_api(&home, account, "org", numbers.below(2) == 0);
                "cloud"
            }
            4 => {
                page::add(
                    &home,
                    account,
                    page::local(
                        &format!("n{round}"),
                        "Docs",
                        folders[numbers.below(3) as usize],
                        1,
                    ),
                );
                "add"
            }
            5 => {
                let members = ["cccc", "aaaa", "bbbb"];
                let first = numbers.below(3) as usize;
                let order: Vec<String> = (0..3)
                    .map(|at| members[(first + at) % 3].to_string())
                    .collect();
                chatkeep::claude::sync::set_profile(&home.rt, "work", &order).unwrap();
                "profile order"
            }
            _ => {
                page::edit(&home, account, |state| {
                    state["presets"]
                        .as_array_mut()
                        .unwrap()
                        .retain(|preset| preset["name"] != name);
                });
                "delete"
            }
        };
        let now = conflicts(&home)
            .into_iter()
            .find(|conflict| conflict["key"] == "env:api")
            .map(|conflict| conflict["fingerprint"].as_str().unwrap().to_string());
        if now.as_deref() == Some(shown.as_str()) {
            assert_eq!(
                every_choice(&home),
                choices,
                "round {round}: {what} {name} in {account} left the fingerprint as it was"
            );
        } else {
            changed += 1;
        }
    }
    // The changes are no sham: some of them change what a choice does.
    assert!(changed > 0);
}

#[cfg(unix)]
#[test]
fn claude_sync_decide_refuses_when_an_unreadable_account_can_be_read_since() {
    use common::page_store as page;

    let home = claude_home::Home::new();
    api_differs_with_c(&home, true, false);
    // C is opened once in the app: it has a key, with no environment, and would get Api.
    shown_api_goes_stale(&home, || {
        page::put_state(&home, ACCOUNT_C, json!({"presets": []}))
    });
    // Taken as shown again, the pick reaches C.
    assert!(page::preset(&home, ACCOUNT_C, "Api").is_some());
}

#[cfg(unix)]
#[test]
fn claude_sync_decide_refuses_when_an_account_joins_the_profile_since() {
    use common::page_store as page;

    let home = claude_home::Home::new();
    api_differs_with_c(&home, false, true);
    shown_api_goes_stale(&home, || set_work(&home, true));
    assert!(page::preset(&home, ACCOUNT_C, "Api").is_some());
}

#[cfg(unix)]
#[test]
fn claude_sync_decide_refuses_when_a_readable_account_cannot_be_read_since() {
    use common::page_store as page;

    let home = claude_home::Home::new();
    api_differs_with_c(&home, true, true);
    shown_api_goes_stale(&home, || {
        page::put_text(&home, ACCOUNT_C, "not what the page writes")
    });
}

#[cfg(unix)]
#[test]
fn claude_sync_decide_refuses_when_an_account_leaves_the_profile_since() {
    let home = claude_home::Home::new();
    api_differs_with_c(&home, true, true);
    shown_api_goes_stale(&home, || set_work(&home, false));
}

#[cfg(unix)]
#[test]
fn claude_sync_decide_refuses_when_a_neighbour_a_pick_overwrites_changed_its_values() {
    use common::page_store as page;

    let home = claude_home::Home::new();
    two_accounts(&home);
    let preset = |id: &str, name: &str, cwd: &str, model: &str| {
        json!({"id": id, "name": name, "createdAt": 1000, "lastUsedAt": 1000,
            "target": {"kind": "local", "cwd": cwd}, "settings": {"modelId": model}})
    };
    page::create(
        &home,
        &[
            (ACCOUNT_A, vec![preset("a1", "Api", "/work/a", "opus")]),
            (
                ACCOUNT_B,
                vec![
                    preset("b1", "Api", "/work/b", "haiku"),
                    preset("b2", "Tests", "/work/a", "sonnet"),
                ],
            ),
        ],
    );
    assert_eq!(conflicts(&home)[0]["also_changes"], json!(["Tests"]));
    shown_api_goes_stale(&home, || {
        page::edit(&home, ACCOUNT_B, |state| {
            state["presets"][1]["settings"]["modelId"] = json!("fast");
        });
    });
}

/// The processes as the fake home has them, and once, on look number `at`, a change made by
/// `change` first: so a change can land between two reads a command makes.
#[cfg(unix)]
struct ChangesOnLook {
    looks: std::sync::atomic::AtomicUsize,
    at: usize,
    change: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

#[cfg(unix)]
impl chatkeep::cursor::process::ProcessSource for ChangesOnLook {
    fn processes(&self) -> anyhow::Result<Vec<chatkeep::cursor::process::ProcessInfo>> {
        let look = self.looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        if look == self.at
            && let Some(change) = self.change.lock().unwrap().take()
        {
            change();
        }
        Ok(Vec::new())
    }
}

#[cfg(unix)]
#[test]
fn claude_sync_decide_refuses_when_the_store_changes_between_its_two_reads() {
    use common::page_store as page;

    let home = std::sync::Arc::new(claude_home::Home::new());
    api_differs(&home);
    let shown = fingerprint(&home, "env:api");
    let expect = format!("env:api={shown}");
    let pick = format!("env:api={ACCOUNT_A}");
    // A decide looks at the processes twice for its first plan (the app, then whether the
    // storage is free) and then reads the store again for the plan of what it writes. B's
    // Site changes right then: no part of Api, so the fingerprint checked on the first read
    // still holds, and only the second read sees it.
    let changed = home.clone();
    let mut rt = home.rt.clone();
    rt.processes = std::sync::Arc::new(ChangesOnLook {
        looks: Default::default(),
        at: 3,
        change: std::sync::Mutex::new(Some(Box::new(move || {
            page::move_to(&changed, ACCOUNT_B, "Site", "/work/elsewhere");
        }))),
    });
    let tools = Tools::new(None, Some(rt));
    let (body, _) = respond(
        &tools,
        &[
            "claude", "sync", "decide", "work", "--json", "--use", &pick, "--expect", &expect, "-y",
        ],
    );
    assert_eq!(body["error"]["reason"], "conflict_changed", "{body:#}");
    // Only the change made in between is there: Api is not picked anywhere.
    assert_eq!(
        page::preset(&home, ACCOUNT_B, "Api").unwrap()["target"]["cwd"],
        "/work/b"
    );
    assert_eq!(
        page::preset(&home, ACCOUNT_B, "Site").unwrap()["target"]["cwd"],
        "/work/elsewhere"
    );
    // Without the change in between the same run goes through.
    let (body, code) = decide_json(&home, &["--use", &pick, "--expect", &expect, "-y"]);
    assert_eq!(code, 0, "{body:#}");
}

/// The files a sync writes about a profile: its records, the log, what it remembers about
/// the lists the app left. A read must leave all of them as they are.
fn sync_records(home: &claude_home::Home) -> Vec<(String, Option<Vec<u8>>)> {
    let dir = &home.rt.layout.chatkeep_home;
    [
        "sync.json",
        "sync-tasks.json",
        "sync-environments.json",
        "sync-log.jsonl",
        "sync-held.json",
    ]
    .iter()
    .map(|name| (name.to_string(), fs::read(dir.join(name)).ok()))
    .collect()
}

/// The `items` row of profile `work` for the chat, task or environment `key`.
fn item_of<'a>(body: &'a Value, list: &str, key: &str) -> &'a Value {
    body["results"][0]["data"]["profiles"][0][list]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["key"] == key)
        .unwrap_or_else(|| panic!("no {key} in {list}: {body:#}"))
}

/// A scheduled task as the desktop app stores it.
fn scheduled(id: &str, enabled: bool) -> Value {
    json!({
        "id": id,
        "displayName": format!("Task {id}"),
        "cronExpression": "0 12 * * *",
        "enabled": enabled,
        "filePath": format!("/home/.claude/scheduled-tasks/{id}/SKILL.md"),
        "createdAt": 1_794_492_187_360u64,
        "lastRunAt": "2026-11-27T11:09:30.230Z",
        "cwd": "/home/app",
        "permissionMode": "default",
    })
}

fn write_task_list(dir: &Path, tasks: &[Value], at: u64) {
    let file = dir.join("scheduled-tasks.json");
    fs::write(&file, json!({"scheduledTasks": tasks}).to_string()).unwrap();
    fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(at))
        .unwrap();
}

#[test]
fn claude_sync_items_lists_every_chat_and_task_with_its_state() {
    let mut home = claude_home::Home::new();
    two_accounts(&home);
    let (member_a, member_b) = (format!("{ACCOUNT_A}/org-a"), format!("{ACCOUNT_B}/org-b"));
    let lists = home.rt.layout.desktop_sessions_dir().unwrap();
    let (a_dir, b_dir) = (
        lists.join(ACCOUNT_A).join("org-a"),
        lists.join(ACCOUNT_B).join("org-b"),
    );
    // A runs Mail; B runs the app's own import of it. News runs in both, and A's copy moved
    // to the cloud, so the app keeps it switched off there.
    let mut twin = scheduled("mail-imported", true);
    twin["importedFrom"] = json!(format!("code:{member_a}:mail"));
    let mut cloud = scheduled("news", false);
    cloud["migratedToRemoteAt"] = json!("2026-11-29T10:00:00.000Z");
    cloud["migratedToRemote"] = json!({"triggerId": "trig_1", "via": "sweep"});
    write_task_list(&a_dir, &[scheduled("mail", true), cloud], 100);
    write_task_list(&b_dir, &[twin, scheduled("news", true)], 200);
    let tools = Tools::new(None, Some(home.rt.clone()));

    // The two entries of the chat differ: the next sync brings them in step.
    let before = sync_records(&home);
    let files = home.snapshot();
    let body = ok(&tools, &["claude", "sync", "items", "--json"]);
    assert_eq!(body["command"], "claude sync items");
    assert_eq!(sync_records(&home), before, "a read writes no record");
    assert_eq!(home.snapshot(), files, "a read changes no list");
    let profile = &body["results"][0]["data"]["profiles"][0];
    assert_eq!(profile["name"], "work");
    assert_eq!(profile["error"], Value::Null);
    assert_eq!(profile["accounts"], json!([member_a, member_b]));
    let chat = item_of(&body, "chats", claude_home::SESSION);
    assert_eq!(chat["kind"], "chat");
    assert_eq!(chat["status"], "ready");
    assert_eq!(chat["waits"], json!([]));
    assert_eq!(
        chat["folder"],
        json!(home.root.join("app").to_string_lossy())
    );
    assert!(chat["changed_at"].as_str().unwrap().ends_with('Z'));
    assert_eq!(
        chat["accounts"],
        json!([
            {"account": member_a, "state": "listed"},
            {"account": member_b, "state": "listed"},
        ])
    );

    ok(&tools, &["claude", "sync", "--json", "-y"]);
    let body = ok(&tools, &["claude", "sync", "items", "work", "--json"]);
    let chat = item_of(&body, "chats", claude_home::SESSION);
    assert_eq!(chat["status"], "in_sync");
    // B's title is newer than A's when both were written in the same second: whichever
    // won, both accounts now show it.
    assert!(chat["title"].as_str().unwrap().starts_with("Chat "));

    // The app's own import stays where it is: the twin is left alone, and the account that
    // runs it counts as holding the original.
    let twin = item_of(&body, "tasks", "task:mail-imported");
    assert_eq!(twin["status"], "left_alone");
    assert_eq!(twin["imported_from"], "task:mail");
    let mail = item_of(&body, "tasks", "task:mail");
    assert_eq!(mail["status"], "in_sync");
    assert_eq!(mail["imported_from"], Value::Null);
    assert_eq!(
        mail["accounts"],
        json!([
            {"account": member_a, "state": "listed", "enabled": true, "cloud_linked": false},
            {"account": member_b, "state": "imported", "enabled": null, "cloud_linked": false},
        ])
    );
    assert_eq!(
        mail["schedule"],
        json!({"cron": "0 12 * * *", "fire_at": null})
    );
    assert_eq!(mail["enabled"], true);
    assert_eq!(mail["last_run"], "2026-11-27T11:09:30Z");
    assert_eq!(mail["changed_at"], Value::Null);
    // Switched on in B, kept off in A while A's copy is linked to the cloud: nothing to do.
    let news = item_of(&body, "tasks", "task:news");
    assert_eq!(news["status"], "in_sync");
    assert_eq!(news["enabled"], true);
    assert_eq!(
        news["accounts"],
        json!([
            {"account": member_a, "state": "listed", "enabled": false, "cloud_linked": true},
            {"account": member_b, "state": "listed", "enabled": true, "cloud_linked": false},
        ])
    );

    // The app is open with B and A renames the chat: the change for B waits for the app.
    home.app_open_with(ACCOUNT_B, "org-b");
    for item in fs::read_dir(&a_dir).unwrap().flatten() {
        if item.file_name().to_string_lossy().starts_with("local_") {
            let mut entry: Value =
                serde_json::from_str(&fs::read_to_string(item.path()).unwrap()).unwrap();
            entry["title"] = json!("Renamed in A");
            fs::write(item.path(), entry.to_string()).unwrap();
        }
    }
    let tools = Tools::new(None, Some(home.rt.clone()));
    let body = ok(&tools, &["claude", "sync", "items", "--json"]);
    let chat = item_of(&body, "chats", claude_home::SESSION);
    assert_eq!(chat["status"], "waits");
    assert_eq!(chat["waits"], json!(["app_open"]));
    assert_eq!(chat["title"], "Renamed in A");
    // The same as `pending` counts.
    let pending = ok(&tools, &["claude", "sync", "pending", "--json"]);
    assert_eq!(
        pending["results"][0]["data"]["profiles"][0]["waiting"][0]["reason"],
        "app_open"
    );

    // Once the app is quit, the next sync makes it.
    home.running(Vec::new());
    let tools = Tools::new(None, Some(home.rt.clone()));
    let body = ok(&tools, &["claude", "sync", "items", "--json"]);
    assert_eq!(
        item_of(&body, "chats", claude_home::SESSION)["status"],
        "ready"
    );
    ok(&tools, &["claude", "sync", "--json", "-y"]);

    // A deletes the chat: it waits for a decision.
    for item in fs::read_dir(&a_dir).unwrap().flatten() {
        if item.file_name().to_string_lossy().starts_with("local_") {
            fs::remove_file(item.path()).unwrap();
        }
    }
    let body = ok(&tools, &["claude", "sync", "items", "--json"]);
    let chat = item_of(&body, "chats", claude_home::SESSION);
    assert_eq!(chat["status"], "to_decide");
    assert_eq!(chat["waits"], json!([]));
    assert_eq!(
        chat["accounts"],
        json!([
            {"account": member_a, "state": "missing"},
            {"account": member_b, "state": "listed"},
        ])
    );
    // Kept after that decision, it is in step: A keeps it out on purpose.
    ok(
        &tools,
        &[
            "claude",
            "sync",
            "decide",
            "work",
            "--keep",
            claude_home::SESSION,
            "--json",
            "-y",
        ],
    );
    let body = ok(&tools, &["claude", "sync", "items", "--json"]);
    assert_eq!(
        item_of(&body, "chats", claude_home::SESSION)["status"],
        "in_sync"
    );

    // A profile that cannot be read says why, with empty lists.
    fs::remove_dir_all(&a_dir).unwrap();
    let body = ok(&tools, &["claude", "sync", "items", "--json"]);
    let profile = &body["results"][0]["data"]["profiles"][0];
    assert!(
        profile["error"].as_str().unwrap().contains("no chat list"),
        "{profile:#}"
    );
    assert_eq!(profile["accounts"], json!([member_a, member_b]));
    for list in ["chats", "tasks", "environments"] {
        assert_eq!(profile[list], json!([]), "{list}");
    }
    // A profile that does not exist is an error, as for `pending`.
    failed(&tools, &["claude", "sync", "items", "nope", "--json"]);
}

/// The desktop app's page storage is only written on Unix.
#[cfg(unix)]
#[test]
fn claude_sync_items_lists_every_environment_with_its_state() {
    use common::page_store as page;

    let mut home = claude_home::Home::new();
    two_accounts(&home);
    let (member_a, member_b) = (format!("{ACCOUNT_A}/org-a"), format!("{ACCOUNT_B}/org-b"));
    let mut api = page::local("a1", "Api", "/work/a", 3000);
    api["target"]["additionalFolders"] = json!(["/work/lib"]);
    page::create(
        &home,
        &[
            (
                ACCOUNT_A,
                vec![api, page::local("a2", "Site", "/work/site", 5000)],
            ),
            (
                ACCOUNT_B,
                vec![
                    page::local("b1", "Api", "/work/b", 2000),
                    page::local("b2", "Site", "/work/site", 7000),
                ],
            ),
        ],
    );
    let tools = Tools::new(None, Some(home.rt.clone()));
    ok(&tools, &["claude", "sync", "--json", "-y"]);

    // Api differs and was never agreed on: it waits for a choice, and the version used last
    // is the one shown.
    let body = ok(&tools, &["claude", "sync", "items", "--json"]);
    let env = item_of(&body, "environments", "env:api");
    assert_eq!(env["kind"], "environment");
    assert_eq!(env["status"], "to_decide");
    assert_eq!(env["title"], "Api");
    assert_eq!(env["environment"]["cwd"], "/work/a");
    assert_eq!(env["environment"]["folders"], json!(["/work/lib"]));
    assert_eq!(
        env["accounts"],
        json!([
            {"account": member_a, "state": "listed"},
            {"account": member_b, "state": "differs"},
        ])
    );
    let site = item_of(&body, "environments", "env:site");
    assert_eq!(site["status"], "in_sync");
    assert_eq!(site["environment"]["cwd"], "/work/site");

    // Kept apart, it stays so while no version changes.
    ok(
        &tools,
        &[
            "claude",
            "sync",
            "decide",
            "work",
            "--keep-apart",
            "env:api",
            "--json",
            "-y",
        ],
    );
    let body = ok(&tools, &["claude", "sync", "items", "--json"]);
    assert_eq!(
        item_of(&body, "environments", "env:api")["status"],
        "kept_apart"
    );

    // A moves Site while the app is open: the change waits until the app is quit.
    page::move_to(&home, ACCOUNT_A, "Site", "/work/site-next");
    home.running(vec![claude_home::process(7, claude_home::DESKTOP_APP)]);
    let tools = Tools::new(None, Some(home.rt.clone()));
    let before = sync_records(&home);
    let body = ok(&tools, &["claude", "sync", "items", "--json"]);
    assert_eq!(sync_records(&home), before, "a read writes no record");
    let site = item_of(&body, "environments", "env:site");
    assert_eq!(site["status"], "waits");
    assert_eq!(site["waits"], json!(["environments"]));
    assert_eq!(site["environment"]["cwd"], "/work/site-next");
    assert_eq!(
        site["accounts"],
        json!([
            {"account": member_a, "state": "listed"},
            {"account": member_b, "state": "differs"},
        ])
    );
}

/// The desktop app's page storage is only written on Unix.
#[cfg(unix)]
#[test]
fn claude_sync_items_shows_a_renamed_environment_once_under_its_new_name() {
    use common::page_store as page;

    let home = claude_home::Home::new();
    two_accounts(&home);
    let (member_a, member_b) = (format!("{ACCOUNT_A}/org-a"), format!("{ACCOUNT_B}/org-b"));
    page::create(
        &home,
        &[
            (ACCOUNT_A, vec![page::local("a1", "Api", "/work/api", 2000)]),
            (ACCOUNT_B, vec![page::local("b1", "Api", "/work/api", 3000)]),
        ],
    );
    let tools = Tools::new(None, Some(home.rt.clone()));
    ok(&tools, &["claude", "sync", "--json", "-y"]);
    let body = ok(&tools, &["claude", "sync", "items", "--json"]);
    assert_eq!(
        item_of(&body, "environments", "env:api")["renamed_from"],
        Value::Null
    );

    // A renames it: the next sync renames it in B too. One row says so.
    page::rename(&home, ACCOUNT_A, "Api", "Backend");
    let body = ok(&tools, &["claude", "sync", "items", "--json"]);
    let keys: Vec<&Value> = body["results"][0]["data"]["profiles"][0]["environments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| &item["key"])
        .collect();
    assert_eq!(keys, [&json!("env:backend")]);
    let env = item_of(&body, "environments", "env:backend");
    assert_eq!(env["status"], "ready");
    assert_eq!(env["renamed_from"], "env:api");
    assert_eq!(
        env["accounts"],
        json!([
            {"account": member_a, "state": "listed"},
            {"account": member_b, "state": "differs"},
        ])
    );
    ok(&tools, &["claude", "sync", "--json", "-y"]);
    let body = ok(&tools, &["claude", "sync", "items", "--json"]);
    let env = item_of(&body, "environments", "env:backend");
    assert_eq!(env["status"], "in_sync");
    assert_eq!(env["renamed_from"], Value::Null);
}

/// The desktop app's page storage is only written on Unix.
#[cfg(unix)]
#[test]
fn claude_sync_items_says_when_the_environments_cannot_be_read() {
    use common::page_store as page;

    let home = claude_home::Home::new();
    two_accounts(&home);
    let tools = Tools::new(None, Some(home.rt.clone()));
    // No store at all: no environments, and nothing to explain.
    let body = ok(&tools, &["claude", "sync", "items", "--json"]);
    let profile = &body["results"][0]["data"]["profiles"][0];
    assert_eq!(profile["environments_error"], Value::Null);
    assert_eq!(profile["environments"], json!([]));

    page::create(
        &home,
        &[
            (ACCOUNT_A, vec![page::local("a1", "Api", "/work/api", 2000)]),
            (ACCOUNT_B, vec![page::local("b1", "Api", "/work/api", 3000)]),
        ],
    );
    page::make_unknown(&home);
    let body = ok(&tools, &["claude", "sync", "items", "--json"]);
    let profile = &body["results"][0]["data"]["profiles"][0];
    assert!(
        profile["environments_error"]
            .as_str()
            .unwrap()
            .contains("form this chatkeep does not know"),
        "{profile:#}"
    );
    assert_eq!(profile["environments"], json!([]));
    let text = items_text(&home);
    assert!(text.contains("Environments cannot be read"), "{text}");
}

/// What `chatkeep claude sync items work` prints.
fn items_text(home: &claude_home::Home) -> String {
    let command = chatkeep::cli::Cli::parse_from(["chatkeep", "claude", "sync", "items", "work"])
        .command
        .unwrap();
    match chatkeep::claude_cmd::perform(&home.rt, command).unwrap() {
        chatkeep::cli::Outcome::Text { text, .. } => text,
        _ => panic!("sync items answers with text"),
    }
}

#[test]
fn claude_sync_items_in_a_terminal_writes_nothing() {
    let home = claude_home::Home::new();
    two_accounts(&home);
    // Claude Code wrote down B's e-mail address: the column shows it, and the address book
    // is not written for that.
    home.config(json!({"oauthAccount": {
        "accountUuid": ACCOUNT_B,
        "emailAddress": "b@example.test",
    }}));
    let book = chatkeep::claude::identity::book_path(&home.rt.layout.chatkeep_home);
    assert!(!book.exists());
    let before = sync_records(&home);
    let files = home.snapshot();
    let text = items_text(&home);
    assert!(text.contains("b@example.test"), "{text}");
    assert!(!book.exists(), "the text form wrote the address book");
    assert_eq!(sync_records(&home), before);
    assert_eq!(home.snapshot(), files);
}

#[test]
fn claude_sync_items_in_a_terminal_shows_one_table_per_kind() {
    let home = claude_home::Home::new();
    two_accounts(&home);
    let tools = Tools::new(None, Some(home.rt.clone()));
    ok(&tools, &["claude", "sync", "--json", "-y"]);
    let command = chatkeep::cli::Cli::parse_from(["chatkeep", "claude", "sync", "items", "work"])
        .command
        .unwrap();
    let text = match chatkeep::claude_cmd::perform(&home.rt, command).unwrap() {
        chatkeep::cli::Outcome::Text { text, .. } => text,
        _ => panic!("sync items answers with text"),
    };
    assert!(text.contains("Chats in work"), "{text}");
    assert!(text.contains("in sync"), "{text}");
    assert!(
        text.contains("aaaaaaaa") && text.contains("bbbbbbbb"),
        "{text}"
    );
    assert!(!text.contains("Scheduled tasks in work"), "{text}");
}

#[test]
fn claude_ls_of_one_project_lists_its_sessions() {
    let home = claude_home::Home::new();
    let app = home.folder("app");
    home.session(&app, claude_home::SESSION);
    let tools = Tools::new(None, Some(home.rt.clone()));
    let body = ok(&tools, &["ls", "--json", &text(&app)]);
    let detail = &body["results"][0]["data"]["details"][0];
    let project = &detail["project"];
    assert_eq!(project["tool"], "claude");
    assert_eq!(project["kind"], "project");
    assert_eq!(project["path"], text(&app));
    assert_eq!(project["chats"], 1);
    assert_eq!(project["subagents"], 1);
    assert_eq!(project["last_active"], detail["last_active"]);
    assert!(project["last_active"].as_str().unwrap().ends_with('Z'));
    let session = &detail["chats"][0];
    assert_eq!(session["id"], claude_home::SESSION);
    assert_eq!(session["title"], "Work");
    assert_eq!(session["subagents"], 1);
    assert!(session["updated_at"].as_str().unwrap().ends_with('Z'));
    assert!(session["tokens"]["input"].is_u64());

    let body = ok(&tools, &["ls", "--json"]);
    let row = &body["results"][0]["data"]["projects"][0];
    assert_eq!(row["path"], text(&app));
    assert_eq!(row["last_active"], session["updated_at"]);
}

/// A Claude Code project for `folder` and a Cursor workspace for the same folder, with Cursor
/// open or closed as `probe` says.
fn both_tools(
    home: &claude_home::Home,
    folder: &Path,
    probe: Arc<dyn chatkeep::engine::Probe>,
) -> (Home, Tools) {
    let cursor = cursor_home();
    write_folder_workspace(&cursor.layout, "hash-one", folder);
    let mut rt = runtime(&cursor.layout, false, false);
    rt.cwd = home.root.clone();
    rt.probe = probe;
    let tools = Tools::new(Some(rt), Some(home.rt.clone()));
    (cursor, tools)
}

/// After Claude Code's part, an open Cursor leaves `queue_args` that queue only Cursor's part:
/// `--tool cursor` goes before the `--`, so the positionals stay what they were.
#[test]
fn queue_args_of_a_half_done_command_keep_its_positionals() {
    let home = claude_home::Home::new();
    let old = home.root.join("old");
    let new = home.folder("new");
    home.session(&old, claude_home::SESSION);
    let (_cursor, tools) = both_tools(&home, &old, Arc::new(FixedProbe(true)));

    let (body, code) = failed(
        &tools,
        &["--json", "mv", "-y", "--", &text(&old), &text(&new)],
    );
    assert_eq!(code, 75);
    assert_eq!(body["error"]["kind"], "tool_running");
    assert_eq!(body["results"][0]["tool"], "claude");
    let queued = json!(["mv", "-y", "--tool", "cursor", "--", text(&old), text(&new)]);
    assert_eq!(body["error"]["queue_args"], queued);

    // A fresh pair of homes: the mv above already moved Claude Code's project.
    let home = claude_home::Home::new();
    let old = home.folder("app");
    home.session(&old, claude_home::SESSION);
    let (_cursor, tools) = both_tools(&home, &old, Arc::new(FixedProbe(true)));
    let all = home.folder("all");
    let (body, _) = failed(
        &tools,
        &["--json", "combine", "-y", "--", &text(&all), &text(&old)],
    );
    assert_eq!(body["results"][0]["tool"], "claude");
    assert_eq!(body["error"]["kind"], "tool_running");
    let queue_args: Vec<String> =
        serde_json::from_value(body["error"]["queue_args"].clone()).unwrap();
    assert_eq!(
        queue_args,
        [
            "combine",
            "-y",
            "--tool",
            "cursor",
            "--",
            &text(&all),
            &text(&old)
        ]
    );
    match chatkeep::queue_cmd::parse_command(&queue_args).unwrap() {
        chatkeep::cli::Command::Combine(args) => {
            assert_eq!(args.common.tool, Some(chatkeep::cli::Tool::Cursor));
            assert_eq!(args.sources, [text(&old)]);
        }
        other => panic!("expected combine, got {other:?}"),
    }
}

#[test]
fn queue_execute_stores_only_cursors_part_before_the_double_dash() {
    let home = claude_home::Home::new();
    let old = home.root.join("old");
    let new = home.folder("new");
    home.session(&old, claude_home::SESSION);
    let (cursor, closed) = both_tools(&home, &old, Arc::new(FixedProbe(false)));
    ok(
        &closed,
        &[
            "--json",
            "queue",
            "add",
            "--",
            "mv",
            "-y",
            "--",
            &text(&old),
            &text(&new),
        ],
    );

    // Closed when the queue and the entry are checked, open when Cursor's part runs.
    let (_, opening) = {
        let mut rt = runtime(&cursor.layout, false, false);
        rt.cwd = home.root.clone();
        rt.probe = Arc::new(OpensAfter::new(2));
        ((), Tools::new(Some(rt), Some(home.rt.clone())))
    };
    let (body, code) = failed(&opening, &["queue", "execute", "-y", "--json"]);
    assert_eq!(code, 75);
    assert_eq!(body["error"]["queue_args"], Value::Null);
    let entry = &body["results"][0]["data"]["entries"][0];
    assert_eq!(entry["status"], "blocked");
    assert_eq!(entry["results"][0]["title"], "Move (Claude Code)");

    let body = ok(&closed, &["queue", "list", "--json"]);
    assert_eq!(
        body["results"][0]["data"]["entries"][0]["argv"],
        json!(["mv", "-y", "--tool", "cursor", "--", text(&old), text(&new)])
    );
    assert_eq!(body["results"][0]["data"]["entries"][0]["tool"], "cursor");
}

/// What the command log holds, as `history --json` shows it: command and arguments.
fn logged(tools: &Tools) -> Vec<(String, Vec<String>)> {
    let body = ok(tools, &["history", "--json"]);
    body["results"][0]["data"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            (
                entry["command"].as_str().unwrap().to_string(),
                serde_json::from_value(entry["args"].clone()).unwrap(),
            )
        })
        .collect()
}

#[test]
fn json_runs_log_the_writes_a_text_run_logs() {
    let home = cursor_home();
    two_workspaces(&home);
    let mut rt = runtime(&home.layout, false, false);
    rt.index = Some(Config::new(Arc::new(NoRefresh)));
    let tools = Tools::new(Some(rt), None);

    ok(&tools, &["cursor", "cache", "scan", "-n", "--json"]);
    ok(&tools, &["ls", "--json"]);
    assert!(logged(&tools).is_empty());
    ok(&tools, &["cursor", "cache", "scan", "--json"]);
    assert_eq!(
        logged(&tools),
        [("cursor cache".to_string(), vec!["scan".to_string()])]
    );
}
