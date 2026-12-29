//! 同一 coordinator generation 内跨 worker 共享的请求路径观测。
//!
//! - **重定向终点复用**：原始 URL 经 302 落到 CDN / 对象存储时，每个分段请求都
//!   重放一遍跳转链。实测热连接下每跳 +0.4~0.7s（GitHub release → release-assets、
//!   VS Code update → prss CDN），冷连接 +1~2s，而直连终点只要几十毫秒。首个成功
//!   响应学到终点后，后续 SYS 租约的 Range 请求直接发往终点；终点请求一旦失败
//!   （签名过期 / 一次性终点 / 按请求分配的镜像），本任务内永久退回原始 URL。
//!   直连请求以任务 URL 为凭据锚点（`HttpRequest::anchor`），与经跳转链抵达终点
//!   携带的 Cookie / Authorization 完全相同，跨源终点不会多拿到源站凭据。
//! - **请求建立延迟**：发出请求到收到响应头的 EWMA（含建连与跳转），供拆分判据
//!   估计「帮手开始收字节前要等多久」。

use crate::http_exchange::DownloadSpec;
use crate::http_request::RequestTrace;
use crate::peer_source::OriginHop;
use reqwest::header::ETAG;
use reqwest::{Client, Method, StatusCode, Url};
use std::net::SocketAddr;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

/// 记录的不同跳数上限。超出说明源站在不断换地址，视为未知。
const MAX_ROUTE_HOPS: usize = 256;
const LEARN_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Route {
    /// 全部请求经过的各跳，失败的也算。
    hops: Vec<OriginHop>,
    /// 至少有一次成功的请求从原始 URL 出发，跳转链因此完整。
    whole: bool,
    overflowed: bool,
}

#[derive(Default)]
pub(super) struct RequestPath {
    redirect_target: StdMutex<Option<String>>,
    reuse_disabled: AtomicBool,
    /// 请求建立延迟 EWMA（微秒）；0 = 尚无样本。
    setup_micros: AtomicU64,
    route: StdMutex<Route>,
}

impl RequestPath {
    /// 已学到且仍可复用的重定向终点；`None` = 使用原始 URL。
    pub(super) fn redirect_target(&self) -> Option<String> {
        if self.reuse_disabled.load(Ordering::Relaxed) {
            return None;
        }
        self.redirect_target
            .lock()
            .ok()
            .and_then(|target| target.clone())
    }

    /// 发往原始 URL 的请求最终落在 `final_url`：记住终点供后续分段直连。
    pub(super) fn learn_redirect(&self, origin: &str, final_url: &str) {
        if final_url == origin || self.reuse_disabled.load(Ordering::Relaxed) {
            return;
        }
        if let Ok(mut target) = self.redirect_target.lock()
            && target.as_deref() != Some(final_url)
        {
            *target = Some(final_url.to_owned());
        }
    }

    /// 直连终点失败：本任务内不再复用（终点可能过期、一次性或按请求分配）。
    pub(super) fn abandon_redirect(&self) {
        self.reuse_disabled.store(true, Ordering::Relaxed);
        if let Ok(mut target) = self.redirect_target.lock() {
            *target = None;
        }
    }

    /// 记录一次请求经过的各跳。`whole` = 请求从原始 URL 发出且得到了数据；其余只作补充，
    /// 不能代替完整的跳转链。
    pub(super) fn record_route(&self, hops: &[(Url, Option<SocketAddr>)], whole: bool) {
        let Ok(mut route) = self.route.lock() else {
            return;
        };
        route.whole |= whole && !hops.is_empty();
        for (url, address) in hops {
            let address = address.map(|address| address.ip());
            if route
                .hops
                .iter()
                .any(|hop| hop.address == address && hop.url == url.as_str())
            {
                continue;
            }
            if route.hops.len() == MAX_ROUTE_HOPS {
                route.overflowed = true;
                return;
            }
            route.hops.push(OriginHop {
                url: url.to_string(),
                address,
            });
        }
    }

    /// 从原始 URL 起的全部跳；还不完整时为 `None`。
    pub(super) fn route(&self) -> Option<Vec<OriginHop>> {
        let route = self.route.lock().ok()?;
        (route.whole && !route.overflowed).then(|| route.hops.clone())
    }

