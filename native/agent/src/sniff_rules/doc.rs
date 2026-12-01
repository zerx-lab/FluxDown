//! 规则文档解析：FluxCloud 经 HTTPS 下发的就是载荷 JSON 本身，不带签名；
//! 这里只做体积上限与结构校验，防回滚（sequence 不得倒退）由 [`super`] 负责。

use serde_json::Value;

const MAX_PACK_BYTES: usize = 400 * 1024;
const MAX_REVOCATION_BYTES: usize = 64 * 1024;
const MAX_RULES: usize = 2000;
const MAX_REVOCATION_ENTRIES: usize = 5000;

#[derive(Debug, thiserror::Error)]
pub enum SniffRuleError {
    #[error("document too large")]
    TooLarge,
    #[error("invalid payload: {0}")]
    Payload(String),
    #[error("Rollback: have sequence {have}, got {got}")]
    Rollback { have: u64, got: u64 },
    #[error("io error: {0}")]
    Io(String),
    #[error("http error: {0}")]
    Http(String),
}

/// 文档种类，决定体积上限与载荷结构。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DocKind {
    Official,
    Community,
    Revocations,
}

impl DocKind {
    pub(crate) const ALL: [Self; 3] = [Self::Official, Self::Community, Self::Revocations];

    pub(crate) const fn index(self) -> usize {
        match self {
            Self::Official => 0,
            Self::Community => 1,
            Self::Revocations => 2,
        }
    }

    pub(crate) const fn file_name(self) -> &'static str {
        match self {
            Self::Official => "official.json",
            Self::Community => "community.json",
            Self::Revocations => "revocations.json",
        }
    }

    /// 文档字节数上限（下载与读缓存都按它截断）。
    pub(crate) const fn max_bytes(self) -> usize {
        match self {
            Self::Official | Self::Community => MAX_PACK_BYTES,
            Self::Revocations => MAX_REVOCATION_BYTES,
        }
    }
}

/// 通过结构校验的规则文档。
pub(crate) struct Doc {
    pub(crate) sequence: u64,
    pub(crate) payload: Value,
}

/// 解析并校验一份规则文档；`bytes` 就是载荷 JSON。
pub(crate) fn parse_doc(bytes: &[u8], kind: DocKind) -> Result<Doc, SniffRuleError> {
    if bytes.len() > kind.max_bytes() {
        return Err(SniffRuleError::TooLarge);
    }
    let payload: Value = serde_json::from_slice(bytes)
        .map_err(|error| SniffRuleError::Payload(error.to_string()))?;
    let sequence = validate_payload(&payload, kind)?;
    Ok(Doc { sequence, payload })
}

