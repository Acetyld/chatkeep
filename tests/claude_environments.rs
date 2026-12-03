//! The desktop app's saved environments, read from and written to a fake page storage.

mod common;

use chatkeep::claude::environments::{self as environments, Error, Refusal, StoreRead};
use common::claude_home::Home;

#[test]
fn a_home_without_page_storage_reads_as_no_store_and_refuses_a_write() {
    let home = Home::new();
    assert_eq!(environments::read(&home.rt).unwrap(), StoreRead::NoStore);
    let refused = environments::write(&home.rt, &[]).unwrap_err();
    assert!(
        matches!(refused, Error::Refused(Refusal::NoStore)),
        "{refused}"
    );
    let refused = environments::restore_latest(&home.rt).unwrap_err();
    assert!(
        matches!(refused, Error::Refused(Refusal::NoStore)),
        "{refused}"
    );
}

/// Everything below builds a LevelDB store and asks the kernel about its lock, which
/// chatkeep only does on Unix.
#[cfg(unix)]
mod store {
    use super::common::claude_home::{Home, Processes, process};
    use chatkeep::claude::environments::{
        self as environments, AccountChange, AppCheck, Error, Lookup, MAX_JSON_BYTES, MAX_PRESETS,
        NotUnderstood, Outcome, PlaceDefaults, Recovery, Refusal, Store, StoreRead,
    };
    use chatkeep::cursor::process::{ProcessInfo, ProcessSource};
    use rusty_leveldb::compressor::SnappyCompressor;
    use rusty_leveldb::{CompressorId, DB, LdbIterator, Options};
    use serde_json::{Value, json};
    use std::collections::BTreeMap;
    use std::fs;
    use std::io::{BufRead, BufReader, Read};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const A: &str = "aaaaaaaa-1111-4111-8111-111111111111";
    const B: &str = "bbbbbbbb-2222-4222-8222-222222222222";
    const C: &str = "cccccccc-3333-4333-8333-333333333333";
    const ORG: &str = "dddddddd-4444-4444-8444-444444444444";
    const DESKTOP_APP: &str = "/Applications/Claude.app/Contents/MacOS/Claude";
    const PREFIX: &str = "persisted.ccd-session-presets.";
    const META: &[u8] = b"META:https://claude.ai";
    const HOLD_LOCK: &str = "CHATKEEP_TEST_HOLD_LOCK";
    const HOLD_FLOCK: &str = "CHATKEEP_TEST_HOLD_FLOCK";

    type Rows = BTreeMap<Vec<u8>, Vec<u8>>;

    /// One byte per character, the form Chromium uses for plain text.
    fn narrow(text: &str) -> Vec<u8> {
        assert!(text.chars().all(|c| (c as u32) < 256));
        std::iter::once(1)
            .chain(text.chars().map(|c| c as u8))
            .collect()
    }

    /// UTF-16 little endian, the form for everything else.
    fn wide(text: &str) -> Vec<u8> {
        std::iter::once(0)
            .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
            .collect()
    }

    fn decode(bytes: &[u8]) -> String {
        match bytes[0] {
            1 => bytes[1..].iter().map(|&byte| char::from(byte)).collect(),
            0 => {
                let units: Vec<u16> = bytes[1..]
                    .chunks(2)
                    .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                    .collect();
                String::from_utf16(&units).unwrap()
            }
            other => panic!("unknown encoding byte {other}"),
        }
    }

    fn row_key(origin: &str, script_key: Vec<u8>) -> Vec<u8> {
        [b"_", origin.as_bytes(), &[0], script_key.as_slice()].concat()
    }

    fn account_key(account: &str) -> Vec<u8> {
        row_key("https://claude.ai", narrow(&format!("{PREFIX}{account}")))
    }

    fn varint(mut value: u64, out: &mut Vec<u8>) {
        while value >= 0x80 {
            out.push(value as u8 | 0x80);
            value >>= 7;
        }
        out.push(value as u8);
    }

    fn meta(fields: &[(u64, u64)]) -> Vec<u8> {
        let mut out = Vec::new();
        for (field, value) in fields {
            varint(field << 3, &mut out);
            varint(*value, &mut out);
        }
        out
    }

    fn meta_fields(bytes: &[u8]) -> BTreeMap<u64, u64> {
        let mut at = 0;
        let mut numbers = Vec::new();
        while at < bytes.len() {
            let (mut value, mut shift) = (0u64, 0);
            loop {
                let byte = bytes[at];
                at += 1;
                value |= u64::from(byte & 0x7f) << shift;
                if byte & 0x80 == 0 {
                    break;
                }
                shift += 7;
            }
            numbers.push(value);
        }
        numbers
            .chunks(2)
            .map(|pair| {
                assert_eq!(pair[0] & 7, 0, "not a number field");
                (pair[0] >> 3, pair[1])
            })
            .collect()
    }

    /// The size Chromium records for the claude.ai origin.
    fn claude_size(rows: &Rows) -> u64 {
        let prefix = b"_https://claude.ai\0";
        rows.iter()
            .filter(|(key, _)| key.starts_with(prefix))
            .map(|(key, value)| (key.len() - prefix.len() + value.len()) as u64)
            .sum()
    }

    fn state_a() -> Value {
        json!({"state": {
            "presets": [
                {"id": "p1", "name": "Alpha", "createdAt": 1000, "lastUsedAt": 2000,
                 "target": {"kind": "local", "cwd": "/work/alpha"},
                 "settings": {"modelId": "old-model", "worktree": true}},
                {"id": "p2", "name": "Beta", "createdAt": 1100, "lastUsedAt": 3000,
                 "target": {"kind": "ssh", "sshConfigId": "box", "cwd": "/srv/app/"}}
            ],
            "builtIns": {
                "local": {"settings": {"modelId": "m-local"}},
                "cloud": {"cloudEnvironmentId": "env_1"}
            },
            "placeDefaults": {
                "local::/work/alpha": {"modelId": "old-model", "effort": "high"},
                "local::/elsewhere": {"effort": "low"}
            },
            "seededFromDraft": true,
            "fileMirrored": true,
            "seededFromHistory": 2,
            "startedFrom": ["/work/alpha"],
            "startedPlaces": [{"id": "s1", "at": 5, "target": {"kind": "local", "cwd": "/work/alpha"}}],
            "autoStartedAt": {"x": 7}
        }, "version": 4})
    }

    fn state_b() -> Value {
        json!({"state": {"presets": [
            {"id": "b1", "name": "B\u{fc}ro \u{2615}", "createdAt": 1, "lastUsedAt": 2,
             "target": {"kind": "local", "cwd": "/b\u{fc}ro"}}
        ]}, "version": 4})
    }

    /// What a real store holds around the two account keys: the schema row, another origin,
    /// other claude.ai keys, an organisation's key and the access record.
    fn base_rows() -> Rows {
        let mut rows = Rows::new();
        rows.insert(b"VERSION".to_vec(), b"1".to_vec());
        rows.insert(account_key(A), narrow(&state_a().to_string()));
        // Account B has both its key and its value in UTF-16.
        rows.insert(
            row_key("https://claude.ai", wide(&format!("{PREFIX}{B}"))),
            wide(&state_b().to_string()),
        );
        rows.insert(
            row_key("https://claude.ai", narrow(&format!("{PREFIX}{A}.{ORG}"))),
            narrow(
                &json!({"state": {"presets": [
                    {"id": "c1", "name": "Cloud One", "createdAt": 1, "lastUsedAt": 2,
                     "target": {"kind": "cloud", "worker": {"type": "pool", "id": "w"}, "repos": []}}
                ]}, "version": 4})
                .to_string(),
            ),
        );
        rows.insert(
            row_key("https://claude.ai", narrow(&format!("{PREFIX}unbound"))),
            narrow("{}"),
        );
        rows.insert(
            row_key("https://claude.ai", narrow("LSS-theme")),
            narrow("dark"),
        );
        // Large enough to leave the write buffer, so the store has table files and a log.
        rows.insert(
            row_key("https://example.com", narrow("filler")),
            narrow(&"lorem ipsum ".repeat(2000)),
        );
        rows.insert(
            b"META:https://example.com".to_vec(),
            meta(&[(1, 5), (2, 24_007)]),
        );
        rows.insert(b"METAACCESS:https://claude.ai".to_vec(), meta(&[(1, 99)]));
        rows
    }

