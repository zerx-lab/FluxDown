//! Host-authorized drop folders. No request carries a path or a download address.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DropFolderQuery {
    pub before: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DropFolderConfigure {
    pub generation: u64,
    pub enabled: bool,
    pub bt_enabled: bool,
    pub confirm_bt: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DropFolderRetry {
    pub generation: u64,
    pub task_id: String,
    pub revision: u64,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DropFolderStatus {
    pub available: bool,
    pub input: String,
    pub output: String,
    pub generation: u64,
    pub enabled: bool,
    pub bt_enabled: bool,
    pub rules_enabled: bool,
    pub scanning: bool,
    pub scan_id: u64,
    pub issue: String,
    pub created: u32,
    pub duplicates: u32,
    pub failed: u32,
    pub waiting: u32,
    pub results: Vec<DropFolderResult>,
    pub rejections: Vec<DropFolderRejection>,
    pub next_before: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DropFolderResult {
    pub file: String,
    pub line: u32,
    pub code: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DropFolderRejection {
    #[serde(default)]
    pub file: String,
    #[serde(default)]
    pub line: u32,
    pub task_id: String,
    pub revision: u64,
    pub code: String,
}

#[cfg(test)]
mod tests {
    use super::{DropFolderConfigure, DropFolderQuery, DropFolderRetry};
    use serde_json::{from_value, json};

    #[test]
    fn drop_folder_legacy_refusal_has_no_invented_source() {
        let row: super::DropFolderRejection = from_value(json!({
            "taskId":"legacy","revision":1,"code":"bt_rule_no_match"
        }))
        .unwrap();
        assert!(row.file.is_empty());
        assert_eq!(row.line, 0);
    }

    #[test]
    fn drop_folder_never_accepts_client_paths() {
        assert!(from_value::<DropFolderQuery>(json!({"path":"/tmp"})).is_err());
        assert!(from_value::<DropFolderConfigure>(json!({"generation":2,"enabled":true,"btEnabled":false,"confirmBt":false,"input":"/tmp"})).is_err());
        assert!(
            from_value::<DropFolderRetry>(
                json!({"taskId":"a","generation":2,"revision":1,"saveDir":"/tmp"})
            )
            .is_err()
        );
    }
}