fn validate_payload(payload: &Value, kind: DocKind) -> Result<u64, SniffRuleError> {
    let invalid = |message: &str| SniffRuleError::Payload(message.to_owned());
    let sequence = payload
        .get("sequence")
        .and_then(Value::as_u64)
        .ok_or_else(|| invalid("sequence must be u64"))?;
    match kind {
        DocKind::Official | DocKind::Community => {
            if payload.get("format").and_then(Value::as_str) != Some("fluxdown-sniff-pack") {
                return Err(invalid("format must be fluxdown-sniff-pack"));
            }
            let expected = if kind == DocKind::Official {
                "official"
            } else {
                "community"
            };
            if payload.get("packId").and_then(Value::as_str) != Some(expected) {
                return Err(invalid("packId does not match document kind"));
            }
            if payload.get("engine").and_then(Value::as_u64).is_none() {
                return Err(invalid("engine must be u64"));
            }
            let rules = payload
                .get("rules")
                .and_then(Value::as_array)
                .ok_or_else(|| invalid("rules must be an array"))?;
            if rules.len() > MAX_RULES {
                return Err(invalid("too many rules"));
            }
        }
        DocKind::Revocations => {
            if payload.get("format").and_then(Value::as_str) != Some("fluxdown-sniff-revocations") {
                return Err(invalid("format must be fluxdown-sniff-revocations"));
            }
            let entries = payload
                .get("entries")
                .and_then(Value::as_array)
                .ok_or_else(|| invalid("entries must be an array"))?;
            if entries.len() > MAX_REVOCATION_ENTRIES {
                return Err(invalid("too many entries"));
            }
        }
    }
    Ok(sequence)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn pack(pack_id: &str, sequence: u64) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "format": "fluxdown-sniff-pack", "packId": pack_id, "sequence": sequence,
            "engine": 1, "issuedAt": "2026-10-01T00:00:00Z", "rules": [],
        }))
        .expect("pack json")
    }

    fn revocations(sequence: u64) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "format": "fluxdown-sniff-revocations", "sequence": sequence,
            "issuedAt": "2026-10-01T00:00:00Z", "expiresAt": "2027-10-01T00:00:00Z",
            "entries": [],
        }))
        .expect("revocation json")
    }

    #[test]
    fn valid_documents_pass() {
        let doc = parse_doc(&pack("official", 3), DocKind::Official).expect("official");
        assert_eq!(doc.sequence, 3);
        assert_eq!(doc.payload["packId"], "official");
        parse_doc(&pack("community", 4), DocKind::Community).expect("community");
        parse_doc(&revocations(1), DocKind::Revocations).expect("revocations");
    }

    #[test]
    fn oversized_document_fails_per_kind() {
        let mut big = pack("official", 1);
        big.extend(std::iter::repeat_n(b' ', MAX_PACK_BYTES));
        assert!(matches!(
            parse_doc(&big, DocKind::Official),
            Err(SniffRuleError::TooLarge)
        ));
        // 吊销列表上限更小：同一份大小对规则包合法、对吊销列表过大。
        let mut medium = revocations(1);
        medium.extend(std::iter::repeat_n(b' ', MAX_REVOCATION_BYTES));
        assert!(matches!(
            parse_doc(&medium, DocKind::Revocations),
            Err(SniffRuleError::TooLarge)
        ));
        assert!(
            parse_doc(&medium, DocKind::Official)
                .is_err_and(|e| !matches!(e, SniffRuleError::TooLarge))
        );
    }

    #[test]
    fn wrong_format_or_pack_id_fails() {
        let wrong_format = serde_json::to_vec(&json!({
            "format": "other", "packId": "official", "sequence": 1, "engine": 1, "rules": [],
        }))
        .expect("json");
        assert!(matches!(
            parse_doc(&wrong_format, DocKind::Official),
            Err(SniffRuleError::Payload(_))
        ));
        assert!(matches!(
            parse_doc(&pack("community", 1), DocKind::Official),
            Err(SniffRuleError::Payload(_))
        ));
        assert!(matches!(
            parse_doc(&pack("official", 1), DocKind::Revocations),
            Err(SniffRuleError::Payload(_))
        ));
    }

    #[test]
    fn non_json_or_missing_sequence_fails() {
        assert!(matches!(
            parse_doc(b"not json", DocKind::Official),
            Err(SniffRuleError::Payload(_))
        ));
        let no_sequence = serde_json::to_vec(&json!({
            "format": "fluxdown-sniff-pack", "packId": "official", "engine": 1, "rules": [],
        }))
        .expect("json");
        assert!(matches!(
            parse_doc(&no_sequence, DocKind::Official),
            Err(SniffRuleError::Payload(_))
        ));
    }

    #[test]
    fn too_many_rules_or_entries_fail() {
        let rules: Vec<Value> = (0..=MAX_RULES).map(|_| json!({})).collect();
        let bytes = serde_json::to_vec(&json!({
            "format": "fluxdown-sniff-pack", "packId": "official", "sequence": 1,
            "engine": 1, "rules": rules,
        }))
        .expect("json");
        assert!(matches!(
            parse_doc(&bytes, DocKind::Official),
            Err(SniffRuleError::Payload(message)) if message == "too many rules"
        ));
        let entries: Vec<Value> = (0..=MAX_REVOCATION_ENTRIES).map(|_| json!(0)).collect();
        let bytes = serde_json::to_vec(&json!({
            "format": "fluxdown-sniff-revocations", "sequence": 1, "entries": entries,
        }))
        .expect("json");
        assert!(matches!(
            parse_doc(&bytes, DocKind::Revocations),
            Err(SniffRuleError::Payload(message)) if message == "too many entries"
        ));
    }
}