    struct Fixture {
        home: Home,
        store: PathBuf,
        mirror: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            Self::with(|_| {})
        }

        /// A store holding the base rows as `adjust` changed them, with a matching META row.
        fn with(adjust: impl FnOnce(&mut Rows)) -> Self {
            let home = Home::new();
            let desktop = home.rt.layout.desktop_dir.clone().unwrap();
            let store = desktop.join("Local Storage").join("leveldb");
            fs::create_dir_all(&store).unwrap();
            let mut rows = base_rows();
            adjust(&mut rows);
            rows.insert(
                META.to_vec(),
                meta(&[(1, 13_300_000_000_000_000), (2, claude_size(&rows))]),
            );
            let options = Options {
                create_if_missing: true,
                write_buffer_size: 4096,
                compressor: SnappyCompressor::ID,
                ..Options::default()
            };
            let mut db = DB::open(&store, options).unwrap();
            // The large row goes first: the rows after it push it out of the write buffer
            // into a table file.
            let filler = row_key("https://example.com", narrow("filler"));
            db.put(&filler, &rows[&filler]).unwrap();
            for (key, value) in rows.iter().filter(|(key, _)| **key != filler) {
                db.put(key, value).unwrap();
            }
            db.flush().unwrap();
            db.close().unwrap();
            drop(db);
            assert!(
                fs::read_dir(&store)
                    .unwrap()
                    .flatten()
                    .any(|entry| entry.file_name().to_string_lossy().ends_with(".ldb")),
                "the fixture should hold a table file"
            );
            assert_eq!(read_rows(&store), rows);
            Self {
                home,
                store,
                mirror: desktop.join("ccd-session-presets.json"),
            }
        }

        fn rows(&self) -> Rows {
            read_rows(&self.store)
        }

        fn store(&self) -> Store {
            match environments::read(&self.home.rt).unwrap() {
                StoreRead::Store(store) => store,
                StoreRead::NoStore => panic!("the fixture has a store"),
            }
        }

        /// The stored value of an account, parsed.
        fn stored(&self, account: &str) -> Value {
            let rows = self.rows();
            let (_, value) = rows
                .iter()
                .find(|(key, _)| {
                    key.strip_prefix(b"_https://claude.ai\0".as_slice())
                        .is_some_and(|script| decode(script) == format!("{PREFIX}{account}"))
                })
                .unwrap();
            serde_json::from_str(&decode(value)).unwrap()
        }

