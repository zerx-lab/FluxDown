use std::path::Path;

use fluxdown_protocol::{AgentPreferencesDto, CUSTOM_CATEGORIES_PREF_KEY};
use serde_json::Value;

#[path = "../../../ios_documents.rs"]
mod ios_documents;
use ios_documents::Documents;

/// Device-local preferences that hold directories: one path, a list of paths,
/// or lists keyed by category id (`web/src/lib/saveDirHistory.ts`).
const DIRECTORY_KEYS: [&str; 3] = [
    "download.last_save_dir",
    "download.save_dir_history",
    "download.category_save_dir_history",
];

/// An app update moves the container; stored directories follow it. Returns
/// whether anything changed.
pub(super) fn rebase_preferences(preferences: &mut AgentPreferencesDto, dir: &Path) -> bool {
    let Some(documents) = Documents::from_data_dir(dir) else {
        return false;
    };
    let mut changed = preferences
        .values
        .get_mut(CUSTOM_CATEGORIES_PREF_KEY)
        .is_some_and(|categories| rebase_categories(&documents, categories));
    for key in DIRECTORY_KEYS {
        if let Some(value) = preferences.values.get_mut(key) {
            changed |= rebase_directories(&documents, value);
        }
    }
    if changed {
        preferences.revision = preferences.revision.saturating_add(1);
    }
    changed
}

fn rebase_directories(documents: &Documents<'_>, value: &mut Value) -> bool {
    let mut changed = false;
    match value {
        Value::Array(items) => {
            for item in items {
                changed |= rebase_directories(documents, item);
            }
        }
        Value::Object(fields) => {
            for item in fields.values_mut() {
                changed |= rebase_directories(documents, item);
            }
        }
        _ => changed = documents.rebase_value(value),
    }
    changed
}

fn rebase_categories(documents: &Documents<'_>, categories: &mut Value) -> bool {
    // Legacy clients persisted the category array as a JSON string.
    if let Value::String(raw) = categories {
        let mut list = match serde_json::from_str::<Value>(raw) {
            Ok(list) => list,
            Err(error) => {
                tracing::warn!(%error, "preserving invalid category preferences during iOS migration");
                return false;
            }
        };
        if !documents.rebase_categories(&mut list) {
            return false;
        }
        *raw = list.to_string();
        true
    } else {
        documents.rebase_categories(categories)
    }
}

#[cfg(test)]
mod tests {
    use super::{AgentPreferencesDto, CUSTOM_CATEGORIES_PREF_KEY, Path, Value, rebase_preferences};
    use serde_json::json;

    #[test]
    fn remembered_directories_follow_the_container_and_others_stay() {
        let old = |id: char| {
            let id = id.to_string();
            format!(
                "/var/mobile/Containers/Data/Application/{}-{}-{}-{}-{}/Documents",
                id.repeat(8),
                id.repeat(4),
                id.repeat(4),
                id.repeat(4),
                id.repeat(12)
            )
        };
        let home = "/var/mobile/Containers/Data/Application/22222222-2222-2222-2222-222222222222";
        let dir = format!("{home}/Library/Application Support/fluxdown");
        let now = format!("{home}/Documents");
        let mut prefs = AgentPreferencesDto::default();
        for (key, value) in [
            (
                "download.last_save_dir",
                json!(format!("{}/Movies", old('1'))),
            ),
            (
                "download.save_dir_history",
                json!([old('1'), old('3'), "/nas/Documents"]),
            ),
            (
                "download.category_save_dir_history",
                json!({"video": [old('3')], "other": []}),
            ),
            ("download.note", json!(old('1'))),
        ] {
            prefs.values.insert(key.into(), value);
        }
        assert!(rebase_preferences(&mut prefs, Path::new(&dir)));
        assert!(!rebase_preferences(&mut prefs, Path::new(&dir)));
        assert_eq!(prefs.revision, 1);
        assert_eq!(
            prefs.values["download.last_save_dir"],
            json!(format!("{now}/Movies"))
        );
        assert_eq!(
            prefs.values["download.save_dir_history"],
            json!([now, now, "/nas/Documents"])
        );
        assert_eq!(
            prefs.values["download.category_save_dir_history"],
            json!({"video": [now], "other": []})
        );
        assert_eq!(prefs.values["download.note"], json!(old('1')));
    }

    #[test]
    fn preserves_local_category_shapes_and_only_updates_directory_fields_once() {
        let old = "/private/var/mobile/Containers/Data/Application/11111111-1111-1111-1111-111111111111/Documents";
        let home = "/var/mobile/Containers/Data/Application/22222222-2222-2222-2222-222222222222";
        let dir = format!("{home}/Library/Application Support/fluxdown");
        let list =
            json!([{"id":"a", "saveDir":old, "name":old}, {"id":"b", "saveDir":"/nas/Documents"}]);
        for value in [list.clone(), Value::String(list.to_string())] {
            let encoded = value.is_string();
            let mut prefs = AgentPreferencesDto::default();
            prefs
                .values
                .insert(CUSTOM_CATEGORIES_PREF_KEY.into(), value);
            assert!(rebase_preferences(&mut prefs, Path::new(&dir)));
            assert!(!rebase_preferences(&mut prefs, Path::new(&dir)));
            assert_eq!(prefs.revision, 1);
            let stored = &prefs.values[CUSTOM_CATEGORIES_PREF_KEY];
            assert_eq!(stored.is_string(), encoded);
            let mut expected = list.clone();
            expected[0]["saveDir"] = json!(format!("{home}/Documents"));
            if encoded {
                assert_eq!(stored, &Value::String(expected.to_string()));
            } else {
                assert_eq!(stored, &expected);
            }
        }
    }
}
