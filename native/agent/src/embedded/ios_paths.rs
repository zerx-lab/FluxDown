use std::path::Path;

use fluxdown_protocol::{AgentPreferencesDto, CUSTOM_CATEGORIES_PREF_KEY};
use serde_json::Value;

#[path = "../../../ios_documents.rs"]
mod ios_documents;

pub(super) fn rebase_categories(preferences: &mut AgentPreferencesDto, dir: &Path) -> bool {
    let Some(categories) = preferences.values.get_mut(CUSTOM_CATEGORIES_PREF_KEY) else {
        return false;
    };
    let Some(documents) = ios_documents::Documents::from_data_dir(dir) else {
        return false;
    };
    // Legacy clients persisted the category array as a JSON string.
    let changed = if let Value::String(raw) = categories {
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
    };
    if changed {
        preferences.revision = preferences.revision.saturating_add(1);
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::{AgentPreferencesDto, CUSTOM_CATEGORIES_PREF_KEY, Path, Value, rebase_categories};
    use serde_json::json;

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
            assert!(rebase_categories(&mut prefs, Path::new(&dir)));
            assert!(!rebase_categories(&mut prefs, Path::new(&dir)));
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
