//! FluxCloud `/api/v1` 资源调用面。

use reqwest::Method;
use serde::Serialize;
use serde_json::Value;

use super::client::CloudRequestFailure;
use super::{CloudClient, CloudError};

/// 分享嗅探规则的请求总超时：略小于扩展侧等待的 60 s。
const SNIFF_SHARE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(55);

#[derive(Clone)]
pub struct CloudApi {
    client: CloudClient,
    epoch: Option<super::client::RequestEpoch>,
}

impl CloudApi {
    pub(crate) fn at_epoch(&self, epoch: super::client::RequestEpoch) -> Self {
        Self {
            client: self.client.clone(),
            epoch: Some(epoch),
        }
    }

    pub(crate) fn request_epoch(&self) -> super::client::RequestEpoch {
        self.epoch.unwrap_or_else(|| self.client.request_epoch())
    }

    pub(crate) async fn lock_epoch(
        &self,
        epoch: super::client::RequestEpoch,
    ) -> Result<tokio::sync::MutexGuard<'_, crate::state::AgentState>, CloudError> {
        self.client.lock_epoch(epoch).await
    }

    #[must_use]
    pub fn new(client: CloudClient) -> Self {
        Self {
            client,
            epoch: None,
        }
    }

    /// 更新包下载附带的会员访问令牌（见 [`super::CloudClient::member_download_token`]）。
    pub(crate) async fn member_download_token(&self) -> Option<String> {
        self.client.member_download_token().await
    }

    pub async fn profile(&self) -> Result<Value, CloudError> {
        self.authed(Method::GET, "/api/v1/me", None::<&Value>).await
    }

    pub async fn devices(&self, device_id: &str) -> Result<Value, CloudError> {
        self.authed(
            Method::GET,
            &format!("/api/v1/devices?deviceId={}", encode(device_id)),
            None::<&Value>,
        )
        .await
    }

    /// `PATCH /devices/current`：按令牌里的设备定位本机，上报默认目录 / 路径风格 / 版本。
    /// 旧版云端没有该端点（404）——调用方应忽略。
    pub async fn patch_current_device<P: Serialize>(&self, body: &P) -> Result<Value, CloudError> {
        self.authed(Method::PATCH, "/api/v1/devices/current", Some(body))
            .await
    }

    pub async fn rename_device(&self, id: &str, name: &str) -> Result<Value, CloudError> {
        self.authed(
            Method::PATCH,
            &format!("/api/v1/devices/{}", encode(id)),
            Some(&serde_json::json!({"name": name})),
        )
        .await
    }

    pub async fn delete_device(&self, id: &str) -> Result<Value, CloudError> {
        self.authed(
            Method::DELETE,
            &format!("/api/v1/devices/{}", encode(id)),
            None::<&Value>,
        )
        .await
    }

    /// `POST /devices/{id}/disconnect`：让同账号的另一台在线设备下线、释放在线名额（不删除设备）。
    pub async fn disconnect_device(&self, id: &str) -> Result<Value, CloudError> {
        self.authed(
            Method::POST,
            &format!("/api/v1/devices/{}/disconnect", encode(id)),
            None::<&Value>,
        )
        .await
    }

    /// 按 FluxCloud 时钟估计的当前 unix 毫秒；供配置同步的编辑时间戳使用。
    #[must_use]
    pub fn server_now_ms(&self) -> i64 {
        self.client.server_now_ms()
    }

    pub async fn remote_tasks(&self) -> Result<Value, CloudError> {
        self.authed(Method::GET, "/api/v1/tasks/remote", None::<&Value>)
            .await
    }

    pub(crate) async fn dispatch_remote(
        &self,
        body: Value,
        may_have_sent: Option<&mut bool>,
    ) -> Result<Value, CloudRequestFailure> {
        self.client
            .authenticated_with_delivery(
                Method::POST,
                super::client::DISPATCH_PATH,
                Some(super::client::RequestBody::Json(body)),
                self.request_epoch(),
                None,
                may_have_sent,
            )
            .await
    }

    /// 失败时区分请求没有送出与送出后没有收到答复：后者云端可能已经执行。
    pub(crate) async fn command_remote<P: Serialize>(
        &self,
        id: &str,
        body: &P,
    ) -> Result<Value, CloudRequestFailure> {
        self.client
            .authenticated_json_with_delivery(
                Method::POST,
                &format!("/api/v1/tasks/{}/command", encode(id)),
                Some(body),
                self.request_epoch(),
                None,
                None,
            )
            .await
    }

    /// `POST /tasks/commands`：同一动作批量作用于至多 200 条记录（旧版云端 404 / 405）。
    /// 失败的区分同 [`Self::command_remote`]。
    pub(crate) async fn command_remote_many<P: Serialize>(
        &self,
        body: &P,
    ) -> Result<Value, CloudRequestFailure> {
        self.client
            .authenticated_json_with_delivery(
                Method::POST,
                "/api/v1/tasks/commands",
                Some(body),
                self.request_epoch(),
                None,
                None,
            )
            .await
    }

    pub async fn report_remote_status<P: Serialize>(
        &self,
        id: &str,
        body: &P,
    ) -> Result<Value, CloudError> {
        self.authed(
            Method::POST,
            &format!("/api/v1/tasks/{}/status", encode(id)),
            Some(body),
        )
        .await
    }

    pub async fn report_remote_progress<P: Serialize>(
        &self,
        body: &P,
    ) -> Result<Value, CloudError> {
        self.authed(Method::POST, "/api/v1/tasks/progress", Some(body))
            .await
    }

    pub async fn ping_presence(&self) -> Result<Value, CloudError> {
        self.authed(Method::POST, "/api/v1/tasks/presence", None::<&Value>)
            .await
    }

    pub async fn remote_events(&self, device_id: &str) -> Result<reqwest::Response, CloudError> {
        self.client
            .authenticated_stream_epoch(
                &format!("/api/v1/tasks/events?deviceId={}", encode(device_id)),
                self.request_epoch(),
            )
            .await
    }

    /// 任务实时通道（WebSocket）：心跳在连接内收发，取代 `remote_events` + `ping_presence`。
    pub(crate) async fn remote_socket(
        &self,
        device_id: &str,
    ) -> Result<super::CloudSocket, CloudError> {
        self.client
            .authenticated_socket_epoch(
                &format!("/api/v1/tasks/ws?deviceId={}", encode(device_id)),
                self.request_epoch(),
            )
            .await
    }

    pub async fn plans(&self) -> Result<Value, CloudError> {
        self.client
            .public::<Value, Value>(Method::GET, "/api/v1/plans/catalog", None)
            .await
    }

    /// 插件市场收藏概览：公开计数始终拉取；已登录时再拉本人收藏。
    /// 已登录判定读本机凭据；本人收藏请求失败（含 401）按错误返回，不静默降级。
    pub async fn plugin_favorites(
        &self,
    ) -> Result<fluxdown_protocol::PluginFavoritesDto, CloudError> {
        let counts: FavoriteCountsBody = self
            .client
            .public::<Value, _>(Method::GET, "/api/v1/plugins/favorites/counts", None)
            .await?;
        let signed_in = self.client.current_user_id().await.is_some();
        let mine = if signed_in {
            let body: FavoriteMineBody = self
                .client
                .authenticated_epoch::<Value, _>(
                    Method::GET,
                    "/api/v1/plugins/favorites",
                    None,
                    self.request_epoch(),
                )
                .await?;
            body.plugin_ids
        } else {
            Vec::new()
        };
        Ok(fluxdown_protocol::PluginFavoritesDto {
            counts: counts.counts,
            mine,
            signed_in,
        })
    }

    /// 收藏 / 取消收藏单个插件（需登录）。
    pub async fn set_plugin_favorite(
        &self,
        request: fluxdown_protocol::PluginFavoriteSetRequest,
    ) -> Result<fluxdown_protocol::PluginFavoriteResultDto, CloudError> {
        let method = if request.favorited {
            Method::PUT
        } else {
            Method::DELETE
        };
        self.client
            .authenticated_epoch::<Value, _>(
                method,
                &format!("/api/v1/plugins/favorites/{}", encode(&request.plugin_id)),
                None,
                self.request_epoch(),
            )
            .await
    }

    /// `GET /private-plugins`（账号鉴权）：当前账号被授权的私有插件目录与撤回清单。
    pub(crate) async fn private_plugins(&self) -> Result<PrivateCatalogBody, CloudError> {
        self.client
            .authenticated_epoch::<Value, _>(
                Method::GET,
                "/api/v1/private-plugins",
                None,
                self.request_epoch(),
            )
            .await
    }

    /// `POST /private-plugins/{pluginId}/download`（账号鉴权）：为某个授权版本换一张单次下载票据。
    /// 无授权 / 版本不存在统一 404。
    pub(crate) async fn private_plugin_ticket(
        &self,
        plugin_id: &str,
        version: &str,
    ) -> Result<PrivateDownloadTicket, CloudError> {
        self.client
            .authenticated_epoch(
                Method::POST,
                &format!("/api/v1/private-plugins/{}/download", encode(plugin_id)),
                Some(&serde_json::json!({ "version": version })),
                self.request_epoch(),
            )
            .await
    }

    /// `GET /themes`（公开）：主题市场已上架主题。
    pub async fn cloud_themes(&self) -> Result<fluxdown_protocol::CloudThemeListDto, CloudError> {
        self.client
            .public::<Value, _>(Method::GET, "/api/v1/themes", None)
            .await
    }

    /// `GET /themes/{id}`（公开）：已上架主题与其原文；未上架统一 404。
    pub async fn cloud_theme(
        &self,
        theme_id: &str,
    ) -> Result<fluxdown_protocol::CloudThemeContentDto, CloudError> {
        self.client
            .public::<Value, _>(
                Method::GET,
                &format!("/api/v1/themes/{}", encode(theme_id)),
                None,
            )
            .await
    }

    /// `POST /themes`（账号鉴权）：分享主题文件，进入待审。
    pub async fn share_cloud_theme(
        &self,
        request: &fluxdown_protocol::CloudThemeShareParams,
    ) -> Result<fluxdown_protocol::CloudThemeSubmissionDto, CloudError> {
        let body: ThemeSubmissionBody = self
            .client
            .authenticated_epoch(
                Method::POST,
                "/api/v1/themes",
                Some(request),
                self.request_epoch(),
            )
            .await?;
        Ok(body.submission)
    }

    /// `GET /themes/mine`（账号鉴权）：本人的分享。未登录不发请求；已登录时请求失败（含 401）
    /// 按错误返回，不静默降级。
    pub async fn cloud_theme_mine(
        &self,
    ) -> Result<fluxdown_protocol::CloudThemeMineDto, CloudError> {
        if self.client.current_user_id().await.is_none() {
            return Ok(fluxdown_protocol::CloudThemeMineDto::default());
        }
        let body: ThemeMineBody = self
            .client
            .authenticated_epoch::<Value, _>(
                Method::GET,
                "/api/v1/themes/mine",
                None,
                self.request_epoch(),
            )
            .await?;
        Ok(fluxdown_protocol::CloudThemeMineDto {
            signed_in: true,
            submissions: body.submissions,
        })
    }

    /// `POST /sniff-rules/shares`（账号鉴权）：分享一个本地嗅探规则集；规则内容原样转发，
    /// 由云端检查。检查不过时错误携带 `issues`（见 [`CloudError::issues`]）。
    /// 云端检查器排队时一次分享可能超过共享客户端的 15 s 总超时，所以本请求单独给
    /// [`SNIFF_SHARE_TIMEOUT`]（含 401 刷新后的重放），避免服务端已建修订而这里报「不可达」。
    pub async fn share_sniff_rule(&self, request: &Value) -> Result<Value, CloudError> {
        self.client
            .authenticated_timeout_epoch(
                Method::POST,
                "/api/v1/sniff-rules/shares",
                Some(request),
                self.request_epoch(),
                SNIFF_SHARE_TIMEOUT,
            )
            .await
    }

    /// `GET /sniff-rules/shares/mine`（账号鉴权）：本人的嗅探规则分享。`None` = 未登录，不发请求；
    /// 已登录时请求失败（含 401）按错误返回，不静默降级。
    pub async fn sniff_rule_shares(&self) -> Result<Option<Value>, CloudError> {
        if self.client.current_user_id().await.is_none() {
            return Ok(None);
        }
        self.authed(
            Method::GET,
            "/api/v1/sniff-rules/shares/mine",
            None::<&Value>,
        )
        .await
        .map(Some)
    }

    /// `POST /sniff-rules/shares/{id}/withdraw`（账号鉴权）：撤回自己的分享。
    pub async fn withdraw_sniff_rule(&self, id: &str) -> Result<Value, CloudError> {
        if !is_sniff_share_id(id) {
            return Err(CloudError {
                status: None,
                code: Some("invalidArgument".to_owned()),
                message: "invalid sniff rule share id".to_owned(),
                retryable: false,
                unreachable: false,
                issues: None,
            });
        }
        self.authed(
            Method::POST,
            &format!("/api/v1/sniff-rules/shares/{id}/withdraw"),
            None::<&Value>,
        )
        .await
    }

    pub async fn create_order<P: Serialize>(&self, body: &P) -> Result<Value, CloudError> {
        self.authed(Method::POST, "/api/v1/orders", Some(body))
            .await
    }

    pub async fn order(&self, order_no: &str) -> Result<Value, CloudError> {
        self.authed(
            Method::GET,
            &format!("/api/v1/orders/{}", encode(order_no)),
            None::<&Value>,
        )
        .await
    }

    pub async fn orders(&self) -> Result<Value, CloudError> {
        self.authed(Method::GET, "/api/v1/orders", None::<&Value>)
            .await
    }

    pub async fn referral(
        &self,
        suffix: &str,
        method: Method,
        body: Option<&Value>,
    ) -> Result<Value, CloudError> {
        self.authed(method, &format!("/api/v1/referral{suffix}"), body)
            .await
    }

    pub async fn referral_codes(&self, page: u32, page_size: u32) -> Result<Value, CloudError> {
        self.referral(
            &format!("/codes?page={page}&pageSize={page_size}"),
            Method::GET,
            None,
        )
        .await
    }

    pub async fn delete_referral_code(&self, id: &str) -> Result<Value, CloudError> {
        self.referral(&format!("/codes/{}", encode(id)), Method::DELETE, None)
            .await
    }

    pub async fn referral_records(
        &self,
        page: u32,
        page_size: u32,
        search: Option<&str>,
    ) -> Result<Value, CloudError> {
        let mut suffix = format!("/records?page={page}&pageSize={page_size}");
        if let Some(search) = search.filter(|value| !value.trim().is_empty()) {
            suffix.push_str("&search=");
            suffix.push_str(&encode(search.trim()));
        }
        self.referral(&suffix, Method::GET, None).await
    }

    pub async fn validate_referral(
        &self,
        code: &str,
        plan_code: &str,
    ) -> Result<Value, CloudError> {
        self.referral(
            &format!(
                "/validate?code={}&planCode={}",
                encode(code),
                encode(plan_code)
            ),
            Method::GET,
            None,
        )
        .await
    }

    /// AI 助手端点（`/api/v1/ai{suffix}`，账号鉴权）的 JSON 调用；204 / 空正文解码为 JSON null。
    pub(crate) async fn ai_call<P: Serialize, R: serde::de::DeserializeOwned>(
        &self,
        method: Method,
        suffix: &str,
        body: Option<&P>,
    ) -> Result<R, CloudError> {
        self.authed_as(method, &format!("/api/v1/ai{suffix}"), body)
            .await
    }

    pub(crate) async fn offline_visibility(
        &self,
    ) -> Result<fluxdown_protocol::OfflineVisibilityDto, CloudError> {
        self.client
            .public(Method::GET, "/api/v1/offline/visibility", None::<&Value>)
            .await
    }

    /// `GET /api/v1/ai/status`（免鉴权）：未登录时的 AI 助手入口可见性。
    pub(crate) async fn ai_status<R: serde::de::DeserializeOwned>(&self) -> Result<R, CloudError> {
        self.client
            .public(Method::GET, "/api/v1/ai/status", None::<&Value>)
            .await
    }

    /// `POST /api/v1/ai{suffix}`：提问这类「POST 即返回 SSE」的端点；调用方负责读取响应流。
    pub(crate) async fn ai_stream<P: Serialize + ?Sized>(
        &self,
        suffix: &str,
        body: &P,
    ) -> Result<reqwest::Response, CloudError> {
        self.client
            .authenticated_stream_request_epoch(
                Method::POST,
                &format!("/api/v1/ai{suffix}"),
                Some(body),
                self.request_epoch(),
            )
            .await
    }

    /// `GET /api/v1/ai{suffix}`：提问执行的事件续读（SSE）与提问附图（二进制）这类 GET 流式响应；
    /// 调用方负责读取响应体。
    pub(crate) async fn ai_get_stream(
        &self,
        suffix: &str,
    ) -> Result<reqwest::Response, CloudError> {
        self.client
            .authenticated_stream_epoch(&format!("/api/v1/ai{suffix}"), self.request_epoch())
            .await
    }

    /// 本机 `(device_id, platform)`（建 AI 会话时随客户端信息上报）。
    pub(crate) async fn ai_device(&self) -> (String, String) {
        let (device_id, _name, platform) = self.client.device_identity().await;
        (device_id, platform)
    }

    pub async fn is_authenticated(&self) -> bool {
        self.client.is_authenticated().await
    }

    pub(crate) fn session_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.client.session_changes()
    }

    /// 账号资料重新读取或经令牌轮换变化的代次（见 [`super::CloudClient::profile_refreshes`]）。
    pub(crate) fn profile_refreshes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.client.profile_refreshes()
    }

    pub async fn sync_events(&self, device_id: &str) -> Result<reqwest::Response, CloudError> {
        self.client
            .authenticated_stream_epoch(
                &format!("/api/v1/sync/events?deviceId={}", encode(device_id)),
                self.request_epoch(),
            )
            .await
    }

    pub async fn sync_pull(&self, since: u64, device_id: &str) -> Result<Value, CloudError> {
        self.authed(
            Method::GET,
            &format!(
                "/api/v1/sync/items?since={since}&deviceId={}",
                encode(device_id)
            ),
            None::<&Value>,
        )
        .await
    }

    pub async fn sync_push<P: Serialize>(&self, body: &P) -> Result<Value, CloudError> {
        self.authed(Method::PUT, "/api/v1/sync/items", Some(body))
            .await
    }

    /// `GET /cdn/config`：公开端点（未登录也能拿到 hints base 与 resolver 清单）。
    pub async fn cdn_config(&self) -> Result<Value, CloudError> {
        self.client
            .public(Method::GET, "/api/v1/cdn/config", None::<&Value>)
            .await
    }

    pub async fn cdn_report<P: Serialize>(&self, body: &P) -> Result<Value, CloudError> {
        self.authed(Method::POST, "/api/v1/cdn/report", Some(body))
            .await
    }

    /// `POST /bt-guard/evidence`（账号鉴权）：BT 防吸血证据上报。遥测红线例外，唯一调用方是
    /// `bt_guard::evidence`；单批 ≤ 200 条由调用方保证。
    pub(crate) async fn bt_guard_evidence<P: Serialize, R: serde::de::DeserializeOwned>(
        &self,
        body: &P,
    ) -> Result<R, CloudError> {
        self.authed_as(Method::POST, "/api/v1/bt-guard/evidence", Some(body))
            .await
    }

    /// `GET /fluxlink/me`（账号鉴权）：本账号的社区加速状态与贡献。
    /// `POST /fluxlink/catalog/complaints`；不要求开启社区功能。
    pub(crate) async fn fluxlink_complain(
        &self,
        report: &fluxdown_protocol::CommunityReportParams,
    ) -> Result<Value, CloudError> {
        self.authed(
            Method::POST,
            "/api/v1/fluxlink/catalog/complaints",
            Some(report),
        )
        .await
    }

    pub(crate) async fn fluxlink_me<R: serde::de::DeserializeOwned>(
        &self,
        app_id: u32,
    ) -> Result<R, CloudError> {
        self.authed_as(
            Method::GET,
            &format!("/api/v1/fluxlink/me?appId={app_id}"),
            None::<&Value>,
        )
        .await
    }

    /// 代发社区加速数据面的控制面请求，返回状态码与正文。
    pub(crate) async fn fluxlink_forward(
        &self,
        call: &fluxdown_protocol::CommunityCallDto,
    ) -> Result<(u16, Vec<u8>), CloudError> {
        /// 实现的 FluxLink 接入规范版本。
        const SPEC: (&str, &str) = ("X-Fluxlink-Spec", "1");
        const MARGIN: std::time::Duration = std::time::Duration::from_secs(10);

        let method = match call.method.as_str() {
            "GET" => Method::GET,
            "POST" => Method::POST,
            "DELETE" => Method::DELETE,
            _ => return Err(CloudError::local("unexpected community method".to_owned())),
        };
        // 令牌只能用在这组接口上。
        let known = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_');
        if !call.path.bytes().all(known) {
            return Err(CloudError::local("unexpected community path".to_owned()));
        }
        let request = super::client::ForwardRequest {
            method,
            path: &format!("/api/v1/fluxlink/{}", call.path),
            query: &call.query,
            header: SPEC,
            body: call.body.as_ref(),
            signed_in: call.signed_in,
            timeout: std::time::Duration::from_secs(call.wait_secs.min(60)) + MARGIN,
        };
        self.client
            .forward_epoch(request, self.request_epoch())
            .await
    }

    /// `GET /fluxlink/config`：公开端点。
    pub(crate) async fn fluxlink_config<R: serde::de::DeserializeOwned>(
        &self,
        app_id: u32,
    ) -> Result<R, CloudError> {
        self.client
            .public(
                Method::GET,
                &format!("/api/v1/fluxlink/config?appId={app_id}"),
                None::<&Value>,
            )
            .await
    }

    // ---- 云端推送通知（契约 §3，`/api/v1/notifications/*`）----

    /// `GET /notifications/catalog`：公开接口（匿名），返回管理员启用的渠道种类（固定顺序）。
    pub async fn notify_catalog(
        &self,
    ) -> Result<Vec<fluxdown_protocol::CloudNotifyKindDto>, CloudError> {
        #[derive(serde::Deserialize)]
        struct Catalog {
            #[serde(default)]
            kinds: Vec<fluxdown_protocol::CloudNotifyKindDto>,
        }
        let catalog: Catalog = self
            .client
            .public::<Value, Catalog>(Method::GET, "/api/v1/notifications/catalog", None)
            .await?;
        Ok(catalog.kinds)
    }

    /// `GET /notifications/overview`。
    pub async fn notify_overview(
        &self,
    ) -> Result<fluxdown_protocol::CloudNotifyOverviewDto, CloudError> {
        self.notify_call(Method::GET, "/overview", None::<&Value>)
            .await
    }

    /// `POST /notifications/channels`。
    pub async fn notify_create_channel(
        &self,
        params: &fluxdown_protocol::CloudNotifyChannelCreateParams,
    ) -> Result<fluxdown_protocol::CloudNotifyChannelDto, CloudError> {
        self.notify_call(Method::POST, "/channels", Some(params))
            .await
    }

    /// `PATCH /notifications/channels/{id}`：只提交显式给出的字段（`id` 在路径里）。
    pub async fn notify_update_channel(
        &self,
        params: &fluxdown_protocol::CloudNotifyChannelUpdateParams,
    ) -> Result<fluxdown_protocol::CloudNotifyChannelDto, CloudError> {
        let mut body = serde_json::Map::new();
        if let Some(name) = &params.name {
            body.insert("name".to_owned(), Value::from(name.as_str()));
        }
        if let Some(enabled) = params.enabled {
            body.insert("enabled".to_owned(), Value::from(enabled));
        }
        if let Some(events) = &params.events {
            body.insert("events".to_owned(), Value::from(events.clone()));
        }
        if let Some(addresses) = &params.addresses {
            body.insert("addresses".to_owned(), Value::from(addresses.clone()));
        }
        self.notify_call(
            Method::PATCH,
            &format!("/channels/{}", encode(&params.id)),
            Some(&Value::Object(body)),
        )
        .await
    }

    /// `DELETE /notifications/channels/{id}`。
    pub async fn notify_delete_channel(&self, id: &str) -> Result<(), CloudError> {
        let _: Value = self
            .notify_call(
                Method::DELETE,
                &format!("/channels/{}", encode(id)),
                None::<&Value>,
            )
            .await?;
        Ok(())
    }

    /// `POST /notifications/email/code`：向非账号邮箱发 6 位验证码。
    pub async fn notify_send_email_code(
        &self,
        address: &str,
    ) -> Result<fluxdown_protocol::CloudNotifyEmailCodeResult, CloudError> {
        self.notify_call(
            Method::POST,
            "/email/code",
            Some(&serde_json::json!({ "address": address })),
        )
        .await
    }

    /// `POST /notifications/email/verify`：校验验证码，把地址记为本账号已验证的通知邮箱。
    pub async fn notify_verify_email(&self, address: &str, code: &str) -> Result<(), CloudError> {
        let _: Value = self
            .notify_call(
                Method::POST,
                "/email/verify",
                Some(&serde_json::json!({ "address": address, "code": code })),
            )
            .await?;
        Ok(())
    }

    /// `POST /notifications/channels/{id}/test`（同步发送，不计额度）。
    pub async fn notify_test_channel(
        &self,
        id: &str,
    ) -> Result<fluxdown_protocol::CloudNotifyTestResult, CloudError> {
        self.notify_call(
            Method::POST,
            &format!("/channels/{}/test", encode(id)),
            None::<&Value>,
        )
        .await
    }

    /// `POST /notifications/telegram/bind`。
    pub async fn notify_telegram_bind(
        &self,
    ) -> Result<fluxdown_protocol::CloudNotifyTelegramBindDto, CloudError> {
        self.notify_call(Method::POST, "/telegram/bind", None::<&Value>)
            .await
    }

    /// `GET /notifications/telegram/bind/{code}`。
    pub async fn notify_telegram_bind_status(
        &self,
        code: &str,
    ) -> Result<fluxdown_protocol::CloudNotifyTelegramBindStatusDto, CloudError> {
        self.notify_call(
            Method::GET,
            &format!("/telegram/bind/{}", encode(code)),
            None::<&Value>,
        )
        .await
    }

    /// `GET /notifications/deliveries?limit=&before=`。
    pub async fn notify_deliveries(
        &self,
        params: &fluxdown_protocol::CloudNotifyDeliveriesParams,
    ) -> Result<fluxdown_protocol::CloudNotifyDeliveriesPage, CloudError> {
        let mut query = format!("?limit={}", params.limit.unwrap_or(50).clamp(1, 100));
        if let Some(before) = params.before.as_deref().filter(|value| !value.is_empty()) {
            query.push_str("&before=");
            query.push_str(&encode(before));
        }
        self.notify_call(Method::GET, &format!("/deliveries{query}"), None::<&Value>)
            .await
    }

    /// `POST /notifications/events`：批量上报任务事件（≤ 50 条，由调用方分批）。
    pub async fn notify_report_events<P: Serialize>(
        &self,
        events: &[P],
    ) -> Result<NotifyReportResponse, CloudError> {
        self.notify_call(
            Method::POST,
            "/events",
            Some(&serde_json::json!({ "events": events })),
        )
        .await
    }

    async fn notify_call<P: Serialize, R: serde::de::DeserializeOwned>(
        &self,
        method: Method,
        suffix: &str,
        body: Option<&P>,
    ) -> Result<R, CloudError> {
        let value = self
            .authed(method, &format!("/api/v1/notifications{suffix}"), body)
            .await?;
        serde_json::from_value(value)
            .map_err(|error| CloudError::invalid_response(error.to_string()))
    }

    pub async fn profile_call<P: Serialize>(
        &self,
        method: Method,
        suffix: &str,
        body: Option<&P>,
    ) -> Result<Value, CloudError> {
        self.authed(method, &format!("/api/v1/me{suffix}"), body)
            .await
    }

    /// `PUT /me/avatar`：上传已规范化的头像（见 [`super::avatar::normalize`]），返回最新 `MeResponse`。
    pub(crate) async fn upload_avatar(
        &self,
        avatar: super::avatar::Avatar,
    ) -> Result<Value, CloudError> {
        let body = super::client::RequestBody::Bytes {
            content_type: avatar.content_type,
            bytes: avatar.bytes,
        };
        self.client
            .authenticated_body_epoch(
                Method::PUT,
                "/api/v1/me/avatar",
                Some(body),
                self.request_epoch(),
            )
            .await
    }

    pub(crate) async fn persist_profile(
        &self,
        epoch: super::client::RequestEpoch,
        value: Value,
    ) -> Result<fluxdown_protocol::AgentSessionDto, CloudError> {
        let profile = serde_json::from_value::<fluxdown_protocol::CloudProfile>(value)
            .map_err(|error| CloudError::invalid_response(error.to_string()))?;
        self.client.persist_profile(epoch, profile).await
    }

    /// 重读 `GET /me` 并写回钉在 `epoch` 上的会话（套餐 / 权益变化时投影 `SessionChanged`）。
    pub(crate) async fn refresh_profile(
        &self,
        epoch: super::client::RequestEpoch,
    ) -> Result<(), CloudError> {
        let value = self.at_epoch(epoch).profile().await?;
        self.persist_profile(epoch, value).await.map(|_| ())
    }

    pub async fn clear_session(&self) -> Result<(), CloudError> {
        self.client.clear_session().await
    }

    pub(crate) async fn clear_session_epoch(
        &self,
        epoch: super::client::RequestEpoch,
    ) -> Result<(), CloudError> {
        self.client.clear_session_epoch(epoch).await
    }

    /// 非用户主动结束会话：先发 `SessionRevoked(reason)` 再清会话。
    pub async fn revoke_session(
        &self,
        reason: fluxdown_protocol::ErrorReason,
    ) -> Result<(), CloudError> {
        self.client.revoke_session(reason).await
    }

    pub(crate) async fn revoke_session_epoch(
        &self,
        reason: fluxdown_protocol::ErrorReason,
        epoch: super::client::RequestEpoch,
    ) -> Result<(), CloudError> {
        self.client.revoke_session_epoch(reason, epoch).await
    }

    pub(crate) async fn forget_account_epoch(
        &self,
        epoch: super::client::RequestEpoch,
    ) -> Result<(), CloudError> {
        self.client.forget_account_epoch(epoch).await
    }

    /// 当前登录账号 id；未登录为 `None`。
    pub async fn current_user_id(&self) -> Option<String> {
        self.client.current_user_id().await
    }

    #[must_use]
    pub fn endpoint(&self) -> fluxdown_protocol::CloudEndpointDto {
        self.client.endpoint()
    }

    pub async fn set_endpoint(
        &self,
        base_url: &str,
    ) -> Result<fluxdown_protocol::CloudEndpointDto, CloudError> {
        self.client.set_endpoint(base_url).await
    }

    async fn authed_as<P: Serialize, R: serde::de::DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&P>,
    ) -> Result<R, CloudError> {
        self.client
            .authenticated_epoch(method, path, body, self.request_epoch())
            .await
    }

    async fn authed<P: Serialize>(
        &self,
        method: Method,
        path: &str,
        body: Option<&P>,
    ) -> Result<Value, CloudError> {
        self.client
            .authenticated_epoch(method, path, body, self.request_epoch())
            .await
    }

    /// 离线下载 `/api/v1/offline/*` 的无正文请求；后续写本机绑定时用同一纪元确认会话没被换。
    pub(crate) async fn offline_request<R: serde::de::DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        epoch: super::client::RequestEpoch,
    ) -> Result<R, CloudError> {
        self.client
            .authenticated_epoch(method, path, None::<&()>, epoch)
            .await
    }

    /// 建任务不在 401 后重发；上传种子可用单独的总超时。取消时用 `may_have_sent` 判断是否可能已送达。
    pub(crate) async fn offline_create<P: Serialize, R: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: &P,
        epoch: super::client::RequestEpoch,
        timeout: Option<std::time::Duration>,
        may_have_sent: &mut bool,
    ) -> Result<R, CloudRequestFailure> {
        self.client
            .authenticated_json_with_delivery(
                Method::POST,
                path,
                Some(body),
                epoch,
                timeout,
                Some(may_have_sent),
            )
            .await
    }
}

