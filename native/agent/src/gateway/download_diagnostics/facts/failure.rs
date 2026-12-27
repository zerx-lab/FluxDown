use super::{Finding, fact};

/// The daemon stores the engine's transport tag as a suffix. Never search
/// arbitrary URLs, filenames or localized error prose for status-like numbers.
pub(super) fn classify(message: &str) -> Finding {
    let tag = message
        .rsplit_once(" [net:")
        .map(|(_, tail)| tail)
        .or_else(|| message.strip_prefix("[net:"));
    let network = match tag {
        Some("dns]") => Some("netDns"),
        Some("refused]") => Some("netRefused"),
        Some("connect-timeout]") => Some("netConnectTimeout"),
        Some("unreachable]") => Some("netUnreachable"),
        Some("reset]") => Some("netReset"),
        Some("tls]") => Some("netTls"),
        Some("timeout]") => Some("netTimeout"),
        Some("interrupted]") => Some("netInterrupted"),
        Some("stalled]") => Some("netStalled"),
        Some("connect]") => Some("netConnect"),
        _ => None,
    };
    if let Some(code) = network {
        return fact(code, "network", "error", Some("settings"));
    }
    if let Some(status) = http_status(message) {
        let code = match status {
            401 => "http401",
            403 => "http403",
            404 => "http404",
            407 => "http407",
            429 => "http429",
            _ => "httpStatus",
        };
        let mut finding = if status == 407 {
            fact(code, "network", "error", Some("settings"))
        } else {
            fact(code, "task", "error", None)
        };
        finding.value = Some(status.into());
        return finding;
    }
    if message.starts_with("checksum mismatch: ") {
        fact("checksumMismatch", "task", "error", None)
    } else if message.starts_with("io error: ") {
        fact("ioFailure", "device", "error", Some("environment"))
    } else if message.starts_with("server does not support Range requests (returned ")
        || message.starts_with("server ignored the remaining Range requests; ")
        || message.starts_with("server returned a misaligned Range response (")
    {
        fact("rangeFailure", "protocol", "error", None)
    } else if message.starts_with("file changed on server during download (validator mismatch,") {
        fact("versionChanged", "task", "error", None)
    } else {
        // Includes post-processing failures: retrying the download may be unsafe.
        fact("failed", "task", "error", None)
    }
}

fn http_status(message: &str) -> Option<u16> {
    if let Some(probes) = message.strip_prefix("probes failed: ") {
        return final_probe_status(probes).filter(|n| (400..600).contains(n));
    }
    let error = message.strip_prefix("request failed: ").unwrap_or(message);
    let status = error.strip_prefix("HTTP status ")?;
    let digits = status
        .strip_prefix("client error (")
        .or_else(|| status.strip_prefix("server error ("))
        .unwrap_or(status);
    let (code, rest) = digits.split_at_checked(3)?;
    if !rest.is_empty() && !rest.starts_with([' ', ':', ')']) {
        return None;
    }
    code.parse().ok().filter(|n| (400..600).contains(n))
}

// The engine reports either one held request or HEAD → ranged GET → plain GET.
// Only the last response describes the actual download. Reject free-form fields:
// a transport error can itself contain a URL, a port, or a fake probe suffix.
fn final_probe_status(probes: &str) -> Option<u16> {
    fn response(desc: &str) -> Option<u16> {
        if desc == "405 post-only" {
            return Some(405);
        }
        // A challenge can mask the resource's real status (including a synthetic
        // 404). Keep the generic failure rather than advising a link replacement.
        if desc.len() != 3 || !desc.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        desc.parse().ok().filter(|n| (100..600).contains(n))
    }

    let (method, desc) = probes.split_once('=')?;
    match method {
        "plain GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS" => response(desc),
        "HEAD" => {
            let (head, rest) = desc.split_once(", ranged GET=")?;
            let (ranged, plain) = rest.split_once(", plain GET=")?;
            response(head)?;
            response(ranged)?;
            response(plain)
        }
        _ => None,
    }
}
