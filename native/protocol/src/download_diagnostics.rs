//! Download diagnostics are session-scoped. Reports contain no request headers or raw errors.

use serde::{Deserialize, Serialize};

/// One observation; unknown codes must not be interpreted as a successful check.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Finding {
    pub code: String,
    pub layer: String,
    pub level: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
}

/// Only the generated summary is intended for sharing outside the current host session.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub report_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub findings: Vec<Finding>,
    pub checks: Vec<String>,
    pub summary: String,
}

/// Single-use confirmation for the named checks on a host-resolved target.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub ticket: String,
    pub target: String,
    pub checks: Vec<String>,
}

mod preview;
pub use preview::{http_failure, network_failure, preview_failure, preview_guidance};