/// 嗅探规则分享 id：云端分配的 16 位 `[0-9a-z]`。
fn is_sniff_share_id(id: &str) -> bool {
    id.len() == 16
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte.is_ascii_lowercase())
}

/// `GET /private-plugins` 响应（`revision` 等未使用字段忽略）。
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PrivateCatalogBody {
    #[serde(default)]
    pub entries: Vec<fluxdown_protocol::MarketEntryDto>,
    #[serde(default)]
    pub revoked: Vec<PrivateRevokedBody>,
    /// 该账号存在授权行（含过期、软撤销）的全部 pluginId。字段缺失（旧版云端）= `None`，
    /// 与「存在但为空」的 `Some([])` 不同：`None` 时客户端不得解封任何撤回。
    #[serde(default)]
    pub scope: Option<Vec<String>>,
}

/// 撤回清单项：用户授权范围内被标记的版本。
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PrivateRevokedBody {
    pub plugin_id: String,
    pub version: String,
    #[serde(default)]
    pub yanked: String,
}

/// `POST /private-plugins/{pluginId}/download` 响应。票据本身只存在于 `url` 里，是单次凭据：
/// 不实现 `Debug`，不进入日志。
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PrivateDownloadTicket {
    /// 相对 API 根的路径：`/api/v1/private-plugins/packages/{ticket}`。
    pub url: String,
    pub content_hash: String,
    pub bytes: u64,
}

