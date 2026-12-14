//! FluxCloud 传输与状态机边界。

mod api;
mod auth;
mod avatar;
mod client;
mod models;

pub use api::{CloudApi, NotifyReportResponse, NotifyReportResult};
pub(crate) use api::{PrivateCatalogBody, encode as encode_path_segment};
pub use auth::CloudAuthService;
pub(crate) use avatar::{
    AvatarError, decode_param as decode_avatar_param, normalize as normalize_avatar,
    resolve_value as resolve_avatar_value,
};
pub use client::{CloudClient, CloudError};
pub(crate) use client::{CloudRequestFailure, CloudSocket, OFFLINE_TASKS_PATH, RequestEpoch};
