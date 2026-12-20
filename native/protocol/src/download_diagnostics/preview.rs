use super::Finding;

const NETWORK: &[(&str, &str)] = &[
    ("dns", "netDns"),
    ("refused", "netRefused"),
    ("connect-timeout", "netConnectTimeout"),
    ("unreachable", "netUnreachable"),
    ("reset", "netReset"),
    ("tls", "netTls"),
    ("timeout", "netTimeout"),
    ("interrupted", "netInterrupted"),
    ("stalled", "netStalled"),
    ("connect", "netConnect"),
];
const PREVIEW: &[&str] = &[
    "feedMissing",
    "feedInvalid",
    "feedUnsupported",
    "feedLimit",
    "feedUnsafe",
    "feedUnknown",
];

fn failure(code: &'static str, layer: &'static str, value: Option<u64>) -> Finding {
    Finding {
        code: code.into(),
        layer: layer.into(),
        level: "error".into(),
        value,
        action: (layer == "network").then(|| "settings".into()),
    }
}

/// Convert the engine's exact transport tag, never arbitrary error prose.
pub fn network_failure(tag: &str) -> Option<Finding> {
    NETWORK
        .iter()
        .find(|(name, _)| *name == tag)
        .map(|(_, code)| failure(code, "network", None))
}

fn http_keys(status: u16) -> (&'static str, &'static str) {
    match status {
        401 => ("http401", "previewHttp401"),
        403 => ("http403", "previewHttp403"),
        404 => ("http404", "previewHttp404"),
        407 => ("http407", "previewHttp407"),
        429 => ("http429", "previewHttp429"),
        500..=599 => ("httpStatus", "previewHttpServer"),
        _ => ("httpStatus", "previewHttpStatus"),
    }
}

/// Use the actual final response, not a number extracted from server content.
pub fn http_failure(status: u16) -> Finding {
    failure(
        http_keys(status).0,
        if status == 407 { "network" } else { "task" },
        Some(status.into()),
    )
}

/// Closed vocabulary: the returned evidence never includes untrusted text.
pub fn preview_failure(code: &str) -> Finding {
    let known = PREVIEW
        .iter()
        .copied()
        .find(|known| *known == code)
        .unwrap_or("feedUnknown");
    failure(known, "protocol", None)
}

/// Localizable reason and recovery step for a preview, without a task or a probe.
///
/// ```
/// use fluxdown_protocol::download_diagnostics::{http_failure, preview_guidance};
/// assert_eq!(preview_guidance(&http_failure(503)), ("httpStatus", "previewHttpServer"));
/// ```
pub fn preview_guidance(finding: &Finding) -> (&'static str, &'static str) {
    const UNKNOWN: (&str, &str) = ("feedUnknown", "feedUnknown");
    if finding.level != "error"
        || finding.action.as_deref() != (finding.layer == "network").then_some("settings")
    {
        return UNKNOWN;
    }
    match (finding.layer.as_str(), finding.value) {
        ("task" | "network", Some(status @ 400..=599)) => {
            let keys = http_keys(status as u16);
            if finding.code == keys.0 && (finding.layer == "network") == (status == 407) {
                return keys;
            }
        }
        ("network", None) => {
            if let Some((_, code)) = NETWORK.iter().find(|(_, code)| finding.code == *code) {
                return (code, "previewNetwork");
            }
        }
        ("protocol", None) => {
            if let Some(code) = PREVIEW.iter().find(|code| finding.code == **code) {
                return (code, code);
            }
        }
        _ => {}
    }
    UNKNOWN
}

#[cfg(test)]
mod tests {
    use super::{http_failure, network_failure, preview_failure, preview_guidance};

    #[test]
    fn preview_guidance_rejects_inconsistent_or_untrusted_evidence() {
        for status in [401, 403, 404, 407, 429, 503] {
            let mut fact = http_failure(status);
            assert_eq!(preview_guidance(&fact).0, fact.code);
            fact.action = Some("retryTask".into());
            assert_eq!(preview_guidance(&fact).0, "feedUnknown");
        }
        for tag in ["dns", "tls", "timeout"] {
            let fact = network_failure(tag).unwrap();
            assert_eq!(preview_guidance(&fact).1, "previewNetwork");
        }
        assert!(network_failure("dns] [net:tls").is_none());
        assert_eq!(preview_failure("https://host/?secret").code, "feedUnknown");
        let mut fact = http_failure(403);
        fact.value = Some(404);
        assert_eq!(preview_guidance(&fact).0, "feedUnknown");
    }
}
