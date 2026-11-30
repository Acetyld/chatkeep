//! The rules the app's page applies to saved environments, so that what chatkeep writes is
//! what the page itself would have stored: which presets it keeps, how a place is named, and
//! where model and effort live.

use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

use super::PlaceDefaults;

/// Settings the page keeps when they are non-empty text, in the order it writes them.
const TEXT_SETTINGS: [&str; 4] = ["modelId", "effort", "chipLevel", "branch"];
/// Settings the page keeps when they are true or false.
const FLAG_SETTINGS: [&str; 2] = ["worktree", "fastMode"];
/// The two settings that belong to the preset itself. Every other one belongs to the place.
const PRESET_SETTINGS: [&str; 2] = ["worktree", "branch"];

fn filled(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|text| !text.is_empty())
}

/// Absent, or non-empty text. A key that is present with `null` counts as wrong, as it does
/// for the page.
fn absent_or_filled(target: &Map<String, Value>, key: &str) -> bool {
    !target.contains_key(key) || filled(target.get(key))
}

fn folders_ok(target: &Map<String, Value>) -> bool {
    match target.get("additionalFolders") {
        None => true,
        Some(Value::Array(folders)) => folders.iter().all(|folder| filled(Some(folder))),
        Some(_) => false,
    }
}

fn variant_ok(variant: &str) -> bool {
    (1..=16).contains(&variant.len())
        && variant
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_-".contains(&byte))
}

/// Why the page would drop this preset on load, or nothing when it keeps it. Only presets of
/// this computer (local and SSH) belong in the account's key; the others live per
/// organisation.
pub fn preset_problem(preset: &Value) -> Option<String> {
    let Some(preset) = preset.as_object() else {
        return Some("it is not an object".to_string());
    };
    if !filled(preset.get("id")) {
        return Some("its id is not a non-empty text".to_string());
    }
    if !preset.get("name").is_some_and(Value::is_string) {
        return Some("its name is not text".to_string());
    }
    for key in ["createdAt", "lastUsedAt"] {
        if !preset.get(key).is_some_and(Value::is_number) {
            return Some(format!("its {key} is not a number"));
        }
    }
    let Some(target) = preset.get("target").and_then(Value::as_object) else {
        return Some("it has no target".to_string());
    };
    target_problem(target)
}

fn target_problem(target: &Map<String, Value>) -> Option<String> {
    match target.get("kind").and_then(Value::as_str) {
        Some("local") => {
            let Some(cwd) = target.get("cwd").and_then(Value::as_str) else {
                return Some("its local target has no folder".to_string());
            };
            if cwd.is_empty() {
                // The folderless environment carries nothing but its kind.
                let extra = [
                    "wslDistro",
                    "variant",
                    "additionalFolders",
                    "folderSettings",
                ]
                .iter()
                .any(|key| target.contains_key(*key));
                return extra
                    .then(|| "its folderless local target carries more than a kind".into());
            }
            if !absent_or_filled(target, "wslDistro") {
                return Some("its WSL distribution is not a non-empty text".to_string());
            }
            match target.get("variant") {
                None => {}
                Some(Value::String(variant)) if variant_ok(variant) => {}
                Some(_) => {
                    return Some(
                        "its variant is not 1 to 16 of a-z, 0-9, underscore or hyphen".to_string(),
                    );
                }
            }
            (!folders_ok(target)).then(|| "its extra folders are not a list of paths".to_string())
        }
        Some("ssh") => {
            if !filled(target.get("sshConfigId")) {
                return Some("its SSH target names no connection".to_string());
            }
            match target.get("cwd") {
                Some(Value::Null) => {}
                Some(Value::String(cwd)) if !cwd.is_empty() => {}
                _ => return Some("its SSH folder is neither a path nor null".to_string()),
            }
            (!folders_ok(target)).then(|| "its extra folders are not a list of paths".to_string())
        }
        Some(kind @ ("cloud" | "bridge")) => Some(format!(
            "a {kind} environment is stored per organisation, not with the account"
        )),
        _ => Some("its target is neither local nor SSH".to_string()),
    }
}

