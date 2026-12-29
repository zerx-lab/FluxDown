//! 社区加速（FluxLink）的 wire 契约。
//!
//! 只有请求与应答，没有快照字段和事件：账户页打开、手动刷新时读取。能否加速由 FluxCloud 按账号权益决定，
//! 客户端没有开关；用户只控制「帮助其他用户」。宿主没有数据面时不宣告
//! [`CAPABILITY_AGENT_COMMUNITY`](crate::method::CAPABILITY_AGENT_COMMUNITY)，客户端据此隐藏整张卡片。

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 默认的上传总速度上限（字节/秒），高于服务端「算作正在共享」的 500 KB/s 门槛。
pub const COMMUNITY_DEFAULT_UPLOAD_LIMIT: u64 = 2 << 20;
/// 默认的每日上传上限（字节），按本地自然日计。
pub const COMMUNITY_DEFAULT_DAILY_UPLOAD: u64 = 10 << 30;
/// 上传总速度上限的可设范围（字节/秒）；`0` 另表示不限。再低时一个请求可能超过对端等待的时限。
pub const COMMUNITY_UPLOAD_LIMIT_RANGE: std::ops::RangeInclusive<u64> = 100_000..=1_000_000_000;
/// 每日上传上限的可设范围（字节）；`0` 另表示不限。
pub const COMMUNITY_DAILY_UPLOAD_RANGE: std::ops::RangeInclusive<u64> =
    100_000_000..=100_000_000_000_000;

/// `agent.community.*` 的应答。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CommunityStateDto {
    pub signed_in: bool,
    /// 当前账号在本机开启了「帮助其他用户」。按账号保存，换账号后默认关闭。
    #[serde(default)]
    pub sharing: bool,
    /// 上传总速度上限（字节/秒），`0` = 不限；设备本地，只由用户决定。
    #[serde(default)]
    pub upload_limit_bytes: u64,
    /// 每日上传上限（字节），`0` = 不限；设备本地，只由用户决定。
    #[serde(default)]
    pub daily_upload_bytes: u64,
    /// 未登录时为空。
    #[serde(default)]
    pub account: Option<CommunityAccountDto>,
    /// 这次没有读到云端，`account` 是 `updatedAtUnixMs` 时的数值。
    #[serde(default)]
    pub stale: bool,
}

/// 账号在 FluxCloud 的状态。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CommunityAccountDto {
    pub updated_at_unix_ms: i64,
    /// 账号现在不能使用社区的原因。
    #[serde(default)]
    pub blocked: Option<CommunityBlockDto>,
    /// 云端暂时读不到资格时为空，此时不加速。
    #[serde(default)]
    pub acceleration: Option<CommunityAccelerationDto>,
    pub month: CommunityMonthDto,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CommunityBlockDto {
    /// `disabled`（没有开放）/ `banned`（账号被封禁）/ `rollout`（还没有轮到本账号）/ `upgrade`（须更新本软件）；其他值按不可用显示。
    pub reason: String,
    /// 运营者写给用户的封禁说明。
    #[serde(default)]
    pub message: Option<String>,
    /// 封禁到期时刻（RFC 3339）；空 = 没有期限。
    #[serde(default)]
    pub expires_at: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CommunityAccelerationDto {
    /// 现在能否使用别人的设备加速。
    pub available: bool,
    /// `member`（会员）/ `sharing`（正在共享）/ `shared`（用共享换来的时长）；空 = 没有依据，
    /// 规则尚未生效时 `available` 仍可能为 `true`。
    #[serde(default)]
    pub basis: Option<String>,
    /// 近 7 天共享的分钟数。
    #[serde(default)]
    pub shared_minutes: u32,
    /// 不共享时还能使用的分钟数。
    #[serde(default)]
    pub remaining_minutes: u32,
    /// 共享换加速的倍率（百分比）；`0` = 只有正在共享时才能使用，空 = 没有读到。
    #[serde(default)]
    pub exchange_percent: Option<u32>,
    /// 账号的其他设备已占满同时加速的名额时，给出这个上限：有空位之前本机用不上。
    #[serde(default)]
    pub device_limit: Option<u32>,
    /// 资格规则的生效日期（Unix 秒），还没有到时才给出。
    #[serde(default)]
    pub enforce_at: Option<i64>,
    /// 云端把本机算作正在共享。
    #[serde(default)]
    pub counted_as_sharing: bool,
    /// 没有算作正在共享的原因：`paused` / `offline` / `low_upload` / `suspended` / `no_content` /
    /// `unproven`；其他值按「准备中」显示。
    #[serde(default)]
    pub not_counted_reason: Option<String>,
}

/// 本自然月（UTC+08:00）与其他账号互相帮忙的合计。来自双方的回执，一次传输结束后才增加。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CommunityMonthDto {
    /// 重新统计的时刻（RFC 3339）。
    pub resets_at: String,
    pub uploaded_bytes: u64,
    pub downloaded_bytes: u64,
    pub times_helped: u64,
    pub previous_uploaded_bytes: u64,
}

