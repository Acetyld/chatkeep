//! Two-way sync of the desktop app's chat lists between accounts, on a fake home.

mod common;

use chatkeep::claude::sync;
use chatkeep::cli::{Cli, Tools, dispatch_with, help_request};
use clap::Parser;
use common::claude_home::*;
use serde_json::{Value, json};
use std::collections::BTreeSet;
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
    let before = chrono::Utc::now() - chrono::Duration::milliseconds(1);
    run(&home, false);
    // The new schedule goes to B, and the newest run time to both, as the app keeps run
    // times for a new cron. B counts missed runs from now on.
    for dir in [&a_dir, &b_dir] {
        let synced = &read_tasks(dir)["scheduledTasks"][0];
        assert_eq!(synced["cronExpression"], json!("0 9 * * *"), "{dir:?}");
        assert_eq!(
            synced["lastRunAt"],
            json!("2026-11-27T11:00:00.000Z"),
            "{dir:?}"
        );
    }
    floor_at_least(&first_task(&b_dir), before);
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

fn cron(dir: &Path) -> Value {
    read_tasks(dir)["scheduledTasks"][0]["cronExpression"].clone()
}

/// What `chatkeep claude sync pending work` prints.
fn pending_text(home: &Home) -> String {
    let command = Cli::parse_from(["chatkeep", "claude", "sync", "pending", "work"])
        .command
        .unwrap();
    match chatkeep::claude_cmd::perform(&home.rt, command).unwrap() {
        chatkeep::cli::Outcome::Text { text, .. } => text,
        _ => panic!("sync pending answers with text"),
    }
}

#[test]
fn the_words_about_what_waits_cover_scheduled_tasks() {
    let home = Home::new();
    let one = [task("mail", "0 12 * * *", None)];
    let (a_dir, _) = two_task_lists(&home, &one, &one);
    run(&home, false);
    let none = pending_text(&home);
    assert!(
        none.contains("work: nothing waits for a decision"),
        "{none}"
    );

    write_tasks(&a_dir, &[], 300);
    run(&home, false);
    let waiting = pending_text(&home);
    assert!(waiting.contains("Task mail (scheduled task)"), "{waiting}");
    assert!(waiting.contains("task:mail"), "{waiting}");
    let twice = [
        ("task:mail".to_string(), sync::Choice::Keep),
        ("task:mail".to_string(), sync::Choice::Restore),
    ];
    let err = sync::decide(&home.rt, "work", &twice).unwrap_err();
    assert_eq!(format!("{err:#}"), "task:mail got two different decisions");
}

#[test]
fn an_account_that_joins_takes_the_task_as_the_profile_has_it() {
    let home = Home::new();
    let noon = [task("mail", "0 12 * * *", None)];
    let (a_dir, b_dir) = two_task_lists(&home, &noon, &noon);
    run(&home, false);
    // The schedule is changed under A and reaches B: the profile agrees on 09:00 now.
    write_tasks(&a_dir, &[task("mail", "0 9 * * *", None)], 300);
    run(&home, false);
    assert_eq!(cron(&b_dir), json!("0 9 * * *"));

    // C still lists the task as it was when C last synced with this profile, and joins again.
    let app = home.root.join("app");
    let c_dir = home
        .desktop_entry(C, "org-c", "own", THIRD, &app)
        .parent()
        .unwrap()
        .to_path_buf();
    write_tasks(&c_dir, &noon, 50);
    sync::add_to_profile(&home.rt, "work", &["cccc".to_string()]).unwrap();
    run(&home, false);
    for dir in [&a_dir, &b_dir, &c_dir] {
        assert_eq!(cron(dir), json!("0 9 * * *"), "{dir:?}");
    }
    assert!(run(&home, false).applied.is_empty());
}

#[test]
fn an_account_that_joins_while_the_app_is_open_with_it_still_takes_the_profiles_task() {
    let mut home = Home::new();
    let noon = [task("mail", "0 12 * * *", None)];
    let (a_dir, b_dir) = two_task_lists(&home, &noon, &noon);
    run(&home, false);
    write_tasks(&a_dir, &[task("mail", "0 9 * * *", None)], 300);
    run(&home, false);

    // C joins while the app is open with it, so its copy from before waits to be replaced.
    let app = home.root.join("app");
    let c_dir = home
        .desktop_entry(C, "org-c", "own", THIRD, &app)
        .parent()
        .unwrap()
        .to_path_buf();
    write_tasks(&c_dir, &noon, 50);
    home.signed_in(C);
    home.running(vec![process(7, DESKTOP_APP)]);
    sync::add_to_profile(&home.rt, "work", &["cccc".to_string()]).unwrap();
    run(&home, false);
    assert_eq!(cron(&c_dir), json!("0 12 * * *"));

    // The task runs under C, so the app writes C's list once more. Then the app is quit.
    let ran = task("mail", "0 12 * * *", Some("2026-11-28T11:00:00.000Z"));
    write_tasks(&c_dir, &[ran], 600);
    home.running(Vec::new());
    run(&home, false);
    for dir in [&a_dir, &b_dir, &c_dir] {
        assert_eq!(cron(dir), json!("0 9 * * *"), "{dir:?}");
    }
}

#[test]
fn a_change_made_while_an_account_could_not_be_read_wins_once_it_can() {
    let home = Home::new();
    let noon = [task("mail", "0 12 * * *", None)];
    let (a_dir, b_dir) = two_task_lists(&home, &noon, &noon);
    run(&home, false);

    // A's list cannot be read for one sync, and meanwhile the schedule is changed under B.
    fs::write(a_dir.join(TASKS), "{").unwrap();
    write_tasks(&b_dir, &[task("mail", "0 9 * * *", None)], 300);
    run(&home, false);
    assert_eq!(cron(&b_dir), json!("0 9 * * *"));

    // A's list can be read again and holds the task as A last agreed to it. The app wrote it
    // last, but only B changed the task.
    write_tasks(&a_dir, &noon, 400);
    run(&home, false);
    for dir in [&a_dir, &b_dir] {
        assert_eq!(cron(dir), json!("0 9 * * *"), "{dir:?}");
    }
}