/// `POST /themes` 响应。
#[derive(serde::Deserialize)]
struct ThemeSubmissionBody {
    submission: fluxdown_protocol::CloudThemeSubmissionDto,
}

/// `GET /themes/mine` 响应。
#[derive(serde::Deserialize)]
struct ThemeMineBody {
    submissions: Vec<fluxdown_protocol::CloudThemeSubmissionDto>,
}

/// `GET /plugins/favorites/counts` 响应。
#[derive(serde::Deserialize)]
struct FavoriteCountsBody {
    #[serde(default)]
    counts: std::collections::BTreeMap<String, u64>,
}

/// `GET /plugins/favorites` 响应。
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct FavoriteMineBody {
    #[serde(default)]
    plugin_ids: Vec<String>,
}

/// `POST /notifications/events` 响应：逐条结果与最新额度用量。
#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotifyReportResponse {
    #[serde(default)]
    pub results: Vec<NotifyReportResult>,
    #[serde(default)]
    pub usage: Option<fluxdown_protocol::cloud_notify::CloudNotifyUsageDto>,
}

/// 单条事件的受理结果。
#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotifyReportResult {
    pub delivery_id: String,
    /// `accepted` / `duplicate` / `no_channel` / `quota_exceeded` / `disabled`。
    pub outcome: String,
}

pub(crate) fn encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push('%');
            encoded.push_str(&format!("{byte:02X}"));
        }
    }
    encoded
}