/// `agent.community.setSharing`。开启前客户端须向用户说明会公开哪些信息、占用什么。
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CommunitySharingParams {
    pub enabled: bool,
}

/// `agent.community.setLimits`。没有写的项保持不变，两个客户端各改一项时互不覆盖。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CommunityLimitsParams {
    /// 见 [`COMMUNITY_UPLOAD_LIMIT_RANGE`]，或 `0`（不限）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_limit_bytes: Option<u64>,
    /// 见 [`COMMUNITY_DAILY_UPLOAD_RANGE`]，或 `0`（不限）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_upload_bytes: Option<u64>,
}

/// `daemon.community.configure`。为空表示没有登录：daemon 撤回公告、送出回执，再应答。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommunityConfigureParams {
    #[serde(default)]
    pub session: Option<CommunitySessionDto>,
    /// 已经注销的账号：删除它们在本机的私钥、票据与共享记录。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forget: Vec<String>,
}

/// 数据面此刻服务的账号与设置。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommunitySessionDto {
    pub user_id: String,
    pub device_id: String,
    /// FluxCloud 判定账号此刻可以加速。
    pub accelerated: bool,
    /// 用户在本机同意了「帮助其他用户」。
    pub sharing: bool,
    pub upload_limit_bytes: u64,
    /// `0` = 不限。
    pub daily_upload_bytes: u64,
    /// 为空 = 判断不了，下同。
    #[serde(default)]
    pub metered: Option<bool>,
    #[serde(default)]
    pub on_battery: Option<bool>,
}

/// `daemon.community.calls` 的应答：等候 agent 代发的控制面请求。没有时最多等
/// [`COMMUNITY_CALLS_WAIT_SECS`] 秒，再以空列表应答。
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommunityCallsDto {
    pub calls: Vec<CommunityCallDto>,
}

pub const COMMUNITY_CALLS_WAIT_SECS: u64 = 25;

/// 一个发往 `/api/v1/fluxlink/<path>` 的请求。
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommunityCallDto {
    pub id: u64,
    /// 发出它的账号。与当前登录的不是同一个时，agent 不发送。
    pub user_id: String,
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub query: Vec<(String, String)>,
    #[serde(default)]
    pub body: Option<Value>,
    /// 为 `false` 时不得附带令牌与设备信息，以免把匿名请求与账号联系起来。
    pub signed_in: bool,
    /// 控制面在应答前可能等待的时间。
    #[serde(default)]
    pub wait_secs: u64,
}

/// `daemon.community.answer`。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommunityAnswerParams {
    pub id: u64,
    /// 为空 = 没有得到应答。
    #[serde(default)]
    pub answer: Option<CommunityAnswerDto>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommunityAnswerDto {
    pub status: u16,
    /// 正文的标准 base64：签名策略是二进制。
    pub body_b64: String,
}

/// 一个含有社区数据的下载，供用户举报。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CommunityFileDto {
    pub mapping_id: String,
    /// 源站给出的文件名，不是本机改过的名字。
    pub file_name: String,
    pub received_at_unix_ms: i64,
}

/// `agent.community.files` 与 `daemon.community.files`：最近 30 天，新的在前。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CommunityFilesDto {
    pub files: Vec<CommunityFileDto>,
}

/// `daemon.community.files`。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommunityFilesParams {
    pub user_id: String,
}

/// `agent.community.report`。已有未办结的举报、或刚被驳回时答 `conflict`。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CommunityReportParams {
    pub mapping_id: String,
    /// `copyright` / `malware` / `illegal` / `mismatch` / `other`。
    pub category: String,
    /// 1-2000 字。
    pub detail: String,
}
