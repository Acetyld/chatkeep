//! A fake page storage of the Claude desktop app: the LevelDB database its page keeps the
//! saved environments in, with one key per account, as Chromium lays it out.

use super::claude_home::Home;
use rusty_leveldb::compressor::SnappyCompressor;
use rusty_leveldb::{CompressorId, DB, LdbIterator, Options};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

const ORIGIN: &str = "https://claude.ai";
const PREFIX: &str = "persisted.ccd-session-presets.";

/// Text as Chromium stores it: one byte per character when every character fits, UTF-16
/// little endian otherwise.
fn encode(text: &str) -> Vec<u8> {
    if text.chars().all(|c| (c as u32) < 256) {
        std::iter::once(1)
            .chain(text.chars().map(|c| c as u8))
            .collect()
    } else {
        std::iter::once(0)
            .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
            .collect()
    }
}

fn decode(bytes: &[u8]) -> String {
    match bytes[0] {
        1 => bytes[1..].iter().map(|&byte| char::from(byte)).collect(),
        _ => {
            let units: Vec<u16> = bytes[1..]
                .chunks(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            String::from_utf16(&units).unwrap()
        }
    }
}

fn account_key(account: &str) -> Vec<u8> {
    [
        b"_".as_slice(),
        ORIGIN.as_bytes(),
        &[0],
        &encode(&format!("{PREFIX}{account}")),
    ]
    .concat()
}

fn varint(mut value: u64, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// The record Chromium keeps of an origin: when it changed, and how large it is.
fn meta(size: u64) -> Vec<u8> {
    let mut out = Vec::new();
    for (field, value) in [(1u64, 13_300_000_000_000_000u64), (2, size)] {
        varint(field << 3, &mut out);
        varint(value, &mut out);
    }
    out
}

fn options(create: bool) -> Options {
    Options {
        create_if_missing: create,
        compressor: SnappyCompressor::ID,
        ..Options::default()
    }
}

pub fn dir(home: &Home) -> PathBuf {
    home.rt
        .layout
        .desktop_dir
        .clone()
        .unwrap()
        .join("Local Storage")
        .join("leveldb")
}

/// The file the app mirrors the environments into.
pub fn mirror(home: &Home) -> PathBuf {
    home.rt
        .layout
        .desktop_dir
        .clone()
        .unwrap()
        .join("ccd-session-presets.json")
}

/// Write one row straight into the database.
pub fn put_raw(home: &Home, key: &[u8], value: &[u8]) {
    let mut db = DB::open(dir(home), options(false)).unwrap();
    db.put(key, value).unwrap();
    db.flush().unwrap();
    db.close().unwrap();
}

/// A store in the form chatkeep knows, with a key for each of `accounts` holding these
/// presets.
pub fn create(home: &Home, accounts: &[(&str, Vec<Value>)]) {
    let store = dir(home);
    fs::create_dir_all(&store).unwrap();
    let mut db = DB::open(&store, options(true)).unwrap();
    db.put(b"VERSION", b"1").unwrap();
    db.put(format!("META:{ORIGIN}").as_bytes(), &meta(0))
        .unwrap();
    db.flush().unwrap();
    db.close().unwrap();
    drop(db);
    for (account, presets) in accounts {
        put_state(home, account, json!({"presets": presets}));
    }
}

/// Store `state` as the whole state of `account`, as the app's page would save it.
pub fn put_state(home: &Home, account: &str, state: Value) {
    let text = json!({"state": state, "version": 4}).to_string();
    put_raw(home, &account_key(account), &encode(&text));
}

/// Store the environments the page keeps for one organisation of `account`: the cloud ones.
pub fn put_organisation(home: &Home, account: &str, organisation: &str, presets: Vec<Value>) {
    let text = json!({"state": {"presets": presets}, "version": 4}).to_string();
    put_raw(
        home,
        &account_key(&format!("{account}.{organisation}")),
        &encode(&text),
    );
}

/// Store a value for `account` that is not what the page writes.
pub fn put_text(home: &Home, account: &str, text: &str) {
    put_raw(home, &account_key(account), &encode(text));
}

/// Make the database one of a schema chatkeep does not know.
pub fn make_unknown(home: &Home) {
    put_raw(home, b"VERSION", b"2");
}

/// Every row of the store, read from a copy so the store itself stays as it is.
fn rows(home: &Home) -> BTreeMap<Vec<u8>, Vec<u8>> {
    let temp = tempfile::tempdir().unwrap();
    for entry in fs::read_dir(dir(home)).unwrap().flatten() {
        fs::copy(entry.path(), temp.path().join(entry.file_name())).unwrap();
    }
    let mut db = DB::open(temp.path(), options(false)).unwrap();
    let mut iter = db.new_iter().unwrap();
    let mut found = BTreeMap::new();
    let (mut key, mut value) = (Vec::new(), Vec::new());
    while iter.advance() {
        assert!(iter.current(&mut key, &mut value));
        found.insert(key.clone(), value.clone());
    }
    drop(iter);
    db.close().unwrap();
    found
}

/// The state the store holds for `account`.
pub fn state(home: &Home, account: &str) -> Value {
    let value = rows(home)
        .remove(&account_key(account))
        .expect("the account has a key in the store");
    let envelope: Value = serde_json::from_str(&decode(&value)).unwrap();
    envelope["state"].clone()
}

pub fn presets(home: &Home, account: &str) -> Vec<Value> {
    state(home, account)["presets"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// The preset of `account` with this exact name.
pub fn preset(home: &Home, account: &str, name: &str) -> Option<Value> {
    presets(home, account)
        .into_iter()
        .find(|preset| preset["name"] == json!(name))
}

pub fn names(home: &Home, account: &str) -> Vec<String> {
    let mut names: Vec<String> = presets(home, account)
        .iter()
        .map(|preset| preset["name"].as_str().unwrap().to_string())
        .collect();
    names.sort();
    names
}

/// Change the state of `account` as the app would when the user edits something.
pub fn edit(home: &Home, account: &str, change: impl FnOnce(&mut Value)) {
    let mut state = state(home, account);
    change(&mut state);
    put_state(home, account, state);
}

/// A local environment as the app stores it.
pub fn local(id: &str, name: &str, cwd: &str, last_used: u64) -> Value {
    json!({"id": id, "name": name, "createdAt": 1000, "lastUsedAt": last_used,
           "target": {"kind": "local", "cwd": cwd}})
}

/// Give the preset named `name` another folder to start in.
pub fn move_to(home: &Home, account: &str, name: &str, cwd: &str) {
    edit(home, account, |state| {
        for preset in state["presets"].as_array_mut().unwrap() {
            if preset["name"] == json!(name) {
                preset["target"]["cwd"] = json!(cwd);
            }
        }
    });
}

/// Set the model the app remembers for the folder `cwd`, as picking one in the app does: for
/// the place, and in every preset that starts there.
pub fn set_model(home: &Home, account: &str, cwd: &str, model: &str) {
    edit(home, account, |state| {
        state["placeDefaults"][format!("local::{cwd}")]["modelId"] = json!(model);
        for preset in state["presets"].as_array_mut().unwrap() {
            if preset["target"]["cwd"] == json!(cwd) {
                preset["settings"]["modelId"] = json!(model);
            }
        }
    });
}

/// Take the preset named `name` out of the list, as deleting it in the app does.
pub fn delete(home: &Home, account: &str, name: &str) {
    edit(home, account, |state| {
        state["presets"]
            .as_array_mut()
            .unwrap()
            .retain(|preset| preset["name"] != json!(name));
    });
}

pub fn rename(home: &Home, account: &str, from: &str, to: &str) {
    edit(home, account, |state| {
        for preset in state["presets"].as_array_mut().unwrap() {
            if preset["name"] == json!(from) {
                preset["name"] = json!(to);
            }
        }
    });
}

pub fn add(home: &Home, account: &str, preset: Value) {
    edit(home, account, |state| {
        state["presets"].as_array_mut().unwrap().push(preset);
    });
}

/// Cut a table file of the store in half, as a copy taken while the app wrote it can be.
/// The store gets a table file first when it has none.
pub fn damage_table(home: &Home) {
    let table = || {
        fs::read_dir(dir(home))
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .find(|path| path.extension().is_some_and(|ext| ext == "ldb"))
    };
    if table().is_none() {
        let mut db = DB::open(
            dir(home),
            Options {
                write_buffer_size: 4096,
                ..options(false)
            },
        )
        .unwrap();
        // Large enough to leave the write buffer.
        db.put(
            b"_https://example.com\0\x01filler",
            "lorem ipsum ".repeat(2000).as_bytes(),
        )
        .unwrap();
        db.put(b"_https://example.com\0\x01after", b"\x01x")
            .unwrap();
        db.flush().unwrap();
        db.close().unwrap();
    }
    let table = table().expect("the store has a table file");
    let whole = fs::read(&table).unwrap();
    fs::write(&table, &whole[..whole.len() / 2]).unwrap();
}
