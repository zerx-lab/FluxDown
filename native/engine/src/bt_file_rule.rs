//! Local suggestions for selecting files in a torrent. No BT runtime is required.

use serde::de::{self, MapAccess, Visitor, value::MapAccessDeserializer};
use serde::{Deserialize, Deserializer, Serialize};

use crate::model::BtFileEntry;

/// Configuration key for the single JSON file-selection policy.
pub const KEY: &str = "bt_file_rule_policy";

const fn policy_version() -> u32 {
    1
}

const MIB: i64 = 1 << 20;
const SUBTITLES: [&str; 6] = ["srt", "ass", "ssa", "vtt", "sub", "idx"];

/// A validated policy. Extension lists contain up to 64 ASCII alphanumeric
/// suffixes of 1–16 characters without dots. The size threshold is 0–1 TiB.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Policy {
    format_version: u32,
    /// Whether to suggest a selection. Disabled policies leave selection to the caller.
    pub enabled: bool,
    include_extensions: Vec<String>,
    exclude_extensions: Vec<String>,
    #[serde(rename = "minSizeMiB")]
    min_size_mib: u32,
    keep_subtitles: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            format_version: policy_version(),
            enabled: false,
            include_extensions: Vec::new(),
            exclude_extensions: Vec::new(),
            min_size_mib: 0,
            keep_subtitles: false,
        }
    }
}

impl<'de> Deserialize<'de> for Policy {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // A derived struct alone would also accept a positional JSON array.
        struct PolicyVisitor;

        impl<'de> Visitor<'de> for PolicyVisitor {
            type Value = Policy;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a BT file rule object")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Policy, A::Error> {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase", deny_unknown_fields)]
                struct Fields {
                    #[serde(default = "policy_version")]
                    format_version: u32,
                    enabled: bool,
                    include_extensions: Vec<String>,
                    exclude_extensions: Vec<String>,
                    #[serde(rename = "minSizeMiB")]
                    min_size_mib: u32,
                    keep_subtitles: bool,
                }

                let fields = Fields::deserialize(MapAccessDeserializer::new(map))?;
                if fields.format_version != policy_version() {
                    return Err(de::Error::custom("unsupported BT policy formatVersion"));
                }
                for group in [&fields.include_extensions, &fields.exclude_extensions] {
                    if group.len() > 64 {
                        return Err(de::Error::custom("at most 64 extensions per list"));
                    }
                    if group.iter().any(|ext| {
                        !(1..=16).contains(&ext.len())
                            || !ext.bytes().all(|b| b.is_ascii_alphanumeric())
                    }) {
                        return Err(de::Error::custom("expected 1–16 ASCII letters or digits"));
                    }
                }
                if fields.min_size_mib > 1_048_576 {
                    return Err(de::Error::custom("minSizeMiB exceeds 1048576"));
                }
                Ok(Policy {
                    format_version: fields.format_version,
                    enabled: fields.enabled,
                    include_extensions: fields.include_extensions,
                    exclude_extensions: fields.exclude_extensions,
                    min_size_mib: fields.min_size_mib,
                    keep_subtitles: fields.keep_subtitles,
                })
            }
        }

        deserializer.deserialize_map(PolicyVisitor)
    }
}

