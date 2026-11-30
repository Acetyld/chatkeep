//! Two-way sync of the desktop app's chat lists between accounts, on a fake home.

mod common;

use chatkeep::claude::sync;
use chatkeep::cli::{Cli, Tools, dispatch_with, help_request};
use clap::Parser;
use common::claude_home::*;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const A: &str = "aaaaaaaa-1111-4111-8111-111111111111";
const B: &str = "bbbbbbbb-2222-4222-8222-222222222222";
const C: &str = "cccccccc-3333-4333-8333-333333333333";
const THIRD: &str = "33333333-3333-4333-8333-333333333333";
const DESKTOP_APP: &str = "/Applications/Claude.app/Contents/MacOS/Claude";

fn cli(home: &Home, args: &[&str]) -> anyhow::Result<()> {
    let tools = Tools::new(None, Some(home.rt.clone()));
    let argv = std::iter::once("chatkeep").chain(args.iter().copied());
    dispatch_with(Cli::parse_from(argv), &tools)
}

/// Set the title of an entry and the time it was changed, in seconds since 1970.
fn retitle(file: &Path, title: &str, at: u64) {
    let mut json: Value = serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap();
    json["title"] = json!(title);
    fs::write(file, json.to_string()).unwrap();
    touch(file, at);
}

fn touch(file: &Path, at: u64) {
    fs::File::options()
        .write(true)
        .open(file)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(at))
        .unwrap();
}

