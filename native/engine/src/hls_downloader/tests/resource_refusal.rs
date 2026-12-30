use super::{ScriptedInterceptor, refresh_calls, token_params};
use crate::hls_downloader::{DownloadSpec, ProtocolKind, Refresher};
use crate::intercept_port::{FileScope, InterceptStage, InterceptorEntry, TaskInterceptor};
use reqwest::{StatusCode, Url};
use std::sync::Arc;

type TestResult = Result<(), Box<dyn std::error::Error>>;
const ROOT: &str = "https://media.test/master.m3u8";
const SEGMENT: &str = "https://media.test/s0.ts";

/// 仅分片可换发；让第一个调用挂起一轮，确保并发请求在刷新结束前进入。
struct SegmentOnly(Arc<ScriptedInterceptor>);

#[async_trait::async_trait]
impl TaskInterceptor for SegmentOnly {
    fn entries(&self) -> &[InterceptorEntry] {
        self.0.entries()
    }

    fn source_url(&self) -> &str {
        self.0.source_url()
    }

    async fn call(
        &self,
        identity: &str,
        stage: InterceptStage,
        arg_json: String,
        file_root: Option<FileScope>,
    ) -> Result<Option<String>, String> {
        let ctx: serde_json::Value = serde_json::from_str(&arg_json).map_err(|e| e.to_string())?;
        tokio::task::yield_now().await;
        let patch = self.0.call(identity, stage, arg_json, file_root).await?;
        Ok(patch.filter(|_| ctx["request"]["url"] == SEGMENT))
    }
}

#[tokio::test]
async fn concurrent_root_refusals_do_not_block_segment_refresh() -> TestResult {
    let dir = tempfile::tempdir()?;
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let (mut params, interceptor) = token_params(
        "root-refusal",
        ROOT,
        dir.path(),
        &db,
        Some(r#"{"cookies":"sid=fresh"}"#),
    )?;
    params.interceptor = Arc::new(SegmentOnly(interceptor.clone()));
    let spec = DownloadSpec::for_hls(params.spec.clone())
        .with_refresher(Refresher::for_params(&params, ProtocolKind::Hls));
    let used = spec.current();
    let root = Url::parse(ROOT)?;
    let reject = || spec.refresh_after_rejection(&used, StatusCode::FORBIDDEN, Some(&root));
    let (first, second) = tokio::try_join!(reject(), reject())?;
    assert!(first.is_none() && second.is_none());
    assert_eq!(refresh_calls(&interceptor)?.len(), 1);

    let segment = Url::parse(SEGMENT)?;
    let fresh = spec
        .refresh_after_rejection(&used, StatusCode::FORBIDDEN, Some(&segment))
        .await?
        .ok_or("segment refresh suppressed by root refusal")?;
    assert_eq!(fresh.cookies, "sid=fresh");
    assert!(Arc::ptr_eq(&fresh, &spec.current()));
    let calls = refresh_calls(&interceptor)?;
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0]["request"]["url"], ROOT);
    assert_eq!(calls[1]["request"]["url"], SEGMENT);
    Ok(())
}

#[tokio::test]
async fn refusal_distinguishes_query_and_status_but_not_fragment() -> TestResult {
    let dir = tempfile::tempdir()?;
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let (params, interceptor) = token_params("signed-segment", ROOT, dir.path(), &db, None)?;
    let spec = DownloadSpec::for_hls(params.spec.clone())
        .with_refresher(Refresher::for_params(&params, ProtocolKind::Hls));
    let used = spec.current();
    for (suffix, status, expected_calls) in [
        ("?sig=a%2Fb#one", StatusCode::FORBIDDEN, 1),
        ("?sig=a%2Fb#two", StatusCode::FORBIDDEN, 1),
        ("?sig=other#two", StatusCode::FORBIDDEN, 2),
        ("?sig=other#two", StatusCode::UNAUTHORIZED, 3),
    ] {
        let url = Url::parse(&format!("{SEGMENT}{suffix}"))?;
        assert!(
            spec.refresh_after_rejection(&used, status, Some(&url))
                .await?
                .is_none()
        );
        assert_eq!(
            refresh_calls(&interceptor)?.len(),
            expected_calls,
            "{suffix} {status}"
        );
    }
    let calls = refresh_calls(&interceptor)?;
    assert_eq!(calls[0]["request"]["url"], format!("{SEGMENT}?sig=a%2Fb"));
    assert_eq!(calls[1]["request"]["url"], format!("{SEGMENT}?sig=other"));
    assert_eq!(calls[2]["status"], 401);
    Ok(())
}