#[test]
fn every_organization_of_the_account_the_app_is_open_with_waits() {
    let mut home = Home::new();
    let app = home.folder("app");
    home.session(&app, THIRD);
    let folder = |org: &str, name: &str| {
        home.desktop_entry(C, org, name, THIRD, &app)
            .parent()
            .unwrap()
            .to_path_buf()
    };
    let (open, other) = (folder("org-c", "one"), folder("org-other", "two"));
    write_tasks(&open, &[task("mail", "0 12 * * *", None)], 200);
    write_tasks(&other, &[], 100);
    let specs = ["cccc/org-c".to_string(), "cccc/org-other".to_string()];
    sync::set_profile(&home.rt, "orgs", &specs).unwrap();
    // The app is open with C; which of its organizations is open is not known.
    home.signed_in(C);
    home.running(vec![process(7, DESKTOP_APP)]);
    let sync_orgs = |home: &Home| {
        let config = sync::load(&home.rt.layout.chatkeep_home).unwrap();
        let plan = sync::plan(&home.rt, "orgs", &config.profiles["orgs"]).unwrap();
        sync::execute(&home.rt, &plan, false, "manual").unwrap()
    };
    let report = sync_orgs(&home);
    assert!(
        report
            .warnings
            .iter()
            .any(|line| line.contains("for the account the desktop app is open with")),
        "{:?}",
        report.warnings
    );
    assert!(task_ids(&other).is_empty());

    home.running(Vec::new());
    sync_orgs(&home);
    assert_eq!(task_ids(&other), ["mail"]);
}

#[test]
fn task_changes_wait_while_the_app_is_open_and_its_account_cannot_be_told() {
    let mut home = Home::new();
    let (_, b_dir) = two_task_lists(&home, &[task("mail", "0 12 * * *", None)], &[]);
    // The app is open, but which account it holds cannot be read from its settings right now.
    home.running(vec![process(7, DESKTOP_APP)]);
    let settings = home
        .rt
        .layout
        .desktop_dir
        .clone()
        .unwrap()
        .join("config.json");
    fs::write(&settings, "{ \"lastKnownAcc").unwrap();
    let report = run(&home, false);
    assert!(
        !report
            .applied
            .iter()
            .any(|line| line.contains("scheduled task")),
        "{:?}",
        report.applied
    );
    assert!(task_ids(&b_dir).is_empty());

    home.signed_in(A);
    run(&home, false);
    assert_eq!(task_ids(&b_dir), ["mail"]);
}

#[test]
fn a_task_change_survives_a_sync_that_found_its_list_half_written() {
    let mut home = Home::new();
    let noon = [task("mail", "0 12 * * *", None)];
    let (a_dir, b_dir) = two_task_lists(&home, &noon, &noon);
    run(&home, false);

    // The app is open with A, and the schedule is changed there. A sync reads A's list while
    // the app is still writing it.
    home.signed_in(A);
    home.running(vec![process(7, DESKTOP_APP)]);
    fs::write(a_dir.join(TASKS), "{ \"scheduledTasks\": [").unwrap();
    run(&home, false);
    // The app is done writing: the change reaches B.
    write_tasks(&a_dir, &[task("mail", "0 9 * * *", None)], 500);
    run(&home, false);
    assert_eq!(cron(&b_dir), json!("0 9 * * *"));

    home.running(Vec::new());
    run(&home, false);
    for dir in [&a_dir, &b_dir] {
        assert_eq!(cron(dir), json!("0 9 * * *"), "{dir:?}");
    }
}

#[test]
fn a_task_list_the_app_opened_after_the_plan_is_left_alone() {
    let mut home = Home::new();
    let (_, b_dir) = two_task_lists(&home, &[task("mail", "0 12 * * *", None)], &[]);
    // The plan is made while the app is closed. Before it is carried out (a person answers a
    // question in between), the app opens with B and reads B's list.
    let config = sync::load(&home.rt.layout.chatkeep_home).unwrap();
    let plan = sync::plan(&home.rt, "work", &config.profiles["work"]).unwrap();
    home.running(vec![process(7, DESKTOP_APP)]);
    let report = sync::execute(&home.rt, &plan, false, "manual").unwrap();
    assert!(
        !report
            .applied
            .iter()
            .any(|line| line.contains("scheduled task")),
        "{:?}",
        report.applied
    );
    assert!(
        report.warnings.iter().any(|line| line.contains("waits")),
        "{:?}",
        report.warnings
    );
    assert!(task_ids(&b_dir).is_empty());

    home.running(Vec::new());
    run(&home, false);
    assert_eq!(task_ids(&b_dir), ["mail"]);
}

fn scan_floor(dir: &Path) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    let floor = read_tasks(dir)["scheduledTasks"][0]["missedRunScanFloor"].clone();
    let floor = floor.as_str()?;
    assert!(floor.ends_with('Z'), "{floor}");
    Some(chrono::DateTime::parse_from_rfc3339(floor).unwrap())
}

#[test]
fn a_copied_task_does_not_catch_up_old_runs_in_the_account_it_is_copied_to() {
    let home = Home::new();
    let ran = task("mail", "0 12 * * *", Some("2026-11-20T11:00:00.000Z"));
    let (a_dir, b_dir) = two_task_lists(&home, &[ran], &[]);
    let before_a = fs::read(a_dir.join(TASKS)).unwrap();
    let before = chrono::Utc::now() - chrono::Duration::milliseconds(1);
    run(&home, false);
    // The app runs one missed run when it opens a list, counted from this floor on.
    let floor = scan_floor(&b_dir).expect("the copy has a floor");
    assert!(floor >= before, "{floor} is before {before}");
    assert!(floor <= chrono::Utc::now());
    // The account the task came from keeps its own list as it was.
    assert_eq!(fs::read(a_dir.join(TASKS)).unwrap(), before_a);
    assert!(run(&home, false).applied.is_empty());

    // A floor of its own is no change of the task: the schedule changed under A still wins.
    // B gets the new schedule and keeps its own floor, as it is later than now.
    write_tasks(
        &a_dir,
        &[task("mail", "0 9 * * *", Some("2026-11-20T11:00:00.000Z"))],
        900,
    );
    let mut later = read_tasks(&b_dir)["scheduledTasks"][0].clone();
    later["missedRunScanFloor"] = json!("2099-01-01T00:00:00.000Z");
    write_tasks(&b_dir, &[later], 1000);
    run(&home, false);
    assert_eq!(cron(&a_dir), json!("0 9 * * *"));
    assert_eq!(cron(&b_dir), json!("0 9 * * *"));
    assert_eq!(
        read_tasks(&b_dir)["scheduledTasks"][0]["missedRunScanFloor"],
        json!("2099-01-01T00:00:00.000Z")
    );
    assert_eq!(scan_floor(&a_dir), None);
}