fn titles(home: &Home, account: &str, org: &str) -> Vec<(String, String)> {
    let mut found: Vec<(String, String)> = home
        .desktop_entries(account, org)
        .iter()
        .map(|entry| {
            (
                entry["cliSessionId"].as_str().unwrap().to_string(),
                entry["title"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    found.sort();
    found
}

/// Accounts A and B in profile `work`: A lists two chats, B lists one of them and one more.
fn two_accounts(home: &Home) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let app = home.folder("app");
    for id in [SESSION, OTHER, THIRD] {
        home.session(&app, id);
    }
    let a_one = home.desktop_entry(A, "org-a", "one", SESSION, &app);
    let a_two = home.desktop_entry(A, "org-a", "two", OTHER, &app);
    let b_two = home.desktop_entry(B, "org-b", "two", OTHER, &app);
    let b_three = home.desktop_entry(B, "org-b", "three", THIRD, &app);
    for (file, at) in [(&a_one, 100), (&a_two, 100), (&b_two, 100), (&b_three, 100)] {
        touch(file, at);
    }
    home.signed_in(B);
    sync::set_profile(&home.rt, "work", &["aaaa".to_string(), "bbbb".to_string()]).unwrap();
    (a_one, a_two, b_two, b_three)
}

fn run(home: &Home, remove: bool) -> chatkeep::engine::Report {
    let config = sync::load(&home.rt.layout.chatkeep_home).unwrap();
    let profile = &config.profiles["work"];
    let plan = sync::plan(&home.rt, "work", profile).unwrap();
    sync::execute(&home.rt, &plan, remove, "manual").unwrap()
}

#[test]
fn sync_gives_every_account_every_chat() {
    let home = Home::new();
    two_accounts(&home);
    let report = run(&home, false);
    assert_eq!(report.applied.len(), 2, "{:?}", report.applied);
    let all = vec![
        (SESSION.to_string(), "Chat one".to_string()),
        (OTHER.to_string(), "Chat two".to_string()),
        (THIRD.to_string(), "Chat three".to_string()),
    ];
    let mut expected = all.clone();
    expected.sort();
    assert_eq!(titles(&home, A, "org-a"), expected);
    assert_eq!(titles(&home, B, "org-b"), expected);
    // What an account owns is not handed to the other one.
    let added = home
        .desktop_entries(B, "org-b")
        .into_iter()
        .find(|entry| entry["cliSessionId"] == json!(SESSION))
        .unwrap();
    assert!(added.get("bridgeSessionIds").is_none());
    assert!(added.get("remoteMcpServersConfig").is_none());

    // In step now: a second run has nothing to do.
    let again = run(&home, false);
    assert!(again.applied.is_empty(), "{:?}", again.applied);
}

#[test]
fn the_entry_that_changed_last_decides_the_title() {
    let home = Home::new();
    let (_, a_two, b_two, _) = two_accounts(&home);
    run(&home, false);
    retitle(&a_two, "Renamed in A", 200);
    retitle(&b_two, "Renamed in B, later", 300);
    run(&home, false);
    let title = |account: &str, org: &str| {
        titles(&home, account, org)
            .into_iter()
            .find(|(chat, _)| chat == OTHER)
            .unwrap()
            .1
    };
    assert_eq!(title(A, "org-a"), "Renamed in B, later");
    assert_eq!(title(B, "org-b"), "Renamed in B, later");
    // The updated entry keeps its own name and what its account owns.
    let updated: Value = serde_json::from_str(&fs::read_to_string(&a_two).unwrap()).unwrap();
    assert_eq!(updated["sessionId"], json!("local_two"));
    assert_eq!(updated["bridgeSessionIds"], json!(["session_remote"]));
    // And the time of the entry it came from, so it does not count as a newer change.
    assert_eq!(
        fs::metadata(&a_two).unwrap().modified().unwrap(),
        SystemTime::UNIX_EPOCH + Duration::from_secs(300)
    );
    assert!(run(&home, false).applied.is_empty());
}

#[test]
fn a_deleted_chat_is_never_added_back_and_only_removed_after_a_yes() {
    let home = Home::new();
    let (a_one, ..) = two_accounts(&home);
    run(&home, false);
    fs::remove_file(&a_one).unwrap();

    // Without a yes: A does not get it back, B keeps it, and the report says it waits.
    let report = run(&home, false);
    assert!(report.applied.is_empty(), "{:?}", report.applied);
    assert!(
        report
            .warnings
            .iter()
            .any(|line| line.contains("1 chat was deleted in one account")),
        "{:?}",
        report.warnings
    );
    assert_eq!(titles(&home, A, "org-a").len(), 2);
    assert_eq!(titles(&home, B, "org-b").len(), 3);
    // Still waiting on the next run.
    assert!(run(&home, false).applied.is_empty());

    // With a yes it leaves B too, and stays gone.
    let report = run(&home, true);
    assert_eq!(report.applied.len(), 1, "{:?}", report.applied);
    assert!(report.applied[0].starts_with("remove 1 chat"));
    assert_eq!(titles(&home, B, "org-b").len(), 2);
    assert!(run(&home, false).applied.is_empty());
    assert_eq!(titles(&home, A, "org-a").len(), 2);
    // The transcript itself is untouched.
    assert!(
        home.session_ids(&home.root.join("app"))
            .contains(&SESSION.to_string())
    );
}

#[test]
fn changes_to_the_account_the_app_is_open_with_wait() {
    let mut home = Home::new();
    let (_, a_two, b_two, _) = two_accounts(&home);
    run(&home, false);
    home.running(vec![process(7, DESKTOP_APP)]);
    retitle(&a_two, "Renamed in A", 500);

    // B is signed in and the app is open: its entry is left alone for now.
    let report = run(&home, false);
    assert!(report.applied.is_empty(), "{:?}", report.applied);
    assert!(
        report
            .warnings
            .iter()
            .any(|line| line.contains("1 change waits"))
    );
    let waiting: Value = serde_json::from_str(&fs::read_to_string(&b_two).unwrap()).unwrap();
    assert_eq!(waiting["title"], json!("Chat two"));

    // A new chat can still be added to it: the app only has to be restarted to show it.
    let app = home.root.join("app");
    home.session(&app, "44444444-4444-4444-8444-444444444444");
    home.desktop_entry(
        A,
        "org-a",
        "four",
        "44444444-4444-4444-8444-444444444444",
        &app,
    );
    let report = run(&home, false);
    assert_eq!(report.applied.len(), 1, "{:?}", report.applied);
    assert_eq!(titles(&home, B, "org-b").len(), 4);

    // Once the app is closed, the update lands.
    home.running(Vec::new());
    run(&home, false);
    let updated: Value = serde_json::from_str(&fs::read_to_string(&b_two).unwrap()).unwrap();
    assert_eq!(updated["title"], json!("Renamed in A"));
}

#[test]
fn chats_without_a_transcript_are_not_handed_on() {
    let home = Home::new();
    two_accounts(&home);
    home.desktop_entry(
        A,
        "org-a",
        "ghost",
        "99999999-9999-4999-8999-999999999999",
        Path::new("/gone"),
    );
    let report = run(&home, false);
    assert!(
        report
            .warnings
            .iter()
            .any(|line| line.contains("skipped 1 chat: no transcript"))
    );
    assert_eq!(titles(&home, B, "org-b").len(), 3);
}

#[test]
fn a_dry_run_changes_nothing_and_remembers_nothing() {
    let mut home = Home::new();
    two_accounts(&home);
    home.rt.dry_run = true;
    let before = home.snapshot();
    let state = fs::read(sync::config_path(&home.rt.layout.chatkeep_home)).unwrap();
    let report = run(&home, false);
    assert_eq!(report.applied.len(), 2);
    assert!(home.snapshot() == before, "the dry run changed files");
    assert_eq!(
        fs::read(sync::config_path(&home.rt.layout.chatkeep_home)).unwrap(),
        state
    );
}

#[test]
fn profiles_keep_groups_of_accounts_apart() {
    let home = Home::new();
    two_accounts(&home);
    let app = home.root.join("app");
    home.desktop_entry(C, "org-c", "private", THIRD, &app);
    home.desktop_entry(C, "org-other", "x", THIRD, &app);
    let set = |name: &str, specs: &[&str]| {
        let specs: Vec<String> = specs.iter().map(|spec| spec.to_string()).collect();
        sync::set_profile(&home.rt, name, &specs).map_err(|err| format!("{err:#}"))
    };
    assert!(
        set("solo", &["aaaa"])
            .unwrap_err()
            .contains("at least two different accounts")
    );
    assert!(
        set("solo", &["aaaa", "aaaa"])
            .unwrap_err()
            .contains("at least two")
    );
    assert!(
        set("watch", &["aaaa", "bbbb"])
            .unwrap_err()
            .contains("cannot name a profile")
    );
    assert!(
        set("bad name", &["aaaa", "bbbb"])
            .unwrap_err()
            .contains("letters, digits")
    );
    assert!(
        set("x", &["aaaa", "zzzz"])
            .unwrap_err()
            .contains("has no account zzzz")
    );
    assert!(
        set("x", &["cccc", "aaaa"])
            .unwrap_err()
            .contains("several organizations")
    );
    // An account syncs in one profile only.
    assert!(
        set("private", &["aaaa", "cccc/org-c"])
            .unwrap_err()
            .contains("already syncs in profile work")
    );

    // Only the accounts of the profile are touched.
    run(&home, false);
    assert_eq!(home.desktop_entries(C, "org-c").len(), 1);

    assert!(sync::remove_profile(&home.rt, "work").unwrap());
    assert!(!sync::remove_profile(&home.rt, "work").unwrap());
    let config = sync::load(&home.rt.layout.chatkeep_home).unwrap();
    let err = sync::selected(&config, None).unwrap_err();
    assert!(format!("{err:#}").contains("no sync profile exists yet"));
}

#[test]
fn the_watcher_syncs_when_a_list_changes_and_only_then() {
    let home = Home::new();
    let (_, a_two, ..) = two_accounts(&home);
    let mut last = String::new();
    let first = sync::watch_round(&home.rt, None, &mut last)
        .unwrap()
        .unwrap();
    assert_eq!(first.applied.len(), 2);
    assert!(
        sync::watch_round(&home.rt, None, &mut last)
            .unwrap()
            .is_none()
    );

    retitle(&a_two, "Renamed", 900);
    let after = sync::watch_round(&home.rt, None, &mut last)
        .unwrap()
        .unwrap();
    assert_eq!(after.applied.len(), 1, "{:?}", after.applied);
    assert!(
        sync::watch_round(&home.rt, None, &mut last)
            .unwrap()
            .is_none()
    );

    // The watcher never removes: a deletion waits for a person.
    fs::remove_file(&a_two).unwrap();
    let pending = sync::watch_round(&home.rt, None, &mut last)
        .unwrap()
        .unwrap();
    assert!(pending.applied.is_empty());
    assert!(
        pending
            .warnings
            .iter()
            .any(|line| line.contains("deleted in one account"))
    );
    assert_eq!(titles(&home, B, "org-b").len(), 3);
}

#[test]
fn the_command_line_sets_up_and_runs_a_sync() {
    let home = Home::new();
    two_accounts(&home);
    sync::remove_profile(&home.rt, "work").unwrap();
    let err = cli(&home, &["claude", "sync"]).unwrap_err();
    assert!(format!("{err:#}").contains("no sync profile exists yet"));

    cli(&home, &["claude", "sync", "set", "work", "aaaa", "bbbb"]).unwrap();
    cli(&home, &["claude", "sync", "profiles"]).unwrap();
    cli(&home, &["claude", "sync", "-n"]).unwrap();
    assert_eq!(titles(&home, A, "org-a").len(), 2);
    cli(&home, &["claude", "sync", "work"]).unwrap();
    assert_eq!(titles(&home, A, "org-a").len(), 3);
    assert_eq!(titles(&home, B, "org-b").len(), 3);
    let err = cli(&home, &["claude", "sync", "nope"]).unwrap_err();
    assert!(format!("{err:#}").contains("no sync profile named nope"));
    cli(&home, &["claude", "sync", "rm", "work"]).unwrap();

    // `claude sync` runs on its own; only its action groups ask for an action.
    let args = |words: &[&str]| -> Vec<String> { words.iter().map(|w| w.to_string()).collect() };
    assert_eq!(help_request(&args(&["claude", "sync"])), None);
    assert_eq!(
        help_request(&args(&["claude", "sync", "auto"])),
        Some(args(&["claude", "sync", "auto"]))
    );
    assert_eq!(help_request(&args(&["claude"])), Some(args(&["claude"])));
}

#[test]
fn the_sync_log_says_which_chat_changed_how_and_folds_repeats() {
    let home = Home::new();
    let (_, a_two, ..) = two_accounts(&home);
    let state = home.rt.layout.chatkeep_home.clone();
    assert!(sync::read_log(&state).unwrap().is_empty());

    run(&home, false);
    let entries = sync::read_log(&state).unwrap();
    assert_eq!(entries.len(), 2);
    let added = entries.iter().find(|entry| entry.chat == SESSION).unwrap();
    assert_eq!(
        (
            added.action.as_str(),
            added.title.as_str(),
            added.source.as_str()
        ),
        ("add", "Chat one", "manual")
    );
    assert!(added.account.starts_with(B));
    assert_eq!(added.profile, "work");

    // The watcher renames the same chat three times in a row: one row, counted.
    let mut last = sync::fingerprint(&home.rt).unwrap();
    for (title, at) in [("First", 200), ("Second", 300), ("Third", 400)] {
        retitle(&a_two, title, at);
        sync::watch_round(&home.rt, None, &mut last)
            .unwrap()
            .unwrap();
    }
    sync::log_note(&state, "waiting: something").unwrap();
    sync::log_note(&state, "waiting: something").unwrap();
    let entries = sync::read_log(&state).unwrap();
    assert_eq!(entries.len(), 4, "{entries:?}");
    let renamed = &entries[2];
    assert_eq!(renamed.times, 3);
    assert_eq!(renamed.action, "update");
    assert_eq!(renamed.title, "Third");
    assert_eq!(renamed.source, "watch");
    assert_eq!(renamed.changed, ["title"]);
    assert_eq!((entries[3].action.as_str(), entries[3].times), ("note", 2));
    // Two different chats added in a row stay two lines.
    assert_eq!((entries[0].times, entries[1].times), (1, 1));

    // A half-written line is skipped.
    let before = fs::read_to_string(sync::log_path(&state)).unwrap();
    fs::write(sync::log_path(&state), format!("{{\"cut\n{before}")).unwrap();
    assert_eq!(sync::read_log(&state).unwrap().len(), 4);
    cli(&home, &["claude", "sync", "log"]).unwrap();
    cli(&home, &["claude", "sync", "log", "--last", "2"]).unwrap();
}

fn pending(home: &Home) -> Vec<sync::Pending> {
    let config = sync::load(&home.rt.layout.chatkeep_home).unwrap();
    sync::plan(&home.rt, "work", &config.profiles["work"])
        .unwrap()
        .pending()
}

/// Accounts in step, then A deletes chat one: it waits for a decision.
/// Returns the folder of B's list.
fn one_deleted_in_a(home: &Home) -> PathBuf {
    let (a_one, _, b_two, _) = two_accounts(home);
    run(home, false);
    fs::remove_file(&a_one).unwrap();
    run(home, false);
    b_two.parent().unwrap().to_path_buf()
}

#[test]
fn a_deleted_chat_waits_with_where_it_went_and_where_it_still_is() {
    let home = Home::new();
    one_deleted_in_a(&home);
    assert_eq!(
        pending(&home),
        vec![sync::Pending {
            kind: sync::Kind::Chat,
            chat: SESSION.to_string(),
            title: "Chat one".to_string(),
            deleted_in: vec![format!("{A}/org-a")],
            listed_in: vec![format!("{B}/org-b")],
            remove_waits: false,
        }]
    );
}

#[test]
fn keeping_a_deleted_chat_stops_the_question_and_never_adds_it_back() {
    let home = Home::new();
    let b_dir = one_deleted_in_a(&home);
    let choices = [(SESSION.to_string(), sync::Choice::Keep)];
    let report = sync::decide(&home.rt, "work", &choices).unwrap();
    assert_eq!(
        report.applied,
        vec!["keep 1 chat (work) in bbbbbbbb-2222-4222-8222-222222222222"]
    );
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);

    assert!(pending(&home).is_empty());
    let again = run(&home, false);
    assert!(again.applied.is_empty(), "{:?}", again.applied);
    assert!(again.warnings.is_empty(), "{:?}", again.warnings);
    assert_eq!(titles(&home, A, "org-a").len(), 2);
    assert_eq!(titles(&home, B, "org-b").len(), 3);
    let log = sync::read_log(&home.rt.layout.chatkeep_home).unwrap();
    assert!(
        log.iter()
            .any(|entry| entry.action == "keep" && entry.chat == SESSION)
    );

    // Once B deletes it too, there is nothing left to keep.
    let b_one = fs::read_dir(&b_dir)
        .unwrap()
        .flatten()
        .map(|item| item.path())
        .find(|file| fs::read_to_string(file).is_ok_and(|raw| raw.contains(SESSION)))
        .unwrap();
    fs::remove_file(b_one).unwrap();
    run(&home, false);
    let config = sync::load(&home.rt.layout.chatkeep_home).unwrap();
    assert!(config.profiles["work"].kept.is_empty());
    assert!(pending(&home).is_empty());
}

#[test]
fn putting_a_deleted_chat_back_lists_it_again_where_it_was_deleted() {
    let home = Home::new();
    one_deleted_in_a(&home);
    // A dry run says what would happen and changes nothing.
    let mut dry = home.rt.clone();
    dry.dry_run = true;
    let choices = [(SESSION[..8].to_string(), sync::Choice::Restore)];
    let planned = sync::decide(&dry, "work", &choices).unwrap();
    assert_eq!(planned.applied.len(), 1, "{:?}", planned.applied);
    assert!(planned.applied[0].starts_with("add 1 chat"));
    assert_eq!(pending(&home).len(), 1);
    assert_eq!(titles(&home, A, "org-a").len(), 2);

    let report = sync::decide(&home.rt, "work", &choices).unwrap();
    assert_eq!(report.applied, planned.applied);
    assert_eq!(titles(&home, A, "org-a").len(), 3);
    assert_eq!(titles(&home, B, "org-b").len(), 3);
    assert!(pending(&home).is_empty());
    assert!(run(&home, false).applied.is_empty());
}

#[test]
fn removing_a_deleted_chat_waits_while_the_app_is_open_with_that_account() {
    let mut home = Home::new();
    one_deleted_in_a(&home);
    home.running(vec![process(7, DESKTOP_APP)]);
    assert!(pending(&home)[0].remove_waits);
    let remove = [(SESSION.to_string(), sync::Choice::Remove)];
    let report = sync::decide(&home.rt, "work", &remove).unwrap();
    assert!(report.applied.is_empty(), "{:?}", report.applied);
    assert!(
        report
            .warnings
            .iter()
            .any(|line| line.contains("1 removal waits")),
        "{:?}",
        report.warnings
    );
    assert_eq!(titles(&home, B, "org-b").len(), 3);
    assert_eq!(pending(&home).len(), 1);

    home.running(Vec::new());
    let report = sync::decide(&home.rt, "work", &remove).unwrap();
    assert_eq!(report.applied.len(), 1, "{:?}", report.applied);
    assert!(report.applied[0].starts_with("remove 1 chat"));
    assert_eq!(titles(&home, B, "org-b").len(), 2);
    assert!(pending(&home).is_empty());
}

#[test]
fn a_decision_names_a_chat_that_waits() {
    let home = Home::new();
    one_deleted_in_a(&home);
    let unknown = [(OTHER.to_string(), sync::Choice::Remove)];
    let err = sync::decide(&home.rt, "work", &unknown).unwrap_err();
    assert!(
        format!("{err:#}").contains("waits for a decision"),
        "{err:#}"
    );
    let twice = [
        (SESSION.to_string(), sync::Choice::Remove),
        (SESSION.to_string(), sync::Choice::Keep),
    ];
    let err = sync::decide(&home.rt, "work", &twice).unwrap_err();
    assert!(
        format!("{err:#}").contains("two different decisions"),
        "{err:#}"
    );
    assert_eq!(titles(&home, B, "org-b").len(), 3);
}

#[test]
fn the_command_line_shows_and_takes_decisions() {
    let home = Home::new();
    one_deleted_in_a(&home);
    cli(&home, &["claude", "sync", "pending"]).unwrap();
    cli(&home, &["claude", "sync", "pending", "work"]).unwrap();
    assert!(cli(&home, &["claude", "sync", "decide", "work"]).is_err());
    cli(
        &home,
        &["claude", "sync", "decide", "work", "--keep", SESSION, "-n"],
    )
    .unwrap();
    assert_eq!(pending(&home).len(), 1);
    cli(
        &home,
        &[
            "claude", "sync", "decide", "work", "--remove", SESSION, "-y",
        ],
    )
    .unwrap();
    assert!(pending(&home).is_empty());
    assert_eq!(titles(&home, B, "org-b").len(), 2);
}

#[test]
fn a_kept_chat_waits_again_when_another_account_deletes_it() {
    let home = Home::new();
    let b_dir = one_deleted_in_a(&home);
    let keep = [(SESSION.to_string(), sync::Choice::Keep)];
    sync::decide(&home.rt, "work", &keep).unwrap();
    assert!(pending(&home).is_empty());

    // A lists it again (copied from B), so A no longer counts as having deleted it.
    let b_one = fs::read_dir(&b_dir)
        .unwrap()
        .flatten()
        .map(|item| item.path())
        .find(|file| fs::read_to_string(file).is_ok_and(|raw| raw.contains(SESSION)))
        .unwrap();
    let a_dir = b_dir
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join(A)
        .join("org-a");
    fs::copy(&b_one, a_dir.join("local_back.json")).unwrap();
    run(&home, false);
    let config = sync::load(&home.rt.layout.chatkeep_home).unwrap();
    assert!(config.profiles["work"].kept.is_empty());

    // Now B deletes it: that is a new deletion, and it is asked about.
    fs::remove_file(&b_one).unwrap();
    run(&home, false);
    let waiting = pending(&home);
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    assert_eq!(waiting[0].deleted_in, vec![format!("{B}/org-b")]);
    assert_eq!(waiting[0].listed_in, vec![format!("{A}/org-a")]);
}

const TASKS: &str = "scheduled-tasks.json";

/// A scheduled task as the desktop app stores it.
fn task(id: &str, cron: &str, last_run: Option<&str>) -> Value {
    let mut task = json!({
        "id": id,
        "displayName": format!("Task {id}"),
        "cronExpression": cron,
        "enabled": true,
        "filePath": format!("/home/.claude/scheduled-tasks/{id}/SKILL.md"),
        "createdAt": 1_794_492_187_360u64,
        "cwd": "/home/app",
        "permissionMode": "default",
        "notifySessionId": format!("local_notify-{id}"),
    });
    if let Some(last_run) = last_run {
        task["lastRunAt"] = json!(last_run);
    }
    task
}

/// Write an account's task list, changed at `at` seconds since 1970.
fn write_tasks(dir: &Path, tasks: &[Value], at: u64) {
    let doc = json!({
        "scheduledTasks": tasks,
        "recordedSkips": {"kept": "as it was"},
        "sundayAliasBoundaryStamped": true,
    });
    fs::write(dir.join(TASKS), serde_json::to_string_pretty(&doc).unwrap()).unwrap();
    touch(&dir.join(TASKS), at);
}

fn read_tasks(dir: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(dir.join(TASKS)).unwrap()).unwrap()
}

fn task_ids(dir: &Path) -> Vec<String> {
    read_tasks(dir)["scheduledTasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|task| task["id"].as_str().unwrap().to_string())
        .collect()
}

/// Accounts A and B in step on chats, each with a task list. Returns both list folders.
fn two_task_lists(home: &Home, a: &[Value], b: &[Value]) -> (PathBuf, PathBuf) {
    let (a_one, _, b_two, _) = two_accounts(home);
    let (a_dir, b_dir) = (
        a_one.parent().unwrap().to_path_buf(),
        b_two.parent().unwrap().to_path_buf(),
    );
    write_tasks(&a_dir, a, 200);
    write_tasks(&b_dir, b, 100);
    (a_dir, b_dir)
}

#[test]
fn a_scheduled_task_is_listed_for_every_account_of_the_profile() {
    let home = Home::new();
    let (a_dir, b_dir) = two_task_lists(&home, &[task("mail", "0 12 * * *", None)], &[]);
    let before_a = fs::read(a_dir.join(TASKS)).unwrap();

    let report = run(&home, false);
    assert!(
        report
            .applied
            .iter()
            .any(|line| line.starts_with("add 1 scheduled task (work)")),
        "{:?}",
        report.applied
    );
    assert_eq!(task_ids(&b_dir), ["mail"]);
    let added = &read_tasks(&b_dir)["scheduledTasks"][0];
    assert_eq!(added["cronExpression"], json!("0 12 * * *"));
    assert_eq!(added["permissionMode"], json!("default"));
    // The chat a task reports to belongs to the account that set it.
    assert!(added.get("notifySessionId").is_none());
    // Everything else in the list is left as it was, and A's list is not touched.
    assert_eq!(
        read_tasks(&b_dir)["recordedSkips"],
        json!({"kept": "as it was"})
    );
    assert_eq!(fs::read(a_dir.join(TASKS)).unwrap(), before_a);
    let log = sync::read_log(&home.rt.layout.chatkeep_home).unwrap();
    assert!(
        log.iter()
            .any(|entry| entry.kind == "task" && entry.chat == "task:mail")
    );

    // In step now: a second run has nothing to do.
    let again = run(&home, false);
    assert!(
        !again
            .applied
            .iter()
            .any(|line| line.contains("scheduled task")),
        "{:?}",
        again.applied
    );
}

#[test]
fn the_newest_copy_of_a_task_wins_and_the_newest_run_time_goes_everywhere() {
    let home = Home::new();
    // A changed the schedule last; B ran the task last.
    let (a_dir, b_dir) = two_task_lists(
        &home,
        &[task("mail", "0 9 * * *", Some("2026-11-26T11:00:00.000Z"))],
        &[task("mail", "0 12 * * *", Some("2026-11-27T11:00:00.000Z"))],
    );
    run(&home, false);
    for dir in [&a_dir, &b_dir] {
        let synced = &read_tasks(dir)["scheduledTasks"][0];
        assert_eq!(synced["cronExpression"], json!("0 9 * * *"), "{dir:?}");
        assert_eq!(
            synced["lastRunAt"],
            json!("2026-11-27T11:00:00.000Z"),
            "{dir:?}"
        );
        // Each account keeps the chat its own copy reports to.
        assert_eq!(synced["notifySessionId"], json!("local_notify-mail"));
    }
    assert!(
        !run(&home, false)
            .applied
            .iter()
            .any(|line| line.contains("scheduled task"))
    );
}

#[test]
fn a_task_change_for_the_account_the_app_is_open_with_waits() {
    let mut home = Home::new();
    let (_, b_dir) = two_task_lists(&home, &[task("mail", "0 12 * * *", None)], &[]);
    // B is signed in and the app is open: it keeps its task list in memory.
    home.running(vec![process(7, DESKTOP_APP)]);
    let report = run(&home, false);
    assert!(
        !report
            .applied
            .iter()
            .any(|line| line.contains("scheduled task")),
        "{:?}",
        report.applied
    );
    assert!(report.warnings.iter().any(|line| line.contains("waits")));
    assert!(task_ids(&b_dir).is_empty());

    home.running(Vec::new());
    run(&home, false);
    assert_eq!(task_ids(&b_dir), ["mail"]);
}

#[test]
fn a_deleted_task_waits_for_a_decision_like_a_chat() {
    let home = Home::new();
    let both = [
        task("mail", "0 12 * * *", None),
        task("backup", "0 3 * * *", None),
    ];
    let (a_dir, b_dir) = two_task_lists(&home, &both, &both);
    run(&home, false);
    // A deletes both tasks.
    write_tasks(&a_dir, &[], 300);

    let report = run(&home, false);
    assert!(
        report
            .warnings
            .iter()
            .any(|line| line.contains("2 scheduled tasks were deleted in one account")),
        "{:?}",
        report.warnings
    );
    assert!(task_ids(&a_dir).is_empty());
    assert_eq!(task_ids(&b_dir).len(), 2);
    let waiting = pending(&home);
    assert_eq!(waiting.len(), 2, "{waiting:?}");
    assert!(waiting.iter().all(|item| item.kind == sync::Kind::Task));
    assert_eq!(waiting[0].chat, "task:backup");
    assert_eq!(waiting[0].title, "Task backup");
    assert_eq!(waiting[0].deleted_in, vec![format!("{A}/org-a")]);

    // Keep one where it is, put the other back.
    let choices = [
        ("task:backup".to_string(), sync::Choice::Keep),
        ("task:mail".to_string(), sync::Choice::Restore),
    ];
    let report = sync::decide(&home.rt, "work", &choices).unwrap();
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert_eq!(task_ids(&a_dir), ["mail"]);
    assert_eq!(task_ids(&b_dir).len(), 2);
    assert!(pending(&home).is_empty());
    let again = run(&home, false);
    assert!(again.applied.is_empty(), "{:?}", again.applied);
    assert!(again.warnings.is_empty(), "{:?}", again.warnings);
    assert_eq!(task_ids(&a_dir), ["mail"]);
}

#[test]
fn removing_a_deleted_task_takes_it_from_the_other_account_only() {
    let home = Home::new();
    let both = [
        task("mail", "0 12 * * *", None),
        task("backup", "0 3 * * *", None),
    ];
    let (a_dir, b_dir) = two_task_lists(&home, &both, &both);
    run(&home, false);
    write_tasks(&a_dir, &[task("backup", "0 3 * * *", None)], 300);
    run(&home, false);

    let remove = [("task:mail".to_string(), sync::Choice::Remove)];
    let report = sync::decide(&home.rt, "work", &remove).unwrap();
    assert_eq!(
        report.applied,
        vec![format!("remove 1 scheduled task (work) -> {B}")]
    );
    assert_eq!(task_ids(&b_dir), ["backup"]);
    assert_eq!(task_ids(&a_dir), ["backup"]);
    assert_eq!(
        read_tasks(&b_dir)["recordedSkips"],
        json!({"kept": "as it was"})
    );
    assert!(pending(&home).is_empty());
    assert!(run(&home, false).applied.is_empty());
}

#[test]
fn an_account_without_a_readable_task_list_is_left_alone() {
    let home = Home::new();
    let (a_dir, b_dir) = two_task_lists(&home, &[task("mail", "0 12 * * *", None)], &[]);
    run(&home, false);
    assert_eq!(task_ids(&b_dir), ["mail"]);

    // A's list is half written: nothing counts as deleted there, and B keeps its task.
    fs::write(a_dir.join(TASKS), "{ \"scheduledTasks\": [").unwrap();
    let report = run(&home, false);
    assert!(
        report
            .warnings
            .iter()
            .any(|line| line.contains("scheduled tasks of") && line.contains("left alone")),
        "{:?}",
        report.warnings
    );
    assert!(pending(&home).is_empty());
    assert_eq!(task_ids(&b_dir), ["mail"]);

    // A never had a list at all: the same.
    fs::remove_file(a_dir.join(TASKS)).unwrap();
    run(&home, false);
    assert!(pending(&home).is_empty());
    assert_eq!(task_ids(&b_dir), ["mail"]);
    assert!(!a_dir.join(TASKS).exists());
}

#[test]
fn a_dry_run_leaves_the_task_lists_alone() {
    let home = Home::new();
    let (_, b_dir) = two_task_lists(&home, &[task("mail", "0 12 * * *", None)], &[]);
    let mut dry = home.rt.clone();
    dry.dry_run = true;
    let config = sync::load(&dry.layout.chatkeep_home).unwrap();
    let plan = sync::plan(&dry, "work", &config.profiles["work"]).unwrap();
    let report = sync::execute(&dry, &plan, false, "manual").unwrap();
    assert!(
        report
            .applied
            .iter()
            .any(|line| line.contains("scheduled task"))
    );
    assert!(task_ids(&b_dir).is_empty());
}

#[test]
fn the_copy_that_changed_wins_even_when_another_list_was_written_later() {
    let home = Home::new();
    let same = [task("mail", "0 12 * * *", Some("2026-11-26T11:00:00.000Z"))];
    let (a_dir, b_dir) = two_task_lists(&home, &same, &same);
    run(&home, false);

    // The schedule is changed under A. Later the app runs the task under B and writes B's
    // whole list again, with the old schedule in it.
    write_tasks(
        &a_dir,
        &[task("mail", "0 9 * * *", Some("2026-11-26T11:00:00.000Z"))],
        300,
    );
    write_tasks(
        &b_dir,
        &[task("mail", "0 12 * * *", Some("2026-11-27T11:00:00.000Z"))],
        400,
    );
    run(&home, false);
    for dir in [&a_dir, &b_dir] {
        let synced = &read_tasks(dir)["scheduledTasks"][0];
        assert_eq!(synced["cronExpression"], json!("0 9 * * *"), "{dir:?}");
        assert_eq!(
            synced["lastRunAt"],
            json!("2026-11-27T11:00:00.000Z"),
            "{dir:?}"
        );
    }
    // A list never gets an older time than it had.
    let time = |dir: &Path| fs::metadata(dir.join(TASKS)).unwrap().modified().unwrap();
    assert!(time(&a_dir) >= SystemTime::UNIX_EPOCH + Duration::from_secs(300));
    assert!(time(&b_dir) >= SystemTime::UNIX_EPOCH + Duration::from_secs(400));
    assert!(run(&home, false).applied.is_empty());
}

#[test]
fn a_kept_task_stays_kept_while_the_deleting_account_cannot_be_read() {
    let home = Home::new();
    let one = [task("mail", "0 12 * * *", None)];
    let (a_dir, b_dir) = two_task_lists(&home, &one, &one);
    run(&home, false);
    write_tasks(&a_dir, &[], 300);
    run(&home, false);
    let keep = [("task:mail".to_string(), sync::Choice::Keep)];
    sync::decide(&home.rt, "work", &keep).unwrap();
    assert!(pending(&home).is_empty());

    // A's list is half written for one sync.
    fs::write(a_dir.join(TASKS), "{").unwrap();
    run(&home, false);
    write_tasks(&a_dir, &[], 500);
    let again = run(&home, false);
    assert!(pending(&home).is_empty(), "{:?}", pending(&home));
    assert!(again.applied.is_empty(), "{:?}", again.applied);
    assert!(task_ids(&a_dir).is_empty());
    assert_eq!(task_ids(&b_dir), ["mail"]);
}

#[test]
fn a_task_is_handed_to_no_one_while_an_account_that_knew_it_cannot_be_read() {
    let home = Home::new();
    let one = [task("mail", "0 12 * * *", None)];
    let (a_dir, b_dir) = two_task_lists(&home, &one, &one);
    run(&home, false);
    // A deleted the task, and then its list cannot be read.
    fs::write(a_dir.join(TASKS), "{").unwrap();
    let report = run(&home, false);
    assert!(report.applied.is_empty(), "{:?}", report.applied);
    assert!(pending(&home).is_empty());
    assert_eq!(task_ids(&b_dir), ["mail"]);

    // Readable again and without the task: now it waits for a decision, and is not added back.
    write_tasks(&a_dir, &[], 500);
    run(&home, false);
    assert_eq!(pending(&home).len(), 1);
    assert!(task_ids(&a_dir).is_empty());
}

#[test]
fn task_records_survive_a_chatkeep_from_before_tasks_were_synced() {
    let home = Home::new();
    let one = [task("mail", "0 12 * * *", None)];
    let (a_dir, b_dir) = two_task_lists(&home, &one, &one);
    run(&home, false);
    write_tasks(&a_dir, &[], 300);
    run(&home, false);
    assert_eq!(pending(&home).len(), 1);

    // The file older versions read and rewrite holds nothing about tasks.
    let chatkeep = &home.rt.layout.chatkeep_home;
    let old_file = sync::config_path(chatkeep);
    let raw = fs::read_to_string(&old_file).unwrap();
    assert!(!raw.contains("task:"), "{raw}");
    assert!(sync::tasks_path(chatkeep).is_file());
    // An old version rewrites it from what it knows: only the accounts and their chats.
    let mut old: Value = serde_json::from_str(&raw).unwrap();
    old["profiles"]["work"]
        .as_object_mut()
        .unwrap()
        .remove("kept");
    fs::write(&old_file, serde_json::to_string_pretty(&old).unwrap()).unwrap();

    // The deleted task still waits and is not added back.
    run(&home, false);
    assert_eq!(pending(&home).len(), 1);
    assert!(task_ids(&a_dir).is_empty());
    assert_eq!(task_ids(&b_dir), ["mail"]);
}