/// The name under which the page remembers model and effort for a target:
/// `local:<wslDistro>:<cwd>` with `#<variant>` when there is one, or `ssh:<configId>:<cwd>`.
/// Nothing for a target that is not local or SSH.
pub fn place_key(target: &Value) -> Option<String> {
    let text = |key: &str| target.get(key).and_then(Value::as_str);
    match text("kind")? {
        "local" => {
            let mut key = format!("local:{}:{}", text("wslDistro").unwrap_or(""), text("cwd")?);
            if let Some(variant) = text("variant").filter(|variant| !variant.is_empty()) {
                key.push('#');
                key.push_str(variant);
            }
            Some(key)
        }
        "ssh" => Some(format!(
            "ssh:{}:{}",
            text("sshConfigId")?,
            text("cwd").map(without_trailing_slashes).unwrap_or("")
        )),
        _ => None,
    }
}

/// Whether a place name belongs in the account's key: the page keeps `local:` and `ssh:`
/// places there and every other one per organisation.
pub(super) fn is_machine_place(place: &str) -> bool {
    place.starts_with("local:") || place.starts_with("ssh:")
}

/// The page compares remote folders without their trailing slashes, but leaves a root (`/`,
/// `C:/`) as typed.
fn without_trailing_slashes(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    let drive = trimmed.strip_prefix('/').unwrap_or(trimmed).as_bytes();
    let is_drive = drive.len() == 2 && drive[0].is_ascii_alphabetic() && drive[1] == b':';
    if trimmed.is_empty() || is_drive {
        path
    } else {
        trimmed
    }
}

/// The settings the page keeps of a settings object, in its order. Anything of another name
/// or type is dropped, as the page drops it.
fn kept_settings(settings: Option<&Value>) -> Map<String, Value> {
    let mut kept = Map::new();
    let Some(settings) = settings.and_then(Value::as_object) else {
        return kept;
    };
    for key in TEXT_SETTINGS {
        if filled(settings.get(key)) {
            kept.insert(key.to_string(), settings[key].clone());
        }
    }
    for key in FLAG_SETTINGS {
        if settings.get(key).is_some_and(Value::is_boolean) {
            kept.insert(key.to_string(), settings[key].clone());
        }
    }
    kept
}

/// A name as the page compares names: without outer spaces, ignoring case.
pub(super) fn name_key(name: &str) -> String {
    name.trim().to_lowercase()
}

/// The first name that occurs twice among `presets`, or that `taken` already holds.
pub(super) fn duplicate_name(presets: &[Value], taken: &BTreeSet<String>) -> Option<String> {
    let mut seen = taken.clone();
    for preset in presets {
        let name = preset.get("name").and_then(Value::as_str).unwrap_or("");
        if !seen.insert(name_key(name)) {
            return Some(name.to_string());
        }
    }
    None
}

/// The first id that occurs twice.
pub(super) fn duplicate_id(presets: &[Value]) -> Option<String> {
    let mut seen = BTreeSet::new();
    presets
        .iter()
        .filter_map(|preset| preset.get("id").and_then(Value::as_str))
        .find(|id| !seen.insert(*id))
        .map(str::to_string)
}