        /// Every file and folder under the fake home, with its bytes.
        fn tree(&self) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
            walkdir::WalkDir::new(&self.home.root)
                .into_iter()
                .map(|entry| {
                    let entry = entry.unwrap();
                    let bytes = entry
                        .file_type()
                        .is_file()
                        .then(|| fs::read(entry.path()).unwrap());
                    (entry.path().to_path_buf(), bytes)
                })
                .collect()
        }

        fn backups(&self) -> Vec<PathBuf> {
            let root = self.home.rt.layout.backup_root().join("environments");
            let mut found: Vec<PathBuf> = fs::read_dir(root)
                .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
                .unwrap_or_default();
            found.sort();
            found
        }

        fn write(&self, changes: &[AccountChange]) -> Result<Outcome, Error> {
            environments::write(&self.home.rt, changes)
        }

        /// The write must be refused and leave every byte under the home as it was.
        fn refused(&self, changes: &[AccountChange]) -> Refusal {
            let before = self.tree();
            let refusal = match self.write(changes) {
                Err(Error::Refused(refusal)) => refusal,
                other => panic!("expected a refusal, got {other:?}"),
            };
            assert!(before == self.tree(), "a refused write changed files");
            assert!(!refusal.to_string().is_empty());
            refusal
        }
    }

    /// The rows of a store, read from a copy so the store itself stays byte for byte as it is.
    fn read_rows(store: &Path) -> Rows {
        let temp = tempfile::tempdir().unwrap();
        for entry in fs::read_dir(store).unwrap().flatten() {
            fs::copy(entry.path(), temp.path().join(entry.file_name())).unwrap();
        }
        let mut db = DB::open(temp.path(), reopen()).unwrap();
        let mut iter = db.new_iter().unwrap();
        let mut rows = Rows::new();
        let (mut key, mut value) = (Vec::new(), Vec::new());
        while iter.advance() {
            assert!(iter.current(&mut key, &mut value));
            rows.insert(key.clone(), value.clone());
        }
        db.close().unwrap();
        rows
    }

    fn reopen() -> Options {
        Options {
            create_if_missing: false,
            compressor: SnappyCompressor::ID,
            ..Options::default()
        }
    }

    fn local(id: &str, name: &str, last_used: u64, cwd: &str) -> Value {
        json!({"id": id, "name": name, "createdAt": 1, "lastUsedAt": last_used,
               "target": {"kind": "local", "cwd": cwd}})
    }

    fn change(account: &str, presets: Vec<Value>) -> AccountChange {
        AccountChange {
            account: account.to_string(),
            presets,
            place_defaults: BTreeMap::new(),
        }
    }

    /// A second process that holds a lock on a file. `HOLD_LOCK` takes an `fcntl` write
    /// lock, as the running app does; `HOLD_FLOCK` takes a `flock`, as a program does that
    /// opened the database with the same library as chatkeep. It has to be another process:
    /// the kernel never reports a lock to its own holder.
    struct LockHolder(Child);

    impl LockHolder {
        fn hold(kind: &str, lock: &Path) -> Self {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "store::lock_holder_child",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env(kind, lock)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
            assert!(
                lines.any(|line| line.unwrap().contains("lock is held")),
                "the helper process never took the lock"
            );
            Self(child)
        }
    }

    impl Drop for LockHolder {
        fn drop(&mut self) {
            self.0.kill().ok();
            self.0.wait().ok();
        }
    }

    /// Not a test of its own: the body of the helper process [`LockHolder`] starts.
    #[test]
    fn lock_holder_child() {
        use std::os::fd::AsRawFd;

        let open = |path: std::ffi::OsString| {
            fs::File::options()
                .read(true)
                .write(true)
                .open(path)
                .unwrap()
        };
        let file = if let Some(path) = std::env::var_os(HOLD_LOCK) {
            let file = open(path);
            let mut request: libc::flock = unsafe { std::mem::zeroed() };
            #[allow(clippy::unnecessary_cast)]
            {
                request.l_type = libc::F_WRLCK as libc::c_short;
                request.l_whence = libc::SEEK_SET as libc::c_short;
            }
            let outcome = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLK, &request) };
            assert_eq!(outcome, 0, "{}", std::io::Error::last_os_error());
            file
        } else if let Some(path) = std::env::var_os(HOLD_FLOCK) {
            let file = open(path);
            let outcome = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            assert_eq!(outcome, 0, "{}", std::io::Error::last_os_error());
            file
        } else {
            return;
        };
        println!("lock is held");
        // Hold it until the parent goes away or kills this process.
        let mut rest = Vec::new();
        std::io::stdin().read_to_end(&mut rest).ok();
        drop(file);
    }

    // -----------------------------------------------------------------------------------
    // Reading
    // -----------------------------------------------------------------------------------

    #[test]
    fn reads_accounts_in_both_encodings() {
        let fixture = Fixture::new();
        let store = fixture.store();
        assert!(store.known_form);
        assert_eq!(store.accounts.keys().collect::<Vec<_>>(), [A, B]);

        let Lookup::Known(a) = store.account(A) else {
            panic!("account A should be understood");
        };
        assert_eq!(
            a.presets,
            state_a()["state"]["presets"].as_array().unwrap().clone()
        );
        assert_eq!(
            a.place_defaults.keys().collect::<Vec<_>>(),
            ["local::/work/alpha", "local::/elsewhere"]
        );
        assert_eq!(a.built_ins, state_a()["state"]["builtIns"]);
        assert_eq!(Value::Object(a.raw.clone()), state_a()["state"]);

        let Lookup::Known(b) = store.account(B) else {
            panic!("account B should be understood");
        };
        assert_eq!(b.presets[0]["name"], json!("B\u{fc}ro \u{2615}"));
        assert!(b.place_defaults.is_empty());
        assert_eq!(b.built_ins, Value::Null);

        assert_eq!(store.account(C), Lookup::Absent);
    }

    #[test]
    fn reads_a_value_in_the_one_byte_form_with_high_bytes() {
        // Chromium writes text that fits in one byte per character that way, accents included.
        let text = state_b().to_string().replace('\u{2615}', "!");
        let fixture = Fixture::with(|rows| {
            rows.insert(account_key(C), narrow(&text));
        });
        let store = fixture.store();
        let Lookup::Known(c) = store.account(C) else {
            panic!("account C should be understood");
        };
        assert_eq!(c.presets[0]["name"], json!("B\u{fc}ro !"));
    }

    #[test]
    fn tells_apart_what_it_does_not_understand() {
        let ids: Vec<String> = (0..5)
            .map(|n| format!("eeeeeeee-0000-4000-8000-00000000000{n}"))
            .collect();
        let fixture = Fixture::with(|rows| {
            let mut v3 = state_a();
            v3["version"] = json!(3);
            rows.insert(account_key(&ids[0]), narrow(&v3.to_string()));
            rows.insert(account_key(&ids[1]), narrow(r#"{"state":[],"version":4}"#));
            rows.insert(account_key(&ids[2]), narrow("not json"));
            rows.insert(account_key(&ids[3]), vec![7, b'{', b'}']);
            // The same key once in each encoding.
            rows.insert(
                account_key(&ids[4]),
                narrow(&state_b().to_string().replace('\u{2615}', "")),
            );
            rows.insert(
                row_key("https://claude.ai", wide(&format!("{PREFIX}{}", ids[4]))),
                wide(&state_b().to_string()),
            );
        });
        let store = fixture.store();
        assert!(store.known_form);
        let why = |id: &String| match store.account(id) {
            Lookup::NotUnderstood(why) => why,
            other => panic!("expected an unreadable value, got {other:?}"),
        };
        assert_eq!(why(&ids[0]), NotUnderstood::NotVersion4);
        assert_eq!(why(&ids[1]), NotUnderstood::NoState);
        assert_eq!(why(&ids[2]), NotUnderstood::NotJson);
        assert_eq!(why(&ids[3]), NotUnderstood::NotText);
        assert_eq!(why(&ids[4]), NotUnderstood::StoredTwice);
        assert!(matches!(store.account(A), Lookup::Known(_)));

        let refusal = fixture.refused(&[change(&ids[0], Vec::new())]);
        assert!(
            matches!(&refusal, Refusal::AccountNotUnderstood { why, .. } if *why == NotUnderstood::NotVersion4),
            "{refusal}"
        );
        let refusal = fixture.refused(&[change(&ids[1], Vec::new())]);
        assert!(
            matches!(refusal, Refusal::AccountNotUnderstood { .. }),
            "{refusal}"
        );
    }

    #[test]
    fn reads_while_the_app_holds_the_lock_without_touching_the_store() {
        let fixture = Fixture::new();
        let _app = LockHolder::hold(HOLD_LOCK, &fixture.store.join("LOCK"));
        let before = fixture.tree();
        let store = fixture.store();
        assert!(matches!(store.account(A), Lookup::Known(_)));
        assert!(before == fixture.tree(), "reading changed the store");
    }

    #[test]
    fn a_store_of_another_schema_reads_as_unknown() {
        let fixture = Fixture::with(|rows| {
            rows.insert(b"VERSION".to_vec(), b"2".to_vec());
        });
        assert!(!fixture.store().known_form);
        let refusal = fixture.refused(&[change(A, Vec::new())]);
        assert!(matches!(refusal, Refusal::UnknownForm(_)), "{refusal}");
    }

    // -----------------------------------------------------------------------------------
    // Refusals
    // -----------------------------------------------------------------------------------

    /// Iterating a store must always end at once. The LevelDB library samples reads with a
    /// random period, and as published (3.0.3) half of those periods were negative, so a
    /// sample could spin for seconds or minutes; `vendor/rusty-leveldb-3.0.3` fixes that one
    /// line. Without it, some of these twenty thousand reads take seconds (or never end), while
    /// with it each one takes milliseconds.
    #[test]
    fn many_reads_of_a_store_all_end_quickly() {
        let fixture = Fixture::new();
        let store = fixture.store.clone();
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut db = DB::open(&store, reopen()).unwrap();
            let (mut key, mut value) = (Vec::new(), Vec::new());
            let mut slowest = std::time::Duration::ZERO;
            for _ in 0..20_000 {
                let started = std::time::Instant::now();
                let mut iter = db.new_iter().unwrap();
                while iter.advance() {
                    assert!(iter.current(&mut key, &mut value));
                }
                slowest = slowest.max(started.elapsed());
            }
            db.close().unwrap();
            done.send(slowest).unwrap();
        });
        let slowest = finished
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("20000 reads of the store did not end within 60 seconds");
        assert!(
            slowest < std::time::Duration::from_secs(1),
            "the slowest of 20000 reads of the store took {slowest:?}"
        );
    }

    /// Every read chatkeep makes of the store, many times over, ends.
    #[test]
    fn many_reads_through_chatkeep_all_end_quickly() {
        let fixture = Fixture::new();
        let rt = fixture.home.rt.clone();
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for _ in 0..1_000 {
                environments::read(&rt).unwrap();
            }
            done.send(()).unwrap();
        });
        assert!(
            finished
                .recv_timeout(std::time::Duration::from_secs(90))
                .is_ok(),
            "1000 reads through chatkeep did not end within 90 seconds"
        );
    }

    #[test]
    fn refuses_while_the_app_runs() {
        let mut fixture = Fixture::new();
        fixture.home.rt.processes = Arc::new(Processes(vec![process(41, DESKTOP_APP)]));
        let refusal = fixture.refused(&[change(A, vec![local("n", "New", 1, "/n")])]);
        assert_eq!(refusal, Refusal::AppRunning(vec![41]));
        assert!(matches!(
            environments::restore_latest(&fixture.home.rt),
            Err(Error::Refused(Refusal::AppRunning(_)))
        ));
    }

    #[test]
    fn refuses_while_the_lock_is_held() {
        let fixture = Fixture::new();
        let app = LockHolder::hold(HOLD_LOCK, &fixture.store.join("LOCK"));
        let refusal = fixture.refused(&[change(A, vec![local("n", "New", 1, "/n")])]);
        assert_eq!(refusal, Refusal::StoreLocked(Some(app.0.id())));
    }

    /// The reason and the message of a refused `claude sync restore-environments`.
    fn restore_reason(rt: &chatkeep::claude::Runtime, expected: Option<&str>) -> (String, String) {
        let err = chatkeep::claude::sync::restore_environments(rt, expected).unwrap_err();
        let reasoned = err
            .chain()
            .find_map(|cause| cause.downcast_ref::<chatkeep::ui::Reasoned>())
            .unwrap_or_else(|| panic!("no reason: {err:#}"));
        (reasoned.reason.to_string(), reasoned.message.clone())
    }

    /// A process table that cannot be read.
    struct NoProcessTable;

    impl ProcessSource for NoProcessTable {
        fn processes(&self) -> anyhow::Result<Vec<ProcessInfo>> {
            anyhow::bail!("no table")
        }
    }

    #[test]
    fn a_restore_while_the_storage_is_held_or_the_processes_are_unknown_says_why() {
        let mut fixture = Fixture::new();
        fixture
            .write(&[change(A, vec![local("n", "New", 1, "/n")])])
            .unwrap();
        let before = (fixture.rows(), fixture.backups());
        {
            let app = LockHolder::hold(HOLD_LOCK, &fixture.store.join("LOCK"));
            let (reason, message) = restore_reason(&fixture.home.rt, None);
            assert_eq!(reason, "storage_in_use");
            assert_eq!(
                message,
                format!(
                    "Another program has the app's page storage open (pid {}). Quit it first.",
                    app.0.id()
                )
            );
        }
        fixture.home.rt.processes = Arc::new(NoProcessTable);
        let (reason, message) = restore_reason(&fixture.home.rt, None);
        assert_eq!(reason, "processes_unknown");
        assert_eq!(
            message,
            "Could not check whether the Claude desktop app is running: no table"
        );
        assert!((fixture.rows(), fixture.backups()) == before);
    }

    #[test]
    fn a_named_backup_that_is_not_the_newest_any_more_is_refused_in_true_words() {
        let fixture = Fixture::new();
        for round in 0..2u64 {
            fixture
                .write(&[change(A, vec![local("n", "New", round, "/n")])])
                .unwrap();
        }
        let made = fixture.backups();
        let id = |path: &Path| path.file_name().unwrap().to_string_lossy().into_owned();
        let (older, newest) = (id(&made[0]), id(&made[1]));
        let before = (fixture.rows(), fixture.backups());
        let words = |named: &str| {
            format!(
                "The backup {named} that was shown is not the newest backup of the saved environments any more: the newest is {newest}. Look at it again before you put it back."
            )
        };
        // An older backup that still exists.
        assert_eq!(
            restore_reason(&fixture.home.rt, Some(&older)),
            ("backup_changed".to_string(), words(&older))
        );
        // A backup that was removed since.
        fs::remove_dir_all(&made[0]).unwrap();
        assert_eq!(
            restore_reason(&fixture.home.rt, Some(&older)),
            ("backup_changed".to_string(), words(&older))
        );
        assert!((fixture.rows(), fixture.backups()) == (before.0, made[1..].to_vec()));
    }

    #[test]
    fn refuses_while_another_program_has_the_database_open() {
        let fixture = Fixture::new();
        let _other = LockHolder::hold(HOLD_FLOCK, &fixture.store.join("LOCK"));
        let before = fixture.rows();
        let mirror = fixture.mirror.exists();
        // Where the two kinds of lock exclude each other the query sees this one; elsewhere
        // opening the database does. Either way nothing is written and no backup stays.
        let refused = fixture
            .write(&[change(A, vec![local("n", "New", 1, "/n")])])
            .unwrap_err();
        assert!(
            matches!(refused, Error::Refused(Refusal::StoreLocked(_))),
            "{refused}"
        );
        assert_eq!(fixture.rows(), before);
        assert_eq!(fixture.mirror.exists(), mirror);
        assert!(fixture.backups().is_empty());
    }

    #[test]
    fn refuses_an_account_without_a_key() {
        let fixture = Fixture::new();
        let refusal = fixture.refused(&[
            change(A, vec![local("n", "New", 1, "/n")]),
            change(C, vec![local("n", "New", 1, "/n")]),
        ]);
        assert_eq!(refusal, Refusal::AccountAbsent(C.to_string()));
        let refusal = fixture.refused(&[change(A, Vec::new()), change(A, Vec::new())]);
        assert_eq!(refusal, Refusal::AccountTwice(A.to_string()));
    }

    #[test]
    fn refuses_presets_the_app_would_drop() {
        let fixture = Fixture::new();
        let mut no_id = local("", "New", 1, "/n");
        let refusal =
            fixture.refused(&[change(A, vec![local("ok", "Ok", 1, "/ok"), no_id.clone()])]);
        assert!(
            matches!(&refusal, Refusal::InvalidPreset { account, index: 1, .. } if account == A),
            "{refusal}"
        );
        no_id["id"] = json!("n");
        no_id["target"] = json!({"kind": "local", "cwd": "/n", "variant": "Not Valid"});
        let refusal = fixture.refused(&[change(A, vec![no_id])]);
        assert!(
            matches!(refusal, Refusal::InvalidPreset { index: 0, .. }),
            "{refusal}"
        );
        let cloud = json!({"id": "c", "name": "C", "createdAt": 1, "lastUsedAt": 1,
            "target": {"kind": "cloud", "worker": {"type": "pool", "id": "w"}, "repos": []}});
        let refusal = fixture.refused(&[change(A, vec![cloud])]);
        assert!(
            matches!(refusal, Refusal::InvalidPreset { .. }),
            "{refusal}"
        );
    }

    #[test]
    fn refuses_names_and_ids_that_occur_twice() {
        let fixture = Fixture::new();
        let refusal = fixture.refused(&[change(
            A,
            vec![
                local("one", "Work", 1, "/one"),
                local("two", "  wORK ", 2, "/two"),
            ],
        )]);
        assert_eq!(
            refusal,
            Refusal::DuplicateName {
                account: A.to_string(),
                name: "  wORK ".to_string()
            }
        );
        // A name the account already uses for an environment of one organisation.
        let refusal = fixture.refused(&[change(A, vec![local("one", "cloud one", 1, "/one")])]);
        assert!(
            matches!(refusal, Refusal::DuplicateName { .. }),
            "{refusal}"
        );
        // Account B has no such environment, so the name is free there.
        fixture
            .write(&[change(B, vec![local("one", "cloud one", 1, "/one")])])
            .unwrap();

        let refusal = fixture.refused(&[change(
            A,
            vec![
                local("same", "One", 1, "/one"),
                local("same", "Two", 2, "/two"),
            ],
        )]);
        assert!(matches!(refusal, Refusal::DuplicateId { .. }), "{refusal}");
    }

    #[test]
    fn refuses_more_than_the_app_keeps() {
        let fixture = Fixture::new();
        let many = |count: usize| -> Vec<Value> {
            (0..count)
                .map(|n| {
                    local(
                        &format!("p{n}"),
                        &format!("Name {n}"),
                        n as u64,
                        &format!("/p/{n}"),
                    )
                })
                .collect()
        };
        let refusal = fixture.refused(&[change(A, many(MAX_PRESETS + 1))]);
        assert_eq!(
            refusal,
            Refusal::TooManyPresets {
                account: A.to_string(),
                count: MAX_PRESETS + 1
            }
        );
        let refusal = fixture.refused(&[change(
            A,
            vec![local("big", &"x".repeat(MAX_JSON_BYTES), 1, "/big")],
        )]);
        assert!(
            matches!(&refusal, Refusal::TooLarge { bytes, .. } if *bytes > MAX_JSON_BYTES),
            "{refusal}"
        );
        // The limit itself is allowed.
        fixture.write(&[change(A, many(MAX_PRESETS))]).unwrap();
        assert_eq!(
            fixture.stored(A)["state"]["presets"]
                .as_array()
                .unwrap()
                .len(),
            MAX_PRESETS
        );
    }

    #[test]
    fn refuses_a_place_that_is_not_of_this_computer() {
        let fixture = Fixture::new();
        let mut change = change(A, vec![local("n", "New", 1, "/n")]);
        change
            .place_defaults
            .insert("cloud:pool:w".to_string(), Some(PlaceDefaults::default()));
        let refusal = fixture.refused(&[change]);
        assert!(matches!(refusal, Refusal::InvalidPlace { .. }), "{refusal}");
    }

    #[test]
    fn refuses_a_mirror_file_it_cannot_read() {
        let fixture = Fixture::new();
        fs::write(&fixture.mirror, "[1, 2").unwrap();
        let refusal = fixture.refused(&[change(A, vec![local("n", "New", 1, "/n")])]);
        assert_eq!(
            refusal,
            Refusal::MirrorNotUnderstood(fixture.mirror.clone())
        );
        fs::write(&fixture.mirror, r#"{"byAccount": []}"#).unwrap();
        let refusal = fixture.refused(&[change(A, vec![local("n", "New", 1, "/n")])]);
        assert!(
            matches!(refusal, Refusal::MirrorNotUnderstood(_)),
            "{refusal}"
        );
    }

    // -----------------------------------------------------------------------------------
    // Writing
    // -----------------------------------------------------------------------------------

    #[test]
    fn a_write_changes_the_account_key_and_the_origin_record_only() {
        let fixture = Fixture::new();
        let before = fixture.rows();
        let mut presets = state_a()["state"]["presets"].as_array().unwrap().clone();
        presets[0]["name"] = json!("Alpha renamed");
        presets.push(local("p3", "Gamma", 2500, "/work/gamma"));

        let outcome = fixture.write(&[change(A, presets)]).unwrap();
        assert!(!outcome.dry_run);
        assert_eq!(outcome.changed, [A]);
        assert!(outcome.mirror_changed);
        assert_eq!(outcome.app_after, AppCheck::Clear);
        assert_eq!(outcome.backup.as_ref(), fixture.backups().last());

        let after = fixture.rows();
        let differing: Vec<&Vec<u8>> = before
            .keys()
            .chain(after.keys())
            .filter(|key| before.get(*key) != after.get(*key))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        assert_eq!(differing, [&META.to_vec(), &account_key(A)]);

        let record = meta_fields(&after[META]);
        assert_eq!(record[&2], claude_size(&after));
        assert_ne!(record[&2], meta_fields(&before[META])[&2]);
        // Microseconds since 1601: later than the stamp the fixture started with.
        assert!(record[&1] > 13_300_000_000_000_000);
        assert_eq!(record.len(), 2);

        // Everything the caller did not hand over is carried through, in the same order.
        let stored = fixture.stored(A);
        assert_eq!(stored["version"], json!(4));
        let (state, old) = (stored["state"].as_object().unwrap(), state_a());
        let old = old["state"].as_object().unwrap();
        assert_eq!(
            state.keys().collect::<Vec<_>>(),
            old.keys().collect::<Vec<_>>()
        );
        for key in [
            "builtIns",
            "seededFromDraft",
            "fileMirrored",
            "seededFromHistory",
            "startedFrom",
            "startedPlaces",
            "autoStartedAt",
        ] {
            assert_eq!(state[key], old[key], "{key}");
        }
        let names: Vec<&str> = state["presets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|preset| preset["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["Beta", "Gamma", "Alpha renamed"]);
        // Plain ASCII goes out with one byte per character.
        assert_eq!(after[&account_key(A)][0], 1);
        assert!(matches!(fixture.store().account(A), Lookup::Known(_)));
    }

    #[test]
    fn two_accounts_go_in_one_write() {
        let fixture = Fixture::new();
        let before = fixture.rows();
        let outcome = fixture
            .write(&[
                change(A, vec![local("a", "For A", 1, "/a")]),
                change(B, vec![local("b", "For B", 1, "/b")]),
            ])
            .unwrap();
        assert_eq!(outcome.changed, [A, B]);
        assert_eq!(fixture.backups().len(), 1);
        let after = fixture.rows();
        let changed = after
            .iter()
            .filter(|(key, value)| before.get(*key) != Some(*value))
            .count();
        assert_eq!((changed, after.len()), (3, before.len()));
        assert_eq!(meta_fields(&after[META])[&2], claude_size(&after));
        assert_eq!(
            fixture.stored(A)["state"]["presets"][0]["name"],
            json!("For A")
        );
        assert_eq!(
            fixture.stored(B)["state"]["presets"][0]["name"],
            json!("For B")
        );
        // B's key was stored in UTF-16 and is still that one row.
        assert!(after.contains_key(&row_key("https://claude.ai", wide(&format!("{PREFIX}{B}")))));
    }

    #[test]
    fn a_name_outside_ascii_is_written_as_utf16_and_read_back() {
        let fixture = Fixture::new();
        let name = "Z\u{fc}rich \u{2615} \u{1f600}";
        fixture
            .write(&[change(A, vec![local("z", name, 1, "/z")])])
            .unwrap();
        let raw = fixture.rows()[&account_key(A)].clone();
        assert_eq!(raw[0], 0);
        assert_eq!(raw.len() % 2, 1);
        let store = fixture.store();
        let Lookup::Known(a) = store.account(A) else {
            panic!("account A should be understood");
        };
        assert_eq!(a.presets[0]["name"], json!(name));
        let rows = fixture.rows();
        assert_eq!(meta_fields(&rows[META])[&2], claude_size(&rows));

        // An accent alone also leaves the one-byte form, so no reader has to guess a code page.
        fixture
            .write(&[change(A, vec![local("z", "Z\u{fc}rich", 1, "/z")])])
            .unwrap();
        assert_eq!(fixture.rows()[&account_key(A)][0], 0);
        fixture
            .write(&[change(A, vec![local("z", "Zurich", 1, "/z")])])
            .unwrap();
        assert_eq!(fixture.rows()[&account_key(A)][0], 1);
    }

    #[test]
    fn place_defaults_are_written_to_the_place_and_to_its_presets_sorted_by_last_use() {
        let fixture = Fixture::new();
        let with_settings = |mut preset: Value, settings: Value| {
            preset["settings"] = settings;
            preset
        };
        let presets = vec![
            with_settings(
                local("p1", "Alpha", 2000, "/work/alpha"),
                json!({"branch": "main", "modelId": "stale", "worktree": true, "permissionMode": "plan"}),
            ),
            with_settings(
                local("p5", "Elsewhere", 100, "/elsewhere"),
                json!({"effort": "max", "worktree": false}),
            ),
            with_settings(
                local("p4", "New older", 5000, "/work/new"),
                json!({"modelId": "ignored"}),
            ),
            with_settings(
                local("p3", "New newest", 9000, "/work/new"),
                json!({"effort": "low", "modelId": "from-preset"}),
            ),
            local("p6", "Bare", 50, "/bare"),
        ];
        let mut change = change(A, presets);
        change.place_defaults.insert(
            "local::/work/alpha".to_string(),
            Some(PlaceDefaults {
                model_id: Some("new-model".to_string()),
                fast_mode: Some(true),
                ..PlaceDefaults::default()
            }),
        );
        change
            .place_defaults
            .insert("local::/elsewhere".to_string(), None);
        fixture.write(&[change]).unwrap();

        let stored = fixture.stored(A);
        let state = &stored["state"];
        let line = |preset: &Value| {
            format!(
                "{} {}",
                preset["id"].as_str().unwrap(),
                preset
                    .get("settings")
                    .map(Value::to_string)
                    .unwrap_or_default()
            )
        };
        let lines: Vec<String> = state["presets"]
            .as_array()
            .unwrap()
            .iter()
            .map(line)
            .collect();
        assert_eq!(
            lines,
            [
                // No defaults for the place yet: the most recently used preset supplies them.
                r#"p3 {"modelId":"from-preset","effort":"low"}"#,
                r#"p4 {"modelId":"from-preset","effort":"low"}"#,
                // The place's values first, then what belongs to the preset itself.
                r#"p1 {"modelId":"new-model","fastMode":true,"worktree":true,"branch":"main"}"#,
                // The place lost its defaults, so only the preset's own setting stays.
                r#"p5 {"worktree":false}"#,
                "p6 ",
            ]
        );
        assert_eq!(
            state["placeDefaults"].to_string(),
            r#"{"local::/work/alpha":{"modelId":"new-model","fastMode":true},"local::/work/new":{"modelId":"from-preset","effort":"low"}}"#
        );
    }

    #[test]
    fn an_ssh_place_is_named_without_its_trailing_slash() {
        let fixture = Fixture::new();
        let mut presets = state_a()["state"]["presets"].as_array().unwrap().clone();
        presets[1]["settings"] = json!({"modelId": "remote-model"});
        fixture.write(&[change(A, presets)]).unwrap();
        let stored = fixture.stored(A);
        assert_eq!(
            stored["state"]["placeDefaults"]["ssh:box:/srv/app"],
            json!({"modelId": "remote-model"})
        );
        assert_eq!(
            environments::place_key(
                &json!({"kind": "ssh", "sshConfigId": "box", "cwd": "/srv/app/"})
            )
            .as_deref(),
            Some("ssh:box:/srv/app")
        );
        assert!(environments::preset_problem(&json!({})).is_some());
    }

    #[test]
    fn the_mirror_file_is_written_as_the_app_writes_it() {
        let fixture = Fixture::new();
        assert!(!fixture.mirror.exists());
        fixture
            .write(&[change(B, vec![local("b1", "Desk \u{2615}", 2, "/desk")])])
            .unwrap();
        let expected = [
            "{",
            "\t\"byAccount\": {",
            &format!("\t\t\"{B}\": {{"),
            "\t\t\t\"presets\": [",
            "\t\t\t\t{",
            "\t\t\t\t\t\"id\": \"b1\",",
            "\t\t\t\t\t\"name\": \"Desk \u{2615}\",",
            "\t\t\t\t\t\"createdAt\": 1,",
            "\t\t\t\t\t\"lastUsedAt\": 2,",
            "\t\t\t\t\t\"target\": {",
            "\t\t\t\t\t\t\"kind\": \"local\",",
            "\t\t\t\t\t\t\"cwd\": \"/desk\"",
            "\t\t\t\t\t}",
            "\t\t\t\t}",
            "\t\t\t],",
            "\t\t\t\"builtIns\": {},",
            "\t\t\t\"seededFromDraft\": false",
            "\t\t}",
            "\t}",
            "}",
        ]
        .join("\n");
        assert_eq!(fs::read_to_string(&fixture.mirror).unwrap(), expected);
        let mode = fs::metadata(&fixture.mirror).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn the_mirror_file_keeps_other_accounts_and_keys() {
        let fixture = Fixture::new();
        let other = json!({"presets": [local("x", "Theirs", 1, "/x")], "builtIns": {}, "seededFromDraft": false});
        fs::write(
            &fixture.mirror,
            json!({"schema": 7, "byAccount": {C: other, A: {"presets": [], "note": "kept"}}})
                .to_string(),
        )
        .unwrap();
        fs::set_permissions(&fixture.mirror, fs::Permissions::from_mode(0o644)).unwrap();

        fixture
            .write(&[change(A, vec![local("n", "New", 1, "/n")])])
            .unwrap();
        let text = fs::read_to_string(&fixture.mirror).unwrap();
        assert!(
            text.starts_with("{\n\t\"schema\": 7,\n\t\"byAccount\": {\n\t\t\""),
            "{text}"
        );
        assert!(!text.ends_with('\n'));
        assert!(!text.contains("  "), "indented with spaces: {text}");
        let mirror: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(mirror["schema"], json!(7));
        assert_eq!(mirror["byAccount"][C], other);
        let entry = &mirror["byAccount"][A];
        assert_eq!(entry["presets"], fixture.stored(A)["state"]["presets"]);
        // Only the local built-in is mirrored; the cloud one belongs to the organisation.
        assert_eq!(
            entry["builtIns"],
            json!({"local": {"settings": {"modelId": "m-local"}}})
        );
        assert_eq!(entry["seededFromDraft"], json!(true));
        assert_eq!(entry["note"], json!("kept"));
        let mode = fs::metadata(&fixture.mirror).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_write_that_changes_nothing_writes_nothing() {
        let fixture = Fixture::new();
        let changes = [change(A, vec![local("n", "New", 1, "/n")])];
        fixture.write(&changes).unwrap();
        let before = fixture.tree();
        let outcome = fixture.write(&changes).unwrap();
        assert!(outcome.changed.is_empty());
        assert!(!outcome.mirror_changed);
        assert_eq!(outcome.backup, None);
        assert!(before == fixture.tree());
        assert_eq!(fixture.write(&[]).unwrap().backup, None);
        assert!(before == fixture.tree());
    }

    #[test]
    fn a_dry_run_checks_everything_and_writes_nothing() {
        let mut fixture = Fixture::new();
        fixture.home.rt.dry_run = true;
        let before = fixture.tree();
        let outcome = fixture
            .write(&[change(A, vec![local("n", "New", 1, "/n")])])
            .unwrap();
        assert!(outcome.dry_run);
        assert_eq!(outcome.changed, [A]);
        assert!(outcome.mirror_changed);
        assert_eq!(outcome.backup, None);
        assert!(before == fixture.tree(), "a dry run changed files");
        // The checks still run.
        let refusal = fixture.refused(&[change(C, Vec::new())]);
        assert_eq!(refusal, Refusal::AccountAbsent(C.to_string()));
    }

    // -----------------------------------------------------------------------------------
    // Backups
    // -----------------------------------------------------------------------------------

    #[test]
    fn every_write_is_backed_up_and_ten_backups_stay() {
        let fixture = Fixture::new();
        fs::write(&fixture.mirror, r#"{"byAccount":{}}"#).unwrap();
        let original = fixture.rows();
        let mut made = Vec::new();
        for round in 0..12u64 {
            let outcome = fixture
                .write(&[change(A, vec![local("n", "New", round, "/n")])])
                .unwrap();
            made.push(outcome.backup.unwrap());
        }
        assert_eq!(fixture.backups(), made[2..]);
        // The two oldest are gone; each one that stays holds the store and the mirror file.
        assert!(!made[0].exists() && !made[1].exists());
        let kept = &made[2];
        assert!(kept.join("leveldb").join("CURRENT").is_file());
        assert!(kept.join("ccd-session-presets.json").is_file());
        assert_ne!(read_rows(&kept.join("leveldb")), original);

        // The newest backup is the store as it was before the last write.
        let last_used =
            |fixture: &Fixture| fixture.stored(A)["state"]["presets"][0]["lastUsedAt"].clone();
        assert_eq!(last_used(&fixture), json!(11));
        let before_last = read_rows(&made[11].join("leveldb"));
        let mirror_before_last = fs::read(made[11].join("ccd-session-presets.json")).unwrap();

        let mut dry = fixture.home.rt.clone();
        dry.dry_run = true;
        let planned = environments::restore_latest(&dry).unwrap();
        assert_eq!(planned.backup, made[11]);
        assert_eq!(planned.replaced, None);
        // The backup's time is the moment the store goes back to.
        let taken = planned.taken_at.unwrap();
        assert!((chrono::Utc::now() - taken).num_seconds() < 600, "{taken}");
        assert_eq!(last_used(&fixture), json!(11));

        assert_eq!(
            environments::restore_latest(&fixture.home.rt)
                .unwrap()
                .backup,
            made[11]
        );
        assert_eq!(last_used(&fixture), json!(10));
        assert_eq!(fixture.rows(), before_last);
        assert_eq!(fs::read(&fixture.mirror).unwrap(), mirror_before_last);
        // The restored store is one chatkeep can write again.
        fixture
            .write(&[change(A, vec![local("n", "Again", 99, "/n")])])
            .unwrap();
        assert_eq!(
            fixture.stored(A)["state"]["presets"][0]["name"],
            json!("Again")
        );
    }

    #[test]
    fn a_restore_takes_away_a_mirror_file_the_write_created() {
        let fixture = Fixture::new();
        let before = fixture.rows();
        fixture
            .write(&[change(A, vec![local("n", "New", 1, "/n")])])
            .unwrap();
        assert!(fixture.mirror.exists());
        environments::restore_latest(&fixture.home.rt).unwrap();
        assert!(!fixture.mirror.exists());
        assert_eq!(fixture.rows(), before);
    }

    #[test]
    fn restoring_without_a_backup_is_refused() {
        let fixture = Fixture::new();
        let before = fixture.tree();
        assert!(matches!(
            environments::restore_latest(&fixture.home.rt),
            Err(Error::Refused(Refusal::NoBackup))
        ));
        assert!(before == fixture.tree());
    }

    #[test]
    fn a_write_that_does_not_read_back_puts_the_backup_back() {
        let fixture = Fixture::new();
        fs::write(&fixture.mirror, r#"{"byAccount":{}}"#).unwrap();
        let before = fixture.rows();
        let mut damaged = false;
        let failure = environments::write_observed(
            &fixture.home.rt,
            &[change(A, vec![local("n", "New", 1, "/n")])],
            &mut |store| {
                // Something else got at the value between the write and the check.
                let mut db = DB::open(store, reopen()).unwrap();
                db.put(&account_key(A), b"\x01damaged").unwrap();
                db.flush().unwrap();
                db.close().unwrap();
                damaged = true;
            },
        )
        .unwrap_err();
        assert!(damaged);
        let Error::Failed { cause, recovery } = &failure else {
            panic!("expected a failed write, got {failure:?}");
        };
        assert!(cause.contains("does not read back"), "{cause}");
        assert_eq!(recovery, &Recovery::Restored(fixture.backups()[0].clone()));
        assert!(
            failure.to_string().contains("put back from the backup"),
            "{failure}"
        );

        assert_eq!(fixture.rows(), before);
        assert_eq!(
            fs::read_to_string(&fixture.mirror).unwrap(),
            r#"{"byAccount":{}}"#
        );
        let leftovers: Vec<_> = fs::read_dir(fixture.store.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(leftovers, ["leveldb"]);
        // And the restored store takes a write again.
        fixture
            .write(&[change(A, vec![local("n", "New", 1, "/n")])])
            .unwrap();
        assert_eq!(
            fixture.stored(A)["state"]["presets"][0]["name"],
            json!("New")
        );
    }

    /// No app at the first look, one at every later look.
    struct AppearsLater(AtomicUsize);

    impl ProcessSource for AppearsLater {
        fn processes(&self) -> anyhow::Result<Vec<ProcessInfo>> {
            Ok(if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                Vec::new()
            } else {
                vec![process(77, DESKTOP_APP)]
            })
        }
    }

    #[test]
    fn an_app_that_starts_during_the_write_is_reported() {
        let mut fixture = Fixture::new();
        fixture.home.rt.processes = Arc::new(AppearsLater(AtomicUsize::new(0)));
        let outcome = fixture
            .write(&[change(A, vec![local("n", "New", 1, "/n")])])
            .unwrap();
        assert_eq!(outcome.app_after, AppCheck::Running(vec![77]));
        assert_eq!(outcome.changed, [A]);
        assert_eq!(
            fixture.stored(A)["state"]["presets"][0]["name"],
            json!("New")
        );
    }

    // -----------------------------------------------------------------------------------
    // What a caller that keeps accounts the same needs to know
    // -----------------------------------------------------------------------------------

    #[test]
    fn the_stored_form_is_what_a_write_without_changes_stores() {
        let fixture = Fixture::new();
        let store = fixture.store();
        let Lookup::Known(state) = store.account(A) else {
            panic!("account A should be understood");
        };
        let (presets, defaults) = state.as_stored();
        // Most recently used first, each with the model and effort of its place.
        let names: Vec<&str> = presets
            .iter()
            .map(|preset| preset["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["Beta", "Alpha"]);
        assert_eq!(
            presets[1]["settings"],
            json!({"modelId": "old-model", "effort": "high", "worktree": true})
        );
        assert!(presets[0].get("settings").is_none());
        assert_eq!(
            defaults["local::/work/alpha"],
            json!({"modelId": "old-model", "effort": "high"})
        );
        // The store itself still holds what the page wrote.
        assert_eq!(
            state.presets[0]["settings"],
            json!({"modelId": "old-model", "worktree": true})
        );

        fixture.write(&[change(A, state.presets.clone())]).unwrap();
        let stored = fixture.stored(A);
        assert_eq!(stored["state"]["presets"], Value::Array(presets));
        assert_eq!(stored["state"]["placeDefaults"], Value::Object(defaults));
    }

    #[test]
    fn names_of_environments_kept_per_organisation_are_reported_as_taken() {
        let fixture = Fixture::new();
        let store = fixture.store();
        let taken: Vec<&String> = store.taken_names[A].iter().collect();
        assert_eq!(taken, [&environments::name_key(" Cloud ONE ")]);
        assert!(!store.taken_names.contains_key(B));
    }

    #[test]
    fn busy_names_what_keeps_a_write_from_starting() {
        let mut fixture = Fixture::new();
        assert_eq!(environments::busy(&fixture.home.rt), None);
        {
            let app = LockHolder::hold(HOLD_LOCK, &fixture.store.join("LOCK"));
            let held = environments::busy(&fixture.home.rt).unwrap();
            assert_eq!(held, Refusal::StoreLocked(Some(app.0.id())));
            assert!(held.passes());
        }
        fixture.home.rt.processes = Arc::new(Processes(vec![process(41, DESKTOP_APP)]));
        let running = environments::busy(&fixture.home.rt).unwrap();
        assert_eq!(running, Refusal::AppRunning(vec![41]));
        assert!(running.passes());
        assert!(Refusal::ProcessesUnknown("no table".to_string()).passes());

        // What does not go away by waiting.
        for lasting in [
            Refusal::NoStore,
            Refusal::UnsupportedPlatform,
            Refusal::UnknownForm("another schema".to_string()),
            Refusal::AccountAbsent(C.to_string()),
            Refusal::TooManyPresets {
                account: A.to_string(),
                count: MAX_PRESETS + 1,
            },
        ] {
            assert!(!lasting.passes(), "{lasting}");
        }
        assert_eq!(environments::busy(&Home::new().rt), Some(Refusal::NoStore));
    }

    #[test]
    fn the_stamp_changes_when_the_store_does_and_only_then() {
        let fixture = Fixture::new();
        let layout = &fixture.home.rt.layout;
        let before = environments::stamp(layout);
        assert!(!before.is_empty());
        // Reading copies the store and leaves its files as they are.
        fixture.store();
        assert_eq!(environments::stamp(layout), before);
        fixture
            .write(&[change(A, vec![local("n", "New", 1, "/n")])])
            .unwrap();
        assert_ne!(environments::stamp(layout), before);
        assert_eq!(environments::stamp(&Home::new().rt.layout), "");
    }

    // -----------------------------------------------------------------------------------
    // Restoring, and files that are not what they should be
    // -----------------------------------------------------------------------------------

    /// Write a row as the app would after chatkeep's last write.
    fn app_writes(fixture: &Fixture, key: &[u8], value: &[u8]) {
        let mut db = DB::open(&fixture.store, reopen()).unwrap();
        db.put(key, value).unwrap();
        db.flush().unwrap();
        db.close().unwrap();
    }

    fn table_file(store: &Path) -> PathBuf {
        fs::read_dir(store)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .find(|path| path.extension().is_some_and(|ext| ext == "ldb"))
            .expect("the store has a table file")
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_restore_backs_up_what_is_there_first_so_it_can_be_undone() {
        let fixture = Fixture::new();
        let original = fixture.rows();
        fixture
            .write(&[change(A, vec![local("n", "New", 1, "/n")])])
            .unwrap();
        // The app goes on after that write, also with things that are no environments.
        let later = row_key("https://claude.ai", narrow("draft-of-a-message"));
        app_writes(&fixture, &later, &narrow("typed after the sync"));
        let before_restore = fixture.rows();
        assert!(before_restore.contains_key(&later));

        let restored = environments::restore_latest(&fixture.home.rt).unwrap();
        assert_eq!(fixture.rows(), original);
        // What was there is a backup of its own, and the newest one.
        let backups = fixture.backups();
        assert_eq!(backups.len(), 2);
        assert_eq!(restored.backup, backups[0]);
        assert_eq!(restored.replaced.as_ref(), Some(&backups[1]));
        assert_eq!(read_rows(&backups[1].join("leveldb")), before_restore);
        let leftovers: Vec<_> = fs::read_dir(fixture.store.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(leftovers, ["leveldb"]);
        // The folder and its files are the owner's only, as the app makes them.
        assert_eq!(mode(&fixture.store), 0o700);
        for entry in fs::read_dir(&fixture.store).unwrap().flatten() {
            assert_eq!(mode(&entry.path()), 0o600, "{:?}", entry.file_name());
        }

        // Restoring once more undoes it.
        environments::restore_latest(&fixture.home.rt).unwrap();
        assert_eq!(fixture.rows(), before_restore);
    }

    #[test]
    fn a_restore_that_was_cut_short_between_its_two_moves_is_mended() {
        let fixture = Fixture::new();
        let before = fixture.rows();
        // chatkeep died after it moved the store aside and before the backup was in place.
        let aside = fixture
            .store
            .with_file_name("leveldb.chatkeep-replaced-4242");
        fs::rename(&fixture.store, &aside).unwrap();

        let store = fixture.store();
        assert_eq!(store.accounts.keys().collect::<Vec<_>>(), [A, B]);
        assert!(!aside.exists());
        assert_eq!(fixture.rows(), before);
        // And it takes a write again.
        fixture
            .write(&[change(A, vec![local("n", "New", 1, "/n")])])
            .unwrap();
    }

    #[test]
    fn a_backup_that_cannot_be_read_is_not_put_back_and_the_store_stays() {
        let fixture = Fixture::new();
        fixture
            .write(&[change(A, vec![local("n", "New", 1, "/n")])])
            .unwrap();
        let written = fixture.rows();
        let backup = fixture.backups().remove(0);
        let table = table_file(&backup.join("leveldb"));
        let whole = fs::read(&table).unwrap();
        fs::write(&table, &whole[..whole.len() / 2]).unwrap();

        let failure = environments::restore_latest(&fixture.home.rt).unwrap_err();
        let Error::RestoreFailed { intact, reason, .. } = &failure else {
            panic!("expected a failed restore, got {failure:?}");
        };
        assert!(intact, "{failure}");
        assert!(reason.contains("the backup cannot be read"), "{reason}");
        assert!(
            failure
                .to_string()
                .ends_with("the storage of the Claude app is as it was"),
            "{failure}"
        );
        assert_eq!(fixture.rows(), written);
        let leftovers: Vec<_> = fs::read_dir(fixture.store.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(leftovers, ["leveldb"]);
        // The copy made of what is there was of no use, so it is gone again.
        assert_eq!(fixture.backups(), [backup]);
    }

    #[test]
    fn a_damaged_table_file_is_cannot_be_read_and_never_ends_the_program() {
        let fixture = Fixture::new();
        let table = table_file(&fixture.store);
        let whole = fs::read(&table).unwrap();
        for keep in [1, 7, whole.len() / 2, whole.len() - 8] {
            fs::write(&table, &whole[..keep]).unwrap();
            let read = environments::read(&fixture.home.rt);
            assert!(read.is_err(), "{keep} bytes of {} read fine", whole.len());
            let before = fixture.tree();
            let refused = fixture
                .write(&[change(A, vec![local("n", "New", 1, "/n")])])
                .unwrap_err();
            assert!(matches!(refused, Error::Unchanged(_)), "{refused}");
            assert!(
                before == fixture.tree(),
                "a write that could not start changed files"
            );
        }
    }

    #[test]
    fn a_table_file_damaged_under_the_write_brings_the_backup_back() {
        let fixture = Fixture::new();
        let before = fixture.rows();
        let failure = environments::write_observed(
            &fixture.home.rt,
            &[change(A, vec![local("n", "New", 1, "/n")])],
            &mut |store| {
                let table = table_file(store);
                let whole = fs::read(&table).unwrap();
                fs::write(&table, &whole[..7]).unwrap();
            },
        )
        .unwrap_err();
        let Error::Failed { recovery, .. } = &failure else {
            panic!("expected a failed write, got {failure:?}");
        };
        assert_eq!(recovery, &Recovery::Restored(fixture.backups()[0].clone()));
        assert_eq!(fixture.rows(), before);
    }

    #[test]
    fn a_failed_write_whose_backup_cannot_be_put_back_says_where_the_backup_is() {
        let mut fixture = Fixture::new();
        // The app starts while chatkeep writes: the check after the write fails, and the
        // store cannot be swapped under a running app.
        fixture.home.rt.processes = Arc::new(AppearsLater(AtomicUsize::new(0)));
        let failure = environments::write_observed(
            &fixture.home.rt,
            &[change(A, vec![local("n", "New", 1, "/n")])],
            &mut |store| {
                let mut db = DB::open(store, reopen()).unwrap();
                db.put(&account_key(A), b"\x01damaged").unwrap();
                db.flush().unwrap();
                db.close().unwrap();
            },
        )
        .unwrap_err();
        let Error::Failed { recovery, .. } = &failure else {
            panic!("expected a failed write, got {failure:?}");
        };
        let Recovery::NotRestored { backup, reason } = recovery else {
            panic!("expected the backup not to be put back, got {recovery:?}");
        };
        assert!(reason.contains("is running (pid 77)"), "{reason}");
        // The backup is whole and still there, and the error names it.
        assert_eq!(backup, &fixture.backups()[0]);
        assert!(backup.join("backup.json").is_file());
        let text = failure.to_string();
        assert!(text.contains("could NOT be put back"), "{text}");
        assert!(text.contains(&backup.display().to_string()), "{text}");
        // Once the app is quit, that backup can be put back by hand.
        fixture.home.rt.processes = Arc::new(Processes(Vec::new()));
        environments::restore_latest(&fixture.home.rt).unwrap();
        assert_eq!(
            fixture.stored(A)["state"]["presets"][0]["name"],
            json!("Alpha")
        );
    }

    #[test]
    fn a_write_leaves_the_logs_of_the_app_alone_and_makes_private_files() {
        let fixture = Fixture::new();
        fs::write(fixture.store.join("LOG"), "the app's log").unwrap();
        fs::write(fixture.store.join("LOG.old"), "the app's older log").unwrap();
        for entry in fs::read_dir(&fixture.store).unwrap().flatten() {
            fs::set_permissions(entry.path(), fs::Permissions::from_mode(0o600)).unwrap();
        }
        fixture
            .write(&[change(A, vec![local("n", "New", 1, "/n")])])
            .unwrap();
        let read = |name: &str| fs::read_to_string(fixture.store.join(name)).unwrap();
        assert_eq!(read("LOG"), "the app's log");
        assert_eq!(read("LOG.old"), "the app's older log");
        for entry in fs::read_dir(&fixture.store).unwrap().flatten() {
            assert_eq!(mode(&entry.path()), 0o600, "{:?}", entry.file_name());
        }
    }
}
