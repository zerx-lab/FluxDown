//! 云厂商元数据服务：实例 ID 与抢占回收通知。
//!
//! 一切厂商差异都来自 `WorkerCloudProfile`：元数据根地址、是否需要加固模式 token、各路径。
//! 元数据地址由引导脚本写进 `config.json`，属于受信任的平台配置，不经用户来源的连接期校验。

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::Mutex;

use crate::wire::{SpotNotice, TokenFetch, WorkerCloudProfile};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const INSTANCE_ID_ATTEMPTS: u32 = 15;
const INSTANCE_ID_RETRY: Duration = Duration::from_secs(2);

#[derive(Debug, thiserror::Error)]
pub enum MetadataError {
    #[error("元数据请求失败: {0}")]
    Request(String),
    #[error("元数据服务返回 HTTP {0}")]
    Status(u16),
    #[error("元数据返回了空的实例 ID")]
    EmptyInstanceId,
}

struct CachedToken {
    value: String,
    fetched_at: Instant,
}

/// 元数据服务客户端。
pub struct Metadata {
    client: reqwest::Client,
    profile: WorkerCloudProfile,
    token: Mutex<Option<CachedToken>>,
}

impl Metadata {
    /// # Errors
    /// 构造 HTTP 客户端失败。
    pub fn new(profile: WorkerCloudProfile) -> Result<Arc<Self>, MetadataError> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|error| MetadataError::Request(error.to_string()))?;
        Ok(Arc::new(Self {
            client,
            profile,
            token: Mutex::new(None),
        }))
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.profile.metadata_base.trim_end_matches('/'))
    }

    /// 加固模式：`PUT {base}{path}`，请求头带 TTL，响应体即 token。
    async fn fetch_token(&self, fetch: &TokenFetch) -> Result<String, MetadataError> {
        let response = self
            .client
            .put(self.url(&fetch.path))
            .header(fetch.ttl_header.as_str(), fetch.ttl_secs.to_string())
            .send()
            .await
            .map_err(|error| MetadataError::Request(error.to_string()))?;
        if !response.status().is_success() {
            return Err(MetadataError::Status(response.status().as_u16()));
        }
        let text = response
            .text()
            .await
            .map_err(|error| MetadataError::Request(error.to_string()))?;
        Ok(text.trim().to_owned())
    }

    /// 当前有效 token：缓存不足 TTL 的 80% 时复用，否则重取；`force` 丢弃缓存（被拒后重试）。
    async fn token(&self, force: bool) -> Result<Option<(String, String)>, MetadataError> {
        let Some(fetch) = &self.profile.metadata_token else {
            return Ok(None);
        };
        let mut slot = self.token.lock().await;
        let ttl = Duration::from_secs(u64::from(fetch.ttl_secs)).mul_f32(0.8);
        let reusable = !force
            && slot
                .as_ref()
                .is_some_and(|cached| cached.fetched_at.elapsed() < ttl);
        if !reusable {
            let value = self.fetch_token(fetch).await?;
            *slot = Some(CachedToken {
                value,
                fetched_at: Instant::now(),
            });
        }
        Ok(slot
            .as_ref()
            .map(|cached| (fetch.token_header.clone(), cached.value.clone())))
    }

    /// `GET {base}{path}`：200 返回响应体，404 返回 `None`，其余报错。
    async fn get(&self, path: &str) -> Result<Option<String>, MetadataError> {
        for attempt in 0..2 {
            let mut request = self.client.get(self.url(path));
            if let Some((header, value)) = self.token(attempt > 0).await? {
                request = request.header(header, value);
            }
            let response = request
                .send()
                .await
                .map_err(|error| MetadataError::Request(error.to_string()))?;
            let status = response.status();
            // 加固模式下 token 过期会得到 401 / 403：重取一次再试。
            if attempt == 0
                && self.profile.metadata_token.is_some()
                && matches!(status.as_u16(), 401 | 403)
            {
                continue;
            }
            if status.as_u16() == 404 {
                return Ok(None);
            }
            if !status.is_success() {
                return Err(MetadataError::Status(status.as_u16()));
            }
            let text = response
                .text()
                .await
                .map_err(|error| MetadataError::Request(error.to_string()))?;
            return Ok(Some(text));
        }
        Err(MetadataError::Status(401))
    }

    /// 读取实例 ID；元数据服务刚起来时会短暂不可用，重试一阵。
    ///
    /// # Errors
    /// 重试耗尽仍失败，或返回空 ID。
    pub async fn instance_id(&self) -> Result<String, MetadataError> {
        let mut last = MetadataError::EmptyInstanceId;
        for attempt in 0..INSTANCE_ID_ATTEMPTS {
            match self.get(&self.profile.instance_id_path).await {
                Ok(Some(text)) if !text.trim().is_empty() => return Ok(text.trim().to_owned()),
                Ok(_) => last = MetadataError::EmptyInstanceId,
                Err(error) => last = error,
            }
            tracing::warn!(attempt, error = %last, "instance id not available yet");
            tokio::time::sleep(INSTANCE_ID_RETRY).await;
        }
        Err(last)
    }

    /// 抢占回收通知：响应体非空即已被通知回收，返回原样的回收时间。
    ///
    /// # Errors
    /// 请求失败（调用方记日志后继续轮询）。
    pub async fn spot_termination(
        &self,
        notice: &SpotNotice,
    ) -> Result<Option<String>, MetadataError> {
        Ok(self
            .get(&notice.path)
            .await?
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty()))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use axum::Router;
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::{get, put};

    use super::*;

    #[derive(Default)]
    struct Hits {
        token_puts: AtomicU32,
        id_gets: AtomicU32,
    }

    async fn serve(hardened: bool) -> (String, Arc<Hits>) {
        let hits = Arc::new(Hits::default());
        let app = Router::new()
            .route(
                "/api/token",
                put({
                    |State(hits): State<Arc<Hits>>, headers: HeaderMap| async move {
                        hits.token_puts.fetch_add(1, Ordering::SeqCst);
                        match headers.get("x-md-ttl").and_then(|v| v.to_str().ok()) {
                            Some("21600") => (StatusCode::OK, "tok-1".to_owned()),
                            _ => (StatusCode::BAD_REQUEST, String::new()),
                        }
                    }
                }),
            )
            .route(
                "/meta/instance-id",
                get({
                    move |State(hits): State<Arc<Hits>>, headers: HeaderMap| async move {
                        hits.id_gets.fetch_add(1, Ordering::SeqCst);
                        if hardened
                            && headers.get("x-md-token").and_then(|v| v.to_str().ok())
                                != Some("tok-1")
                        {
                            return (StatusCode::UNAUTHORIZED, String::new());
                        }
                        (StatusCode::OK, "i-abc123\n".to_owned())
                    }
                }),
            )
            .route(
                "/meta/spot",
                get(|| async { (StatusCode::NOT_FOUND, String::new()) }),
            )
            .with_state(hits.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Err(error) = axum::serve(listener, app).await {
                tracing::warn!(%error, "test metadata server stopped");
            }
        });
        (format!("http://{addr}"), hits)
    }

    fn profile(base: String, hardened: bool) -> WorkerCloudProfile {
        WorkerCloudProfile {
            metadata_base: base,
            metadata_token: hardened.then(|| TokenFetch {
                path: "/api/token".to_owned(),
                ttl_header: "x-md-ttl".to_owned(),
                ttl_secs: 21_600,
                token_header: "x-md-token".to_owned(),
            }),
            instance_id_path: "/meta/instance-id".to_owned(),
            spot_notice: Some(SpotNotice {
                path: "/meta/spot".to_owned(),
                interval_secs: 5,
            }),
            deny_extra: Vec::new(),
            allow_platform: Vec::new(),
        }
    }

    #[tokio::test]
    async fn hardened_mode_fetches_token_once_then_reuses_it() {
        let (base, hits) = serve(true).await;
        let metadata = Metadata::new(profile(base, true)).unwrap();
        assert_eq!(metadata.instance_id().await.unwrap(), "i-abc123");
        assert_eq!(metadata.instance_id().await.unwrap(), "i-abc123");
        assert_eq!(hits.token_puts.load(Ordering::SeqCst), 1);
        assert_eq!(hits.id_gets.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn plain_mode_never_requests_a_token() {
        let (base, hits) = serve(false).await;
        let metadata = Metadata::new(profile(base, false)).unwrap();
        assert_eq!(metadata.instance_id().await.unwrap(), "i-abc123");
        assert_eq!(hits.token_puts.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn spot_notice_404_means_not_reclaimed() {
        let (base, _) = serve(false).await;
        let metadata = Metadata::new(profile(base, false)).unwrap();
        let notice = SpotNotice {
            path: "/meta/spot".to_owned(),
            interval_secs: 5,
        };
        assert_eq!(metadata.spot_termination(&notice).await.unwrap(), None);
    }
}