impl Policy {
    /// Parse a stored policy. Only the empty string represents an unset policy;
    /// otherwise all five JSON fields are required, even when disabled.
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.is_empty() {
            return Ok(Self::default());
        }
        serde_json::from_str(raw).map_err(|error| error.to_string())
    }

    /// Return original torrent indices in input order, or no suggestions if disabled.
    /// Final extensions match case-insensitively. Exclusions take precedence over
    /// subtitles, which can bypass both the inclusion list and minimum size.
    pub fn suggested(&self, files: &[BtFileEntry]) -> Vec<i32> {
        if !self.enabled {
            return Vec::new();
        }
        let minimum = i64::from(self.min_size_mib) * MIB;
        files
            .iter()
            .filter(|file| {
                let name = file.path.rsplit(['/', '\\']).next().unwrap_or_default();
                let ext = name
                    .rsplit_once('.')
                    .filter(|(stem, _)| !stem.is_empty())
                    .map_or("", |(_, ext)| ext);
                let listed =
                    |list: &[String]| list.iter().any(|item| item.eq_ignore_ascii_case(ext));
                if listed(&self.exclude_extensions) {
                    return false;
                }
                (self.keep_subtitles && SUBTITLES.iter().any(|item| item.eq_ignore_ascii_case(ext)))
                    || (file.size >= minimum
                        && (self.include_extensions.is_empty() || listed(&self.include_extensions)))
            })
            .map(|file| file.index)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{BtFileEntry, MIB, Policy};

    fn file(index: i32, path: &str, size: i64) -> BtFileEntry {
        BtFileEntry {
            index,
            path: path.into(),
            size,
        }
    }

    #[test]
    fn final_extension_and_inclusive_size_preserve_torrent_indices() {
        let policy = Policy::parse(
            r#"{"enabled":true,"includeExtensions":["MkV","mp4"],"excludeExtensions":["MP4"],"minSizeMiB":1,"keepSubtitles":false}"#,
        )
        .unwrap();
        let files = [
            file(9, "dir/movie.en.MKV", MIB),
            file(6, "movie.mkv.zip", MIB),
            file(5, "movie.mkv", MIB - 1),
            file(7, "movie.mp4", MIB),
            file(1, "dir.mkv/README", MIB),
            file(4, "dir\\.mkv", MIB),
            file(2, "movie.mkv", MIB + 1),
        ];
        assert_eq!(policy.suggested(&files), [9, 2]);
    }

    #[test]
    fn subtitles_bypass_both_filters_but_not_exclusions() {
        let mut policy = Policy::parse(
            r#"{"enabled":true,"includeExtensions":["mkv"],"excludeExtensions":["sRt"],"minSizeMiB":1048576,"keepSubtitles":true}"#,
        )
        .unwrap();
        let files = [
            file(0, "a.SRT", 1),
            file(1, "a.ass", 1),
            file(2, "a.ssa", 1),
            file(3, "a.vtt", 1),
            file(4, "a.SUB", 1),
            file(5, "a.idx", 1),
            file(6, "a.mkv", 1 << 40),
            file(7, "a.mkv", (1 << 40) - 1),
        ];
        assert_eq!(policy.suggested(&files), [1, 2, 3, 4, 5, 6]);
        policy.keep_subtitles = false;
        assert_eq!(policy.suggested(&files), [6]);
    }

    #[test]
    fn disabled_is_distinct_from_enabled_without_restrictions() {
        let mut policy = Policy::parse("").unwrap();
        let files = [file(3, "README", 0), file(0, "clip.mp4", 12)];
        assert!(!policy.enabled);
        assert!(policy.suggested(&files).is_empty());
        policy.enabled = true;
        assert_eq!(policy.suggested(&files), [3, 0]);
    }

    #[test]
    fn strict_object_required_even_for_direct_deserialization() {
        for raw in [
            " ",
            "{}",
            "[false,[],[],0,false]",
            r#"{"enabled":false,"includeExtensions":[],"excludeExtensions":[],"minSizeMiB":0,"keepSubtitles":false,"extra":true}"#,
            r#"{"enabled":false,"enabled":true,"includeExtensions":[],"excludeExtensions":[],"minSizeMiB":0,"keepSubtitles":false}"#,
        ] {
            assert!(Policy::parse(raw).is_err(), "{raw}");
            assert!(serde_json::from_str::<Policy>(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn only_missing_version_is_legacy_and_new_writes_are_explicit() {
        let legacy = r#"{"enabled":true,"includeExtensions":["mp4"],"excludeExtensions":[],"minSizeMiB":1,"keepSubtitles":true}"#;
        let policy = Policy::parse(legacy).unwrap();
        let canonical = serde_json::to_string(&policy).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&canonical).unwrap()["formatVersion"],
            1
        );
        assert_eq!(Policy::parse(&canonical).unwrap(), policy);
        for version in [
            "null",
            "0",
            "2",
            "-1",
            "1.0",
            "true",
            r#""1""#,
            r#"1,"formatVersion":1"#,
        ] {
            let invalid = legacy.replacen('{', &format!(r#"{{"formatVersion":{version},"#), 1);
            assert!(Policy::parse(&invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn both_lists_and_size_are_checked_even_when_disabled() {
        let valid = json!({
            "formatVersion": 1,
            "enabled": false,
            "includeExtensions": vec!["0123456789ABCdef"; 64],
            "excludeExtensions": ["7"],
            "minSizeMiB": 1048576,
            "keepSubtitles": false,
        });
        let policy = Policy::parse(&valid.to_string()).unwrap();
        assert_eq!(serde_json::to_value(policy).unwrap(), valid);
        for key in ["includeExtensions", "excludeExtensions"] {
            let mut input = valid.clone();
            for bad in ["", ".mp4", "mp-4", "字幕", "12345678901234567"] {
                input[key] = json!([bad]);
                assert!(serde_json::from_value::<Policy>(input.clone()).is_err());
            }
            input[key] = json!(vec!["mkv"; 65]);
            assert!(serde_json::from_value::<Policy>(input).is_err());
        }
        for bad in [json!(-1), json!(1.5), json!(1048577)] {
            let mut input = valid.clone();
            input["minSizeMiB"] = bad;
            assert!(serde_json::from_value::<Policy>(input).is_err());
        }
    }
}