#[test]
fn a_task_the_app_would_not_take_is_never_written_to_a_list() {
    let home = Home::new();
    let good = task("mail", "0 12 * * *", None);
    let mut mode = task("mode", "0 1 * * *", None);
    mode["permissionMode"] = json!("everything");
    let mut carried = task("carried", "0 2 * * *", None);
    carried["permissionModeCarried"] = json!(false);
    let mut run_time = task("runtime", "0 3 * * *", None);
    run_time["lastRunAt"] = json!("yesterday");
    let mut created = task("created", "0 4 * * *", None);
    created["createdAt"] = json!("1794492187360");
    let named = task("Mail Copy", "0 5 * * *", None);
    let (_, b_dir) = two_task_lists(&home, &[good, mode, carried, run_time, created, named], &[]);
    let report = run(&home, false);
    // The app takes any text as a run time, and sets a carried permission mode that is not
    // `true` aside without failing: those two are copied.
    let mut ids = task_ids(&b_dir);
    ids.sort();
    assert_eq!(ids, ["carried", "mail", "runtime"]);
    for (id, field) in [
        ("mode", "permissionMode"),
        ("created", "createdAt"),
        ("Mail Copy", "id"),
    ] {
        assert!(
            report.warnings.iter().any(|line| line
                == &format!(
                    "scheduled task Task {id} is not copied: the desktop app would not take its {field}"
                )),
            "{id}: {:?}",
            report.warnings
        );
    }
}

#[test]
fn a_run_time_the_app_would_not_read_never_spreads_to_other_accounts() {
    let home = Home::new();
    let read_well = task("mail", "0 12 * * *", Some("2026-11-27T11:00:00.000Z"));
    let mut garbled = task("mail", "0 12 * * *", None);
    garbled["lastRunAt"] = json!("never");
    let (a_dir, b_dir) = two_task_lists(&home, &[read_well], &[garbled]);
    run(&home, false);
    // The app reads any text there, so B's list is one it can read. The time that is a time
    // goes to both; the other goes nowhere.
    for dir in [&a_dir, &b_dir] {
        assert_eq!(
            read_tasks(dir)["scheduledTasks"][0]["lastRunAt"],
            json!("2026-11-27T11:00:00.000Z"),
            "{dir:?}"
        );
    }
}

/// A task whose permission mode the app does not take: one such task empties the whole list.
fn unreadable_task(id: &str) -> Value {
    let mut task = task(id, "0 4 * * *", None);
    task["permissionMode"] = json!("everything");
    task
}

fn unreadable_lists(home: &Home) -> BTreeSet<String> {
    let config = sync::load(&home.rt.layout.chatkeep_home).unwrap();
    config.profiles["work"].task_unreadable.clone()
}