    /// 文件已经完整时没有数据请求，跳转链也就未知：取一个字节来得到它。
    /// 源站的版本已经不同，或请求失败时什么也不记录。
    pub(super) async fn learn_route(
        &self,
        spec: &DownloadSpec,
        client: &Client,
        url: &str,
        etag: &str,
        total: i64,
    ) {
        let (target, used) = spec.request_for(url);
        let mut trace = RequestTrace::default();
        let sent = crate::http_exchange::build_request(client, &target, Method::GET, &used)
            .header("Range", "bytes=0-0")
            .send_tracked(&mut trace);
        match tokio::time::timeout(LEARN_TIMEOUT, sent).await {
            Ok(Ok(resp)) => {
                let headers = resp.headers();
                let same = resp.status() == StatusCode::PARTIAL_CONTENT
                    && crate::http_resume::parse_content_range_total(headers) == Some(total)
                    && headers.get(ETAG).is_some_and(|given| given == etag);
                self.record_route(&trace.hops, same);
            }
            Ok(Err(error)) => tracing::debug!(%error, "the origin route is unknown"),
            Err(_) => tracing::debug!("the origin route is unknown: request timed out"),
        }
    }

    /// 记录一次「发出请求 → 收到响应头」耗时（新样本权重 1/4）。
    pub(super) fn record_setup(&self, elapsed: Duration) {
        let sample = u64::try_from(elapsed.as_micros())
            .unwrap_or(u64::MAX)
            .max(1);
        self.setup_micros
            .update(Ordering::Relaxed, Ordering::Relaxed, |old| {
                if old == 0 {
                    sample
                } else {
                    old.saturating_mul(3).saturating_add(sample) / 4
                }
            });
    }

    /// 请求建立延迟估计（秒）；无样本 = 0（不对拆分施加延迟约束）。
    pub(super) fn setup_secs(&self) -> f64 {
        Duration::from_micros(self.setup_micros.load(Ordering::Relaxed)).as_secs_f64()
    }
}

#[cfg(test)]
mod tests {
    use super::RequestPath;
    use std::time::Duration;

    #[test]
    fn learned_target_is_reused_until_abandoned_for_good() {
        let path = RequestPath::default();
        assert_eq!(path.redirect_target(), None);
        path.learn_redirect("https://a/x", "https://a/x");
        assert_eq!(path.redirect_target(), None, "未跳转不产生终点");

        path.learn_redirect("https://a/x", "https://cdn/x?sig=1");
        assert_eq!(
            path.redirect_target().as_deref(),
            Some("https://cdn/x?sig=1")
        );

        path.abandon_redirect();
        assert_eq!(path.redirect_target(), None);
        path.learn_redirect("https://a/x", "https://cdn/x?sig=2");
        assert_eq!(path.redirect_target(), None, "失败过的任务不再复用终点");
    }

    #[test]
    fn a_route_needs_one_request_from_the_original_url() {
        let hop = |url: &str, port: u16| {
            let address = std::net::SocketAddr::from(([203, 0, 113, 7], port));
            (reqwest::Url::parse(url).unwrap(), Some(address))
        };
        let path = RequestPath::default();
        path.record_route(&[hop("https://cdn/x", 1)], false);
        path.record_route(&[], true);
        assert_eq!(path.route(), None);
        path.record_route(&[hop("https://a/x", 1), hop("https://cdn/x", 1)], true);
        // 同一地址换端口不是新的一跳。
        path.record_route(&[hop("https://cdn/x", 2)], false);
        path.record_route(&[hop("https://cdn2/x", 1)], false);
        let urls: Vec<_> = path.route().unwrap().into_iter().map(|h| h.url).collect();
        assert_eq!(urls, ["https://cdn/x", "https://a/x", "https://cdn2/x"]);
        for n in 0..300 {
            path.record_route(&[hop(&format!("https://cdn/{n}"), 1)], false);
        }
        assert_eq!(path.route(), None);
    }

    #[test]
    fn setup_latency_is_smoothed() {
        let path = RequestPath::default();
        assert_eq!(path.setup_secs(), 0.0);
        path.record_setup(Duration::from_millis(800));
        assert!((path.setup_secs() - 0.8).abs() < 1e-9);
        path.record_setup(Duration::from_millis(0));
        // (800ms × 3 + 1µs) / 4 ≈ 600ms：单个快样本不会把估计清零。
        assert!((path.setup_secs() - 0.6).abs() < 1e-3);
    }
}