/// The state as it must be stored: the new presets and place defaults in, every other field
/// as it was.
///
/// Model, effort, chip level and fast mode belong to the place. On load the page lets
/// `placeDefaults[place]` win over what a preset carries, and on save it copies the place's
/// values into every preset of that place. Both sides are written here, so the page finds
/// the same answer whichever one it reads.
pub(super) fn merged_state(
    state: &Map<String, Value>,
    presets: &[Value],
    changes: &BTreeMap<String, Option<PlaceDefaults>>,
) -> Map<String, Value> {
    let mut defaults = state
        .get("placeDefaults")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut cleared = BTreeSet::new();
    for (place, change) in changes {
        let entry = change
            .as_ref()
            .map(PlaceDefaults::to_map)
            .unwrap_or_default();
        if entry.is_empty() {
            defaults.shift_remove(place);
            cleared.insert(place.as_str());
        } else {
            defaults.insert(place.clone(), Value::Object(entry));
        }
    }

    // Most recently used first, as the page keeps them. The sort is stable, like the page's.
    let mut presets = presets.to_vec();
    presets.sort_by(|a, b| last_used(b).total_cmp(&last_used(a)));

    for preset in &mut presets {
        let Some(place) = preset.get("target").and_then(place_key) else {
            continue;
        };
        let mut own = kept_settings(preset.get("settings"));
        let mut of_preset = Map::new();
        // Worktree first, then branch: the order the page builds this part in.
        for key in PRESET_SETTINGS {
            if let Some(value) = own.shift_remove(key) {
                of_preset.insert(key.to_string(), value);
            }
        }
        if cleared.contains(place.as_str()) {
            // The caller asked for a place without defaults. Left in the preset, the page
            // would take the values from there and remember them for the place again.
            own.clear();
        }
        let mut settings = kept_settings(defaults.get(&place));
        if settings.is_empty() && !own.is_empty() {
            // The page does the same on load: a place without defaults takes them from its
            // most recently used preset.
            defaults.insert(place, Value::Object(own.clone()));
            settings = own;
        }
        settings.extend(of_preset);
        let Some(preset) = preset.as_object_mut() else {
            continue;
        };
        if settings.is_empty() {
            preset.shift_remove("settings");
        } else {
            preset.insert("settings".to_string(), Value::Object(settings));
        }
    }

    let mut merged = state.clone();
    merged.insert("presets".to_string(), Value::Array(presets));
    merged.insert("placeDefaults".to_string(), Value::Object(defaults));
    merged
}

fn last_used(preset: &Value) -> f64 {
    preset
        .get("lastUsedAt")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
}

