//! FluxCloud 主题市场的 wire 契约（`agent.cloudTheme.*`）。
//!
//! 主题由 FluxCloud 集中管控：用户分享的主题先进入待审，管理员批准后才出现在公开列表；
//! 浏览与读取主题原文免登录，分享与「我的分享」需要登录。安装 = 读取原文后走客户端已有的
//! 主题导入路径（`appearance.custom_themes.<id>`），云端不参与本机主题库。

use serde::{Deserialize, Serialize};

/// 云端主题市场中一个已上架主题（取其最新一次通过审核的修订）。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CloudThemeDto {
    /// 云端分配的主题 id（与主题文件 `meta.id` 无关，跨作者唯一）。
    pub id: String,
    pub name: String,
    pub author: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// 当前上架的修订号（每次分享新内容 +1）。
    pub revision: u32,
    /// 主题文件 `meta.version`（作者自填，可缺省）。
    #[serde(default)]
    pub version: Option<String>,
    /// 主题原文的 SHA-256（小写十六进制）。
    pub content_sha256: String,
    /// RFC 3339。
    pub updated_at: String,
}

/// `agent.cloudTheme.list`：已上架主题（最近更新在前）。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CloudThemeListDto {
    pub themes: Vec<CloudThemeDto>,
}

/// `agent.cloudTheme.get` 参数。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CloudThemeGetParams {
    pub theme_id: String,
}

/// `agent.cloudTheme.get`：已上架主题与其主题文件原文（JSON 对象文本）。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CloudThemeContentDto {
    pub theme: CloudThemeDto,
    pub content: String,
}

/// `agent.cloudTheme.share` 参数：GPUI v2 主题文件原文（`format: fluxdown.gpui-theme`，
/// `schemaVersion >= 2`，`meta.id` / `meta.name` 非空），转义后不超过
/// [`crate::MAX_SYNC_VALUE_BYTES`]。同一作者同一 `meta.id` 再次分享 = 该主题的新修订。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CloudThemeShareParams {
    pub content: String,
}

/// 一次分享（修订）的审核状态。
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum CloudThemeReviewStatus {
    Pending,
    Approved,
    Rejected,
}

/// 本人的一次分享（修订）。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CloudThemeSubmissionDto {
    pub theme_id: String,
    pub revision: u32,
    pub name: String,
    pub status: CloudThemeReviewStatus,
    /// 管理员驳回 / 通过时的说明。
    #[serde(default)]
    pub review_note: Option<String>,
    /// 该主题当前是否出现在公开列表（有通过的修订且未被下架）。
    pub listed: bool,
    /// RFC 3339。
    pub created_at: String,
    /// RFC 3339；待审时为空。
    #[serde(default)]
    pub reviewed_at: Option<String>,
}

/// `agent.cloudTheme.mine`：本人的分享（最近在前）；未登录时不发云请求，返回
/// `signedIn:false` 与空列表。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CloudThemeMineDto {
    pub signed_in: bool,
    pub submissions: Vec<CloudThemeSubmissionDto>,
}