#[test]
fn a_task_list_the_app_cannot_read_is_left_alone_and_gets_its_tasks_back_once_it_can() {
    let home = Home::new();
    let both = [
        task("mail", "0 12 * * *", None),
        task("backup", "0 3 * * *", None),
    ];
    let (a_dir, b_dir) = two_task_lists(&home, &both, &both);
    run(&home, false);

    // A's list gets a task the app rejects, and "backup" is gone from it. B gets a new task.
    let a_now = [task("mail", "0 12 * * *", None), unreadable_task("broken")];
    write_tasks(&a_dir, &a_now, 300);
    let b_now = [
        task("mail", "0 12 * * *", None),
        task("backup", "0 3 * * *", None),
        task("news", "0 7 * * *", None),
    ];
    write_tasks(&b_dir, &b_now, 300);
    let held = fs::read(a_dir.join(TASKS)).unwrap();
    let report = run(&home, false);
    // Nothing is added to A's list or changed in it, and the sync says why.
    assert_eq!(fs::read(a_dir.join(TASKS)).unwrap(), held);
    let note = format!(
        "scheduled tasks of {A} left alone: the desktop app cannot read its task list (permissionMode of Task broken)"
    );
    assert!(report.warnings.contains(&note), "{:?}", report.warnings);
    // What A's list misses is not taken for deleted there.
    assert!(pending(&home).is_empty(), "{:?}", pending(&home));
    assert_eq!(task_ids(&b_dir), ["mail", "backup", "news"]);
    assert_eq!(
        unreadable_lists(&home),
        BTreeSet::from([format!("{A}/org-a")])
    );

    // The app shows A an empty list, and its next write saves only what it has: a new task.
    write_tasks(&a_dir, &[task("fresh", "0 8 * * *", None)], 600);
    run(&home, false);
    // The app dropped the old tasks: they come back without a question, like to an account
    // that never had them, so they do not catch up on old runs either.
    assert!(pending(&home).is_empty(), "{:?}", pending(&home));
    let mut ids = task_ids(&a_dir);
    ids.sort();
    assert_eq!(ids, ["backup", "fresh", "mail", "news"]);
    for given_back in read_tasks(&a_dir)["scheduledTasks"].as_array().unwrap() {
        if given_back["id"] != json!("fresh") {
            assert!(given_back["missedRunScanFloor"].is_string(), "{given_back}");
        }
    }
    assert!(task_ids(&b_dir).contains(&"fresh".to_string()));
    assert!(unreadable_lists(&home).is_empty());

    // From now on a task deleted in A is a deletion again.
    let without_mail: Vec<Value> = read_tasks(&a_dir)["scheduledTasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|task| task["id"] != json!("mail"))
        .cloned()
        .collect();
    write_tasks(&a_dir, &without_mail, 900);
    run(&home, false);
    let waiting = pending(&home);
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    assert_eq!(waiting[0].chat, "task:mail");
    assert_eq!(waiting[0].deleted_in, vec![format!("{A}/org-a")]);
}

#[test]
fn tasks_the_app_dropped_come_back_once_the_app_lets_go_of_the_list() {
    let mut home = Home::new();
    let one = [task("mail", "0 12 * * *", None)];
    let (a_dir, b_dir) = two_task_lists(&home, &one, &one);
    run(&home, false);
    write_tasks(
        &a_dir,
        &[task("mail", "0 12 * * *", None), unreadable_task("broken")],
        300,
    );
    run(&home, false);

    // The app opens A: it shows an empty list, saves only a new task, and holds the list.
    home.signed_in(A);
    home.running(vec![process(7, DESKTOP_APP)]);
    write_tasks(&a_dir, &[task("fresh", "0 8 * * *", None)], 600);
    run(&home, false);
    assert!(pending(&home).is_empty(), "{:?}", pending(&home));
    assert_eq!(task_ids(&a_dir), ["fresh"]);
    assert!(task_ids(&b_dir).contains(&"fresh".to_string()));
    run(&home, false);
    assert!(pending(&home).is_empty(), "{:?}", pending(&home));

    // Deleting the new task in A is a deletion like any other.
    write_tasks(&a_dir, &[], 700);
    run(&home, false);
    let waiting = pending(&home);
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    assert_eq!(waiting[0].chat, "task:fresh");

    // Once the app is quit, the task it dropped comes back to A.
    home.running(Vec::new());
    run(&home, false);
    assert_eq!(task_ids(&a_dir), ["mail"]);
}

#[test]
fn an_account_with_tasks_on_record_whose_list_cannot_be_read_is_named() {
    let home = Home::new();
    let one = [task("mail", "0 12 * * *", None)];
    let (a_dir, b_dir) = two_task_lists(&home, &one, &one);
    run(&home, false);
    // B deletes its task and A's list cannot be read: no account lists a task now.
    write_tasks(&b_dir, &[], 300);
    fs::write(a_dir.join(TASKS), "{").unwrap();
    let report = run(&home, false);
    let note = format!(
        "scheduled tasks of {A} left alone: the account has a scheduled task list that cannot be read right now"
    );
    assert!(report.warnings.contains(&note), "{:?}", report.warnings);
}

#[test]
fn the_watcher_runs_when_the_app_switches_accounts() {
    let mut home = Home::new();
    let (_, b_dir) = two_task_lists(&home, &[task("mail", "0 12 * * *", None)], &[]);
    // The app is open with B, so the task waits for B.
    home.running(vec![process(7, DESKTOP_APP)]);
    let mut last = String::new();
    sync::watch_round(&home.rt, None, &mut last)
        .unwrap()
        .unwrap();
    assert!(task_ids(&b_dir).is_empty());

    // The app switches to A: no list changes, but B's list is free now.
    home.signed_in(A);
    let round = sync::watch_round(&home.rt, None, &mut last).unwrap();
    assert!(round.is_some());
    assert_eq!(task_ids(&b_dir), ["mail"]);
}

fn help_texts(command: &clap::Command, out: &mut Vec<String>) {
    for text in [command.get_about(), command.get_long_about()]
        .into_iter()
        .flatten()
    {
        out.push(text.to_string());
    }
    for arg in command.get_arguments() {
        for text in [arg.get_help(), arg.get_long_help()].into_iter().flatten() {
            out.push(text.to_string());
        }
    }
    for sub in command.get_subcommands() {
        help_texts(sub, out);
    }
}

#[test]
fn the_words_of_the_sync_commands_cover_scheduled_tasks() {
    use clap::CommandFactory;
    let root = Cli::command();
    let claude = root.find_subcommand("claude").unwrap();
    let mut texts = Vec::new();
    help_texts(claude.find_subcommand("sync").unwrap(), &mut texts);
    let about_chats: Vec<&String> = texts.iter().filter(|text| text.contains("chat")).collect();
    assert!(!about_chats.is_empty());
    for text in about_chats {
        assert!(text.contains("task"), "{text}");
    }
    let overview = chatkeep::ui::help_text(chatkeep::ui::Theme::plain(), 200);
    assert!(!overview.contains("chat lists"), "{overview}");
    assert!(
        chatkeep::claude_cmd::WATCH_START.contains("task lists"),
        "{}",
        chatkeep::claude_cmd::WATCH_START
    );
}

#[test]
fn a_task_whose_only_copy_the_app_would_not_take_is_not_put_back() {
    let home = Home::new();
    // An id the app does not take: it leaves out that one task and reads the rest of the list.
    let one = [task("Mail Copy", "0 12 * * *", None)];
    let (a_dir, _) = two_task_lists(&home, &one, &one);
    run(&home, false);
    write_tasks(&a_dir, &[], 300);
    assert_eq!(pending(&home).len(), 1);

    let restore = [("task:Mail Copy".to_string(), sync::Choice::Restore)];
    let report = sync::decide(&home.rt, "work", &restore).unwrap();
    assert!(report.applied.is_empty(), "{:?}", report.applied);
    assert!(
        report
            .warnings
            .iter()
            .any(|line| line.contains("the desktop app would not take its id")),
        "{:?}",
        report.warnings
    );
    assert!(
        !report.warnings.iter().any(|line| line.contains("is open")),
        "{:?}",
        report.warnings
    );
    assert!(task_ids(&a_dir).is_empty());
    assert_eq!(pending(&home).len(), 1);
}

/// What the desktop app writes into a task after a run, besides the run times.
fn observed(runs: u64) -> Value {
    json!({
        "promptHash": "h", "promptSalt": "s", "observedToolsVersion": 2,
        "runsObserved": runs, "localMcpRuns": 0, "chromeRuns": 0, "computerUseRuns": 0,
        "requestFolderAccessRuns": 0, "firstRunAt": 1, "lastRunAt": 2
    })
}

fn first_task(dir: &Path) -> Value {
    read_tasks(dir)["scheduledTasks"][0].clone()
}

fn floor_at_least(task: &Value, at: chrono::DateTime<chrono::Utc>) {
    let floor = task["missedRunScanFloor"]
        .as_str()
        .unwrap_or_else(|| panic!("no scan floor: {task}"));
    let floor = chrono::DateTime::parse_from_rfc3339(floor).unwrap();
    assert!(floor >= at, "scan floor {floor} is before {at}: {task}");
}

#[test]
fn what_a_run_writes_into_a_task_is_no_change_and_stays_with_its_account() {
    let home = Home::new();
    let mut noon = task("mail", "0 12 * * *", None);
    noon["watcher"] =
        json!({"scriptPath": "/home/w.js", "mcpTools": ["mail"], "lastCursors": {"inbox": "1"}});
    let (a_dir, b_dir) = two_task_lists(&home, &[noon.clone()], &[noon.clone()]);
    run(&home, false);

    // The schedule is changed under B. Later the task runs under A, and the app writes the
    // run time, what the run used, and how far the watcher got.
    let mut edited = noon.clone();
    edited["cronExpression"] = json!("0 9 * * *");
    write_tasks(&b_dir, &[edited], 300);
    let mut ran = noon.clone();
    ran["lastRunAt"] = json!("2026-11-28T11:00:00.000Z");
    ran["lastScheduledFor"] = json!("2026-11-28T11:00:00.000Z");
    ran["observedToolUse"] = observed(1);
    ran["watcher"]["lastCursors"] = json!({"inbox": "2"});
    write_tasks(&a_dir, &[ran], 400);
    let before = chrono::Utc::now() - chrono::Duration::milliseconds(1);
    run(&home, false);

    let (a, b) = (first_task(&a_dir), first_task(&b_dir));
    assert_eq!(a["cronExpression"], json!("0 9 * * *"), "{a}");
    assert_eq!(b["cronExpression"], json!("0 9 * * *"), "{b}");
    // What a run leaves behind stays with the account it ran under.
    assert_eq!(a["observedToolUse"], observed(1));
    assert!(b.get("observedToolUse").is_none(), "{b}");
    assert_eq!(a["watcher"]["lastCursors"], json!({"inbox": "2"}));
    assert_eq!(b["watcher"]["lastCursors"], json!({"inbox": "1"}));
    // A new cron keeps the run times, as the app keeps them: the run under A counts for
    // both. A counts missed runs from now on.
    assert_eq!(a["lastRunAt"], json!("2026-11-28T11:00:00.000Z"), "{a}");
    assert_eq!(b["lastRunAt"], json!("2026-11-28T11:00:00.000Z"), "{b}");
    floor_at_least(&a, before);
    assert!(run(&home, false).applied.is_empty());
}

#[test]
fn a_one_time_task_set_to_a_new_time_gets_no_old_run_time_back() {
    let home = Home::new();
    let mut ran = task("remind", "unused", Some("2026-11-20T09:00:00.000Z"));
    ran.as_object_mut().unwrap().remove("cronExpression");
    ran["fireAt"] = json!(1_795_165_200_000u64);
    ran["lastScheduledFor"] = json!("2026-11-20T09:00:00.000Z");
    ran["enabled"] = json!(false);
    let (a_dir, b_dir) = two_task_lists(&home, &[ran.clone()], &[ran.clone()]);
    run(&home, false);
    // A new time under A: the app clears the run times, or the task would never fire.
    let mut rearmed = ran.clone();
    let object = rearmed.as_object_mut().unwrap();
    object.remove("lastRunAt");
    object.remove("lastScheduledFor");
    rearmed["fireAt"] = json!(1_796_000_000_000u64);
    rearmed["enabled"] = json!(true);
    write_tasks(&a_dir, &[rearmed], 300);
    run(&home, false);
    for dir in [&a_dir, &b_dir] {
        let now = first_task(dir);
        assert_eq!(now["fireAt"], json!(1_796_000_000_000u64), "{dir:?}");
        assert_eq!(now["enabled"], json!(true), "{dir:?}");
        assert!(now.get("lastRunAt").is_none(), "{now}");
        assert!(now.get("lastScheduledFor").is_none(), "{now}");
    }
}

#[test]
fn a_recurring_task_made_one_time_gets_no_old_run_time_back() {
    let home = Home::new();
    let mut daily = task("remind", "0 9 * * *", Some("2026-11-27T08:00:00.000Z"));
    daily["lastScheduledFor"] = json!("2026-11-27T08:00:00.000Z");
    let (a_dir, b_dir) = two_task_lists(&home, &[daily.clone()], &[daily.clone()]);
    run(&home, false);
    let mut once = daily.clone();
    let object = once.as_object_mut().unwrap();
    object.remove("cronExpression");
    object.remove("lastRunAt");
    object.remove("lastScheduledFor");
    once["fireAt"] = json!(1_796_000_000_000u64);
    write_tasks(&a_dir, &[once], 300);
    run(&home, false);
    let b = first_task(&b_dir);
    assert_eq!(b["fireAt"], json!(1_796_000_000_000u64), "{b}");
    assert!(b.get("cronExpression").is_none(), "{b}");
    assert!(b.get("lastRunAt").is_none(), "{b}");
    assert!(b.get("lastScheduledFor").is_none(), "{b}");
}

#[test]
fn a_run_started_by_hand_is_not_followed_by_an_older_scheduled_run_time() {
    let home = Home::new();
    let mut daily = task("mail", "0 12 * * *", Some("2026-11-26T11:00:00.000Z"));
    daily["lastScheduledFor"] = json!("2026-11-26T11:00:00.000Z");
    let (a_dir, b_dir) = two_task_lists(&home, &[daily.clone()], &[daily.clone()]);
    run(&home, false);
    // A run by hand under A: the app sets the run time and clears the scheduled one, so it
    // counts missed runs from that run on.
    let mut by_hand = daily.clone();
    by_hand["lastRunAt"] = json!("2026-11-27T13:00:00.000Z");
    by_hand.as_object_mut().unwrap().remove("lastScheduledFor");
    write_tasks(&a_dir, &[by_hand], 300);
    run(&home, false);
    for dir in [&a_dir, &b_dir] {
        let now = first_task(dir);
        assert_eq!(now["lastRunAt"], json!("2026-11-27T13:00:00.000Z"), "{now}");
        assert!(now.get("lastScheduledFor").is_none(), "{now}");
    }
}

#[test]
fn a_task_switched_on_elsewhere_counts_missed_runs_from_when_it_reaches_an_account() {
    let home = Home::new();
    let mut off = task("mail", "0 9 * * *", Some("2026-11-24T08:00:00.000Z"));
    off["lastScheduledFor"] = json!("2026-11-24T08:00:00.000Z");
    off["enabled"] = json!(false);
    let (a_dir, b_dir) = two_task_lists(&home, &[off.clone()], &[off.clone()]);
    run(&home, false);
    let mut on = off.clone();
    on["enabled"] = json!(true);
    on["missedRunScanFloor"] = json!("2026-11-30T15:00:00.000Z");
    write_tasks(&a_dir, &[on], 300);
    let before = chrono::Utc::now() - chrono::Duration::milliseconds(1);
    run(&home, false);
    let b = first_task(&b_dir);
    assert_eq!(b["enabled"], json!(true));
    floor_at_least(&b, before);
}

#[test]
fn a_task_list_the_app_schema_rejects_is_read_as_the_app_reads_it() {
    let home = Home::new();
    let both = [
        task("mail", "0 12 * * *", None),
        task("backup", "0 3 * * *", None),
    ];
    let (a_dir, b_dir) = two_task_lists(&home, &both, &both);
    run(&home, false);
    // An id that is not text empties the whole list for the app: nothing is deleted there.
    let mut numbered = task("x", "0 5 * * *", None);
    numbered["id"] = json!(5);
    write_tasks(&a_dir, &[task("mail", "0 12 * * *", None), numbered], 300);
    let report = run(&home, false);
    assert!(pending(&home).is_empty(), "{:?}", pending(&home));
    assert!(
        report.warnings.iter().any(|line| line.starts_with(&format!(
            "scheduled tasks of {A} left alone: the desktop app cannot read its task list"
        ))),
        "{:?}",
        report.warnings
    );

    // Each of these fails the app's own reading of a task: none of them is copied.
    let bad = |id: &str, field: &str, value: Value| {
        let mut task = task(id, "0 4 * * *", None);
        task[field] = value;
        task
    };
    let odd = [
        bad("cron", "cronExpression", json!(5)),
        bad("fire", "fireAt", json!("tomorrow")),
        bad("named", "displayName", Value::Null),
        bad("folders", "userSelectedFolders", json!(["/home", 3])),
        bad("chrome", "chromePermissionMode", json!("always")),
        bad("watch", "watcher", json!({"scriptPath": "/home/w.js"})),
        bad("worktree", "useWorktree", json!("yes")),
        // A wrong approval empties A's list for the app, but approvals stay with their
        // account: the copy goes without it.
        bad(
            "granted",
            "approvedPermissions",
            json!([{"ruleContent": "x"}]),
        ),
    ];
    let mut a_list = vec![
        task("mail", "0 12 * * *", None),
        task("backup", "0 3 * * *", None),
    ];
    a_list.extend(odd.iter().cloned());
    write_tasks(&a_dir, &a_list, 500);
    let report = run(&home, false);
    let mut ids = task_ids(&b_dir);
    ids.sort();
    assert_eq!(ids, ["backup", "granted", "mail"], "{:?}", report.warnings);
    let granted = read_tasks(&b_dir)["scheduledTasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|task| task["id"] == json!("granted"))
        .cloned()
        .unwrap();
    assert!(granted.get("approvedPermissions").is_none(), "{granted}");
    for (id, field) in [
        ("cron", "cronExpression"),
        ("fire", "fireAt"),
        ("named", "displayName"),
        ("folders", "userSelectedFolders"),
        ("chrome", "chromePermissionMode"),
        ("watch", "watcher"),
        ("worktree", "useWorktree"),
    ] {
        let title = if id == "named" {
            id.to_string()
        } else {
            format!("Task {id}")
        };
        let note = format!(
            "scheduled task {title} is not copied: the desktop app would not take its {field}"
        );
        assert!(
            report.warnings.contains(&note),
            "{note}: {:?}",
            report.warnings
        );
    }
}

#[test]
fn where_a_task_belongs_in_its_organization_is_not_copied_to_another() {
    let home = Home::new();
    let mut mail = task("mail", "0 12 * * *", None);
    mail["spaceId"] = json!("space-a");
    mail["userSelectedProjectUuids"] = json!(["project-a"]);
    mail["approvedPermissions"] = json!([{"toolName": "mcp__mail__send"}]);
    let (a_dir, b_dir) = two_task_lists(&home, &[mail.clone()], &[]);
    run(&home, false);
    let b = first_task(&b_dir);
    for field in ["spaceId", "userSelectedProjectUuids", "approvedPermissions"] {
        assert!(b.get(field).is_none(), "{field}: {b}");
    }
    // B's own space is no change, and stays B's.
    let mut own = b.clone();
    own["spaceId"] = json!("space-b");
    write_tasks(&b_dir, &[own], 900);
    run(&home, false);
    assert_eq!(first_task(&a_dir)["spaceId"], json!("space-a"));
    assert_eq!(first_task(&b_dir)["spaceId"], json!("space-b"));
    assert!(run(&home, false).applied.is_empty());
}

#[test]
fn chats_are_synced_even_when_a_task_list_cannot_be_written() {
    let home = Home::new();
    let (a_dir, b_dir) = two_task_lists(&home, &[task("mail", "0 12 * * *", None)], &[]);
    let config = sync::load(&home.rt.layout.chatkeep_home).unwrap();
    let plan = sync::plan(&home.rt, "work", &config.profiles["work"]).unwrap();
    // B's task list turns unreadable before the plan is carried out.
    fs::write(b_dir.join(TASKS), "{").unwrap();
    let report = sync::execute(&home.rt, &plan, false, "manual").unwrap();
    assert!(
        report.warnings.iter().any(|line| line
            .starts_with(&format!("scheduled tasks of {B} were not changed"))
            && line.contains("is not valid JSON")
            && line.contains("All changes were rolled back")),
        "{:?}",
        report.warnings
    );
    // The chats of this round are written all the same.
    assert_eq!(chat_count(&a_dir), 3);
    assert_eq!(chat_count(&b_dir), 3);
    assert_eq!(fs::read_to_string(b_dir.join(TASKS)).unwrap(), "{");
    assert_eq!(task_ids(&a_dir), ["mail"]);
}

#[test]
fn chats_are_synced_when_the_task_records_cannot_be_read() {
    let home = Home::new();
    let (a_dir, b_dir) = two_task_lists(&home, &[task("mail", "0 12 * * *", None)], &[]);
    let records = sync::tasks_path(&home.rt.layout.chatkeep_home);
    fs::write(&records, "{ broken").unwrap();
    let config = sync::load(&home.rt.layout.chatkeep_home).unwrap();
    let plan = sync::plan(&home.rt, "work", &config.profiles["work"]).unwrap();
    let report = sync::execute(&home.rt, &plan, false, "manual").unwrap();
    // Chats sync; tasks are left alone, the sync says why, and the file stays as it was.
    assert_eq!(chat_count(&a_dir), 3);
    assert_eq!(chat_count(&b_dir), 3);
    assert!(task_ids(&b_dir).is_empty());
    assert_eq!(task_ids(&a_dir), ["mail"]);
    assert!(
        report
            .warnings
            .iter()
            .any(|line| line.starts_with("scheduled tasks left alone:")
                && line.contains("sync-tasks.json")),
        "{:?}",
        report.warnings
    );
    assert_eq!(fs::read_to_string(&records).unwrap(), "{ broken");
    // Profile changes keep it as it is too.
    sync::remove_profile(&home.rt, "work").unwrap();
    assert_eq!(fs::read_to_string(&records).unwrap(), "{ broken");
}

/// The chat entries in an account's folder, next to its task list.
fn chat_count(dir: &Path) -> usize {
    fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("local_"))
        .count()
}

fn log_text(home: &Home) -> String {
    let command = Cli::parse_from(["chatkeep", "claude", "sync", "log", "--last", "50"])
        .command
        .unwrap();
    match chatkeep::claude_cmd::perform(&home.rt, command).unwrap() {
        chatkeep::cli::Outcome::Text { text, .. } => text,
        _ => panic!("sync log answers with text"),
    }
}

#[test]
fn the_tables_of_the_sync_say_which_rows_are_scheduled_tasks() {
    let home = Home::new();
    let (a_dir, _) = two_task_lists(&home, &[task("mail", "0 12 * * *", None)], &[]);
    run(&home, false);
    let log = log_text(&home);
    assert!(log.contains("Task mail (scheduled task)"), "{log}");
    assert!(log.contains("chat or task"), "{log}");
    write_tasks(&a_dir, &[], 300);
    run(&home, false);
    let waiting = pending_text(&home);
    assert!(waiting.contains("chat or task"), "{waiting}");
    assert!(
        chatkeep::claude_cmd::AUTO_ON_HINT.contains("scheduled tasks"),
        "{}",
        chatkeep::claude_cmd::AUTO_ON_HINT
    );
}

/// A one-time task as the app stores it: set for `fire_at`, and run at `last_run` if it ran.
fn one_time(last_run: Option<&str>, fire_at: u64) -> Value {
    let mut task = task("remind", "unused", last_run);
    task.as_object_mut().unwrap().remove("cronExpression");
    task["fireAt"] = json!(fire_at);
    if let Some(at) = last_run {
        task["lastScheduledFor"] = json!(at);
        task["enabled"] = json!(false);
    }
    task
}

#[test]
fn a_one_time_task_keeps_the_run_times_of_its_own_time_only() {
    // First sync: no agreement on record. A holds the task set to a new time, B the copy that
    // ran at the old one.
    let home = Home::new();
    let (a_dir, b_dir) = two_task_lists(
        &home,
        &[one_time(None, 1_796_000_000_000)],
        &[one_time(
            Some("2026-11-20T09:00:00.000Z"),
            1_795_165_200_000,
        )],
    );
    run(&home, false);
    for dir in [&a_dir, &b_dir] {
        let now = first_task(dir);
        assert_eq!(now["fireAt"], json!(1_796_000_000_000u64), "{now}");
        assert!(now.get("lastRunAt").is_none(), "{now}");
        assert!(now.get("lastScheduledFor").is_none(), "{now}");
    }

    // An account joins with the copy that ran at the old time: its run times stay out.
    let app = home.root.join("app");
    let c_dir = home
        .desktop_entry(C, "org-c", "own", THIRD, &app)
        .parent()
        .unwrap()
        .to_path_buf();
    write_tasks(
        &c_dir,
        &[one_time(
            Some("2026-11-20T09:00:00.000Z"),
            1_795_165_200_000,
        )],
        50,
    );
    sync::add_to_profile(&home.rt, "work", &["cccc".to_string()]).unwrap();
    run(&home, false);
    for dir in [&a_dir, &b_dir, &c_dir] {
        let now = first_task(dir);
        assert!(now.get("lastRunAt").is_none(), "{now}");
    }
}

#[test]
fn a_one_time_task_that_fired_does_not_fire_again_after_an_edit_elsewhere() {
    let home = Home::new();
    let set = one_time(None, 1_795_165_200_000);
    let both = std::slice::from_ref(&set);
    let (a_dir, b_dir) = two_task_lists(&home, both, both);
    run(&home, false);
    // It fires under A; meanwhile it gets a new name under B, written later.
    write_tasks(
        &a_dir,
        &[one_time(
            Some("2026-11-20T09:00:00.000Z"),
            1_795_165_200_000,
        )],
        300,
    );
    let mut renamed = set.clone();
    renamed["displayName"] = json!("Call the bank");
    write_tasks(&b_dir, &[renamed], 400);
    run(&home, false);
    for dir in [&a_dir, &b_dir] {
        let now = first_task(dir);
        assert_eq!(now["lastRunAt"], json!("2026-11-20T09:00:00.000Z"), "{now}");
    }
}

#[test]
fn a_task_switched_off_under_one_account_can_be_switched_on_under_another() {
    let home = Home::new();
    let on = task("mail", "0 12 * * *", None);
    let both = std::slice::from_ref(&on);
    let (a_dir, b_dir) = two_task_lists(&home, both, both);
    run(&home, false);
    let mut off = on.clone();
    off["enabled"] = json!(false);
    write_tasks(&a_dir, &[off], 300);
    run(&home, false);
    assert_eq!(first_task(&b_dir)["enabled"], json!(false));
    // Switched on again under B: a change like any other, though it brings back the copy
    // the accounts agreed on before.
    write_tasks(&b_dir, &[on], 400);
    run(&home, false);
    for dir in [&a_dir, &b_dir] {
        assert_eq!(first_task(dir)["enabled"], json!(true), "{dir:?}");
    }
}

#[test]
fn a_task_that_moved_to_the_cloud_is_not_switched_on_from_elsewhere() {
    let home = Home::new();
    let on = [task("mail", "0 12 * * *", None)];
    let (a_dir, b_dir) = two_task_lists(&home, &on, &on);
    run(&home, false);
    // The app moves the task to the cloud in A's organization and switches A's copy off.
    let mut moved = task("mail", "0 12 * * *", None);
    moved["enabled"] = json!(false);
    moved["migratedToRemoteAt"] = json!("2026-11-29T10:00:00.000Z");
    moved["migratedToRemote"] = json!({"triggerId": "trig_1", "via": "sweep"});
    write_tasks(&a_dir, &[moved], 300);
    run(&home, false);
    let b = first_task(&b_dir);
    assert_eq!(b["enabled"], json!(false), "the switch-off travels: {b}");
    // B switches it on again: A keeps it off while it is linked to the cloud.
    let mut b_on = b.clone();
    b_on["enabled"] = json!(true);
    b_on["displayName"] = json!("Mail round");
    write_tasks(&b_dir, &[b_on], 400);
    run(&home, false);
    let a = first_task(&a_dir);
    assert_eq!(a["enabled"], json!(false), "{a}");
    assert_eq!(a["displayName"], json!("Mail round"), "{a}");
    assert_eq!(first_task(&b_dir)["enabled"], json!(true));
    assert!(run(&home, false).applied.is_empty());
}

#[test]
fn a_task_listed_twice_is_read_and_written_as_the_app_uses_it() {
    let home = Home::new();
    let (a_dir, b_dir) = two_task_lists(
        &home,
        &[
            task("mail", "0 12 * * *", None),
            task("mail", "0 9 * * *", None),
        ],
        &[],
    );
    run(&home, false);
    // The app keeps the last of the two.
    assert_eq!(cron(&b_dir), json!("0 9 * * *"));
    // Removing it takes out every copy, or the first would stand again.
    write_tasks(&b_dir, &[], 300);
    run(&home, false);
    sync::decide(
        &home.rt,
        "work",
        &[("task:mail".to_string(), sync::Choice::Remove)],
    )
    .unwrap();
    assert!(task_ids(&a_dir).is_empty(), "{:?}", task_ids(&a_dir));
}

#[test]
fn a_task_whose_list_changed_after_the_plan_is_left_for_the_next_sync() {
    let home = Home::new();
    let (a_dir, b_dir) = two_task_lists(
        &home,
        &[
            task("mail", "0 12 * * *", None),
            task("news", "0 7 * * *", None),
        ],
        &[task("mail", "0 12 * * *", None)],
    );
    run(&home, false);
    // A changes both; the plan is made; then, before it is carried out, the app runs "mail"
    // under B (its copy there changes) and "news" is changed under A once more.
    write_tasks(
        &a_dir,
        &[
            task("mail", "0 9 * * *", None),
            task("news", "0 8 * * *", None),
        ],
        300,
    );
    let config = sync::load(&home.rt.layout.chatkeep_home).unwrap();
    let plan = sync::plan(&home.rt, "work", &config.profiles["work"]).unwrap();
    let b_news = read_tasks(&b_dir)["scheduledTasks"][1].clone();
    write_tasks(
        &b_dir,
        &[
            task("mail", "0 12 * * *", Some("2026-11-28T11:00:00.000Z")),
            b_news,
        ],
        400,
    );
    write_tasks(
        &a_dir,
        &[
            task("mail", "0 9 * * *", None),
            task("news", "0 6 * * *", None),
        ],
        500,
    );
    let report = sync::execute(&home.rt, &plan, false, "manual").unwrap();
    let b = read_tasks(&b_dir)["scheduledTasks"].clone();
    assert_eq!(b[0]["cronExpression"], json!("0 12 * * *"), "{b}");
    assert_eq!(b[1]["cronExpression"], json!("0 7 * * *"), "{b}");
    for name in ["Task mail", "Task news"] {
        assert!(
            report
                .warnings
                .iter()
                .any(|line| line.starts_with(&format!("scheduled task {name} was not changed"))),
            "{name}: {:?}",
            report.warnings
        );
    }
    // The next sync takes both up.
    run(&home, false);
    let b = read_tasks(&b_dir)["scheduledTasks"].clone();
    assert_eq!(b[0]["cronExpression"], json!("0 9 * * *"), "{b}");
    assert_eq!(b[1]["cronExpression"], json!("0 6 * * *"), "{b}");
}

#[test]
fn approvals_go_when_a_task_moves_to_another_host() {
    let home = Home::new();
    let mut on_host = task("mail", "0 12 * * *", None);
    on_host.as_object_mut().unwrap().remove("cwd");
    on_host["place"] =
        json!({"remoteTarget": {"kind": "ssh", "sshHost": "old-host"}, "cwd": "/srv"});
    on_host["approvedPermissions"] =
        json!([{"toolName": "Bash", "ruleContent": "rm -rf /srv/tmp/*"}]);
    let (a_dir, b_dir) = two_task_lists(&home, &[on_host.clone()], &[on_host.clone()]);
    run(&home, false);
    // Under A the task moves to another host; the app clears A's approvals then.
    let mut moved = on_host.clone();
    moved["place"] = json!({"remoteTarget": {"kind": "ssh", "sshHost": "new-host"}, "cwd": "/srv"});
    moved.as_object_mut().unwrap().remove("approvedPermissions");
    write_tasks(&a_dir, &[moved], 300);
    run(&home, false);
    let b = first_task(&b_dir);
    assert_eq!(
        b["place"]["remoteTarget"]["sshHost"],
        json!("new-host"),
        "{b}"
    );
    assert!(b.get("approvedPermissions").is_none(), "{b}");
    // A new folder on the same host keeps them.
    let mut b_own = b.clone();
    b_own["approvedPermissions"] = json!([{"toolName": "Bash", "ruleContent": "ls"}]);
    write_tasks(&b_dir, &[b_own], 400);
    let mut a_folder = first_task(&a_dir);
    a_folder["place"]["cwd"] = json!("/srv/app");
    write_tasks(&a_dir, &[a_folder], 500);
    run(&home, false);
    assert_eq!(
        first_task(&b_dir)["approvedPermissions"],
        json!([{"toolName": "Bash", "ruleContent": "ls"}])
    );
}

#[test]
fn chat_records_are_saved_when_the_task_records_cannot_be() {
    let home = Home::new();
    let (a_dir, _) = two_task_lists(&home, &[task("mail", "0 12 * * *", None)], &[]);
    run(&home, false);
    let records = sync::tasks_path(&home.rt.layout.chatkeep_home);
    fs::remove_file(&records).unwrap();
    fs::create_dir(&records).unwrap();
    // A new chat under B reaches A: what A lists now has to be on record.
    let fresh = "44444444-4444-4444-8444-444444444444";
    let app = home.root.join("app");
    home.session(&app, fresh);
    home.desktop_entry(B, "org-b", "four", fresh, &app);
    let config = sync::load(&home.rt.layout.chatkeep_home).unwrap();
    let plan = sync::plan(&home.rt, "work", &config.profiles["work"]).unwrap();
    let outcome = sync::execute(&home.rt, &plan, false, "manual");
    assert!(outcome.is_err(), "the task records could not be written");
    assert_eq!(chat_count(&a_dir), 4);
    let saved = fs::read_to_string(sync::config_path(&home.rt.layout.chatkeep_home)).unwrap();
    let saved: Value = serde_json::from_str(&saved).unwrap();
    let a_known = &saved["profiles"]["work"]["known"][format!("{A}/org-a")];
    assert!(
        a_known.as_array().unwrap().contains(&json!(fresh)),
        "the chat A lists now is not on record: {a_known}"
    );
}

#[test]
fn the_watcher_puts_its_task_warnings_in_the_sync_log() {
    let home = Home::new();
    let (_, b_dir) = two_task_lists(&home, &[task("mail", "0 12 * * *", None)], &[]);
    fs::remove_file(b_dir.join(TASKS)).unwrap();
    let mut last = String::new();
    sync::watch_round(&home.rt, None, &mut last)
        .unwrap()
        .unwrap();
    let log = sync::read_log(&home.rt.layout.chatkeep_home).unwrap();
    let note =
        format!("scheduled tasks of {B} left alone: the account has no scheduled task list yet");
    assert!(
        log.iter()
            .any(|entry| entry.action == "note" && entry.title == note && entry.source == "watch"),
        "{log:?}"
    );
}

#[test]
fn a_task_the_app_imported_from_another_account_is_left_where_it_is() {
    let home = Home::new();
    let mut twin = task("mail-imported", "0 12 * * *", None);
    twin["importedFrom"] = json!(format!("code:{A}/org-a:mail"));
    let (a_dir, b_dir) =
        two_task_lists(&home, &[task("mail", "0 12 * * *", None)], &[twin.clone()]);
    run(&home, false);
    // B runs the task as its import already: neither copy goes to the other account.
    assert_eq!(task_ids(&a_dir), ["mail"]);
    assert_eq!(task_ids(&b_dir), ["mail-imported"]);
    assert!(run(&home, false).applied.is_empty());

    // When B lists both, the sync says the task runs twice there.
    write_tasks(
        &b_dir,
        &[task("mail", "0 12 * * *", None), twin.clone()],
        300,
    );
    let report = run(&home, false);
    assert!(
        report.warnings.iter().any(|line| line.contains("Task mail")
            && line.contains("mail-imported")
            && line.contains("twice")),
        "{:?}",
        report.warnings
    );
    assert_eq!(task_ids(&a_dir), ["mail"]);
    // B deletes the one it does not need: B still runs the task as its import, so that is no
    // deletion of the task to ask about, and A keeps it.
    write_tasks(&b_dir, &[twin], 400);
    run(&home, false);
    assert!(pending(&home).is_empty(), "{:?}", pending(&home));
    assert_eq!(task_ids(&a_dir), ["mail"]);
    assert_eq!(task_ids(&b_dir), ["mail-imported"]);
}