/// True for what JavaScript calls truthy: the page tests several fields that way.
pub(super) fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn preset(target: Value) -> Value {
        json!({"id": "p", "name": "P", "createdAt": 1, "lastUsedAt": 2, "target": target})
    }

    #[test]
    fn presets_the_page_keeps_pass() {
        for target in [
            json!({"kind": "local", "cwd": ""}),
            json!({"kind": "local", "cwd": "/a"}),
            json!({"kind": "local", "cwd": "/a", "wslDistro": "Ubuntu", "variant": "v_1-x",
                "additionalFolders": ["/b"], "folderSettings": {"/b": {"worktree": true}}}),
            json!({"kind": "ssh", "sshConfigId": "c", "cwd": null}),
            json!({"kind": "ssh", "sshConfigId": "c", "cwd": "/srv", "additionalFolders": []}),
        ] {
            assert_eq!(preset_problem(&preset(target.clone())), None, "{target}");
        }
    }

    #[test]
    fn presets_the_page_drops_are_named() {
        for target in [
            json!(null),
            json!({"kind": "local"}),
            json!({"kind": "local", "cwd": 1}),
            json!({"kind": "local", "cwd": "", "variant": "a"}),
            json!({"kind": "local", "cwd": "/a", "wslDistro": ""}),
            json!({"kind": "local", "cwd": "/a", "wslDistro": null}),
            json!({"kind": "local", "cwd": "/a", "variant": "Upper"}),
            json!({"kind": "local", "cwd": "/a", "variant": "seventeen-chars-x"}),
            json!({"kind": "local", "cwd": "/a", "additionalFolders": [""]}),
            json!({"kind": "local", "cwd": "/a", "additionalFolders": "/b"}),
            json!({"kind": "ssh", "sshConfigId": "", "cwd": null}),
            json!({"kind": "ssh", "sshConfigId": "c"}),
            json!({"kind": "ssh", "sshConfigId": "c", "cwd": ""}),
            json!({"kind": "cloud", "worker": {"type": "pool", "id": "x"}, "repos": []}),
            json!({"kind": "bridge", "environmentId": "e"}),
            json!({"kind": "other"}),
        ] {
            assert!(
                preset_problem(&preset(target.clone())).is_some(),
                "{target}"
            );
        }
        let ok = json!({"kind": "local", "cwd": "/a"});
        for broken in [
            json!("text"),
            json!({"id": "", "name": "P", "createdAt": 1, "lastUsedAt": 2, "target": ok}),
            json!({"id": 5, "name": "P", "createdAt": 1, "lastUsedAt": 2, "target": ok}),
            json!({"id": "p", "name": null, "createdAt": 1, "lastUsedAt": 2, "target": ok}),
            json!({"id": "p", "name": "P", "createdAt": "1", "lastUsedAt": 2, "target": ok}),
            json!({"id": "p", "name": "P", "createdAt": 1, "target": ok}),
        ] {
            assert!(preset_problem(&broken).is_some(), "{broken}");
        }
    }

    #[test]
    fn a_place_is_named_as_the_page_names_it() {
        let key = |target: Value| place_key(&target).unwrap();
        assert_eq!(key(json!({"kind": "local", "cwd": "/a/b"})), "local::/a/b");
        assert_eq!(key(json!({"kind": "local", "cwd": ""})), "local::");
        assert_eq!(
            key(json!({"kind": "local", "cwd": "/a", "wslDistro": "Ubuntu", "variant": "x"})),
            "local:Ubuntu:/a#x"
        );
        assert_eq!(
            key(json!({"kind": "ssh", "sshConfigId": "c", "cwd": null})),
            "ssh:c:"
        );
        assert_eq!(
            key(json!({"kind": "ssh", "sshConfigId": "c", "cwd": "/srv//"})),
            "ssh:c:/srv"
        );
        assert_eq!(
            key(json!({"kind": "ssh", "sshConfigId": "c", "cwd": "/"})),
            "ssh:c:/"
        );
        assert_eq!(
            key(json!({"kind": "ssh", "sshConfigId": "c", "cwd": "C:/"})),
            "ssh:c:C:/"
        );
        assert_eq!(
            key(json!({"kind": "ssh", "sshConfigId": "c", "cwd": "/C:/"})),
            "ssh:c:/C:/"
        );
        assert_eq!(
            place_key(&json!({"kind": "bridge", "environmentId": "e"})),
            None
        );
    }

    #[test]
    fn names_compare_without_case_and_outer_spaces() {
        let named = |name: &str| json!({"name": name});
        assert_eq!(
            duplicate_name(&[named("Work"), named("  work ")], &BTreeSet::new()),
            Some("  work ".to_string())
        );
        assert_eq!(
            duplicate_name(&[named("Work"), named("Wor k")], &BTreeSet::new()),
            None
        );
        let taken = BTreeSet::from([name_key("Cloud One")]);
        assert_eq!(
            duplicate_name(&[named("cloud one")], &taken),
            Some("cloud one".to_string())
        );
    }

    #[test]
    fn only_known_settings_survive() {
        let kept = kept_settings(Some(&json!({
            "fastMode": true, "permissionMode": "plan", "effort": "", "modelId": "m",
            "worktree": "yes", "branch": "main", "chipLevel": 3
        })));
        assert_eq!(
            Value::Object(kept).to_string(),
            r#"{"modelId":"m","branch":"main","fastMode":true}"#
        );
        assert!(kept_settings(Some(&json!("text"))).is_empty());
        assert!(kept_settings(None).is_empty());
    }

    #[test]
    fn truthy_follows_javascript() {
        for value in [json!(true), json!(1), json!("x"), json!({}), json!([])] {
            assert!(truthy(Some(&value)), "{value}");
        }
        for value in [json!(false), json!(0), json!(""), json!(null)] {
            assert!(!truthy(Some(&value)), "{value}");
        }
        assert!(!truthy(None));
    }
}
