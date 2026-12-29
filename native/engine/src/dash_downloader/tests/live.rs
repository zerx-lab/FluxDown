use super::{
    dash_db, dash_params, hit_targets, request_target, scratch_dir, serve, serve_with_headers,
};
use crate::dash_downloader::TEMP_EXT;
use crate::job::DownloadParams;
use crate::recording::Control;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

// Standalone tests exercise the same claim that the manager performs before
// each generation. A failed previous attempt must not remain the starting state.
async fn run_dash_download(params: DownloadParams) {
    params
        .db
        .update_task_status(&params.task_id, 5, "")
        .await
        .unwrap();
    crate::dash_downloader::run_dash_download(params).await;
}

async fn run_dash_download_with_identity(
    params: DownloadParams,
    _identity: Option<()>,
    control: &Control,
) {
    let db = params.db.clone();
    let id = params.task_id.clone();
    let tx = params.progress_tx.clone();
    db.update_task_status(&id, 5, "").await.unwrap();
    crate::dash_downloader::run_dash_download_with_identity(params, None, Some(control))
        .await
        .commit_standalone(&db, &id, &tx)
        .await;
}

const TASK: &str = "t-dash";
const PRIMARY: &str = "hls_resume_t-dash";
const AUDIO: &str = "hls_audio_resume_t-dash";

pub(in crate::dash_downloader) struct Fixture {
    dir: PathBuf,
    db: crate::db::Db,
}

impl Fixture {
    pub(in crate::dash_downloader) async fn new() -> Self {
        let dir = scratch_dir("live");
        let db = dash_db(&dir).await;
        Self { dir, db }
    }

    pub(in crate::dash_downloader) fn params(&self, url: &str, resume: bool) -> DownloadParams {
        let mut p = dash_params(url, &self.dir, &self.db, crate::intercept::noop(), resume);
        p.ffmpeg_path = Some(self.dir.join("unavailable-ffmpeg"));
        p
    }

    async fn status(&self) -> i32 {
        self.db.load_task_by_id(TASK).await.unwrap().unwrap().status
    }

    fn partial(&self) -> PathBuf {
        self.dir.join(format!("out.mp4{TEMP_EXT}"))
    }

    async fn completed(&self, bytes: &[u8]) {
        let task = self.db.load_task_by_id(TASK).await.unwrap().unwrap();
        assert_eq!(task.status, 3, "{}", task.error_message);
        assert_eq!(std::fs::read(self.dir.join(task.file_name)).unwrap(), bytes);
        assert!(!self.partial().exists());
        for key in [PRIMARY, AUDIO] {
            assert!(self.db.get_config(key).await.unwrap().is_none());
        }
        assert!(self.db.recording_journal(TASK).await.unwrap().is_none());
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.dir) {
            eprintln!("clean DASH fixture: {error}");
        }
    }
}

pub(in crate::dash_downloader) fn mpd(
    dynamic: bool,
    start: u64,
    repeat: u64,
    audio: bool,
    signature: &str,
) -> String {
    let attrs = if dynamic {
        r#"type="dynamic" availabilityStartTime="2020-01-01T00:00:00Z" minimumUpdatePeriod="PT0.01S""#
    } else {
        r#"type="static""#
    };
    let audio = if audio {
        format!(
            r#"<AdaptationSet contentType="audio"><Representation id="a" codecs="mp4a.40.2">
          <SegmentTemplate timescale="4" initialization="ai" startNumber="{}" media="a-$Number%02d$">
          <SegmentTimeline><S t="{}" d="4" r="{repeat}"/></SegmentTimeline></SegmentTemplate>
          </Representation></AdaptationSet>"#,
            start + 1,
            start * 4
        )
    } else {
        String::new()
    };
    format!(
        r#"<MPD {attrs}><Period id="p" start="PT0S">
        <AdaptationSet contentType="video" codecs="avc1">
        <SegmentTemplate timescale="2" initialization="$RepresentationID$-init" media="v-$Time$?sig={signature}">
        <SegmentTimeline><S t="{}" d="2" r="{repeat}"/></SegmentTimeline></SegmentTemplate>
        <Representation id="v" bandwidth="100"/></AdaptationSet>{audio}</Period></MPD>"#,
        start * 2
    )
}

#[tokio::test]
async fn recording_same_name_category_move_confirms_final_location()
-> Result<(), Box<dyn std::error::Error>> {
    let f = Fixture::new().await;
    let target = f.dir.join("archive");
    let route = crate::category_route::CategoryRoute {
        base_dir: f.dir.to_string_lossy().into_owned(),
        rules: vec![crate::category_route::CategoryRule {
            extensions: vec!["mp4".into()],
            save_dir: target.to_string_lossy().into_owned(),
            ..Default::default()
        }],
        ..Default::default()
    };
    f.db.set_task_category_route(TASK, &serde_json::to_string(&route)?)
        .await?;
    let count = AtomicUsize::new(0);
    let (addr, _) = serve(Arc::new(move |request| match request_target(request) {
        "/m.mpd" => (
            200,
            mpd(
                count.fetch_add(1, Ordering::SeqCst) == 0,
                0,
                0,
                false,
                "live",
            )
            .into_bytes(),
        ),
        "/v-init" => (200, b"init".to_vec()),
        "/v-0?sig=live" => (200, b"first".to_vec()),
        _ => (404, vec![]),
    }))
    .await;
    run_dash_download(f.params(&format!("http://{addr}/m.mpd"), false)).await;
    let task =
        f.db.load_task_by_id(TASK)
            .await?
            .ok_or("missing recording")?;
    assert_eq!(task.status, 3, "{}", task.error_message);
    assert_eq!(PathBuf::from(task.save_dir), target);
    assert_eq!(std::fs::read(target.join("out.mp4"))?, b"initfirst");
    assert!(f.db.recording_journal(TASK).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn ordinary_static_mpd_needs_no_live_clock_or_refresh() {
    let f = Fixture::new().await;
    let (addr, hits) = serve(Arc::new(|request| match request_target(request) {
        "/m.mpd" => (200, mpd(false, 0, 1, false, "vod").into_bytes()),
        "/v-init" => (200, b"init".to_vec()),
        "/v-0?sig=vod" => (200, b"first".to_vec()),
        "/v-2?sig=vod" => (200, b"last".to_vec()),
        _ => (404, vec![]),
    }))
    .await;
    run_dash_download(f.params(&format!("http://{addr}/m.mpd"), false)).await;
    f.completed(b"initfirstlast").await;
    assert_eq!(
        hit_targets(&hits),
        ["/m.mpd", "/v-init", "/v-0?sig=vod", "/v-2?sig=vod"]
    );
}

#[tokio::test]
async fn live_segments_filter_applies_to_each_new_window() {
    use crate::intercept::drive::tests::{ScriptedInterceptor, entry};
    use crate::intercept_port::InterceptStage::LiveSegments;

    let f = Fixture::new().await;
    let count = AtomicUsize::new(0);
    let (addr, hits) = serve(Arc::new(move |request| {
        let path = request_target(request);
        let body = match path {
            "/m.mpd" => match count.fetch_add(1, Ordering::SeqCst) {
                0 => mpd(true, 0, 1, false, "first"),
                1 => mpd(true, 1, 2, false, "refresh"),
                _ => mpd(false, 1, 2, false, "tail"),
            },
            _ => path.to_owned(),
        };
        (200, body.into_bytes())
    }))
    .await;
    let mut p = f.params(&format!("http://{addr}/m.mpd"), false);
    p.interceptor = Arc::new(
        ScriptedInterceptor::new(vec![entry("live@test", &[LiveSegments], true)]).reply(
            "live@test",
            LiveSegments,
            Ok(Some(r#"{"drop":[1]}"#)),
        ),
    );
    tokio::time::timeout(Duration::from_secs(10), run_dash_download(p))
        .await
        .unwrap();
    f.completed(b"/v-init/v-0?sig=first/v-4?sig=refresh").await;
    assert_eq!(
        hit_targets(&hits),
        [
            "/m.mpd",
            "/v-init",
            "/v-0?sig=first",
            "/m.mpd",
            "/v-4?sig=refresh",
            "/m.mpd"
        ]
    );
}

#[tokio::test]
async fn redirect_duplicate_window_and_static_tail_preserve_independent_tracks() {
    let f = Fixture::new().await;
    let count = AtomicUsize::new(0);
    let (addr, hits) = serve_with_headers(move |request| {
        let path = request_target(request);
        let body = match path {
            "/root.mpd" => return (302, "Location: /live/r.mpd\r\n".into(), vec![]),
            "/live/r.mpd" => match count.fetch_add(1, Ordering::SeqCst) {
                0 => mpd(true, 0, 1, true, "first"),
                1 => mpd(true, 0, 1, true, "renewed"),
                _ => mpd(false, 1, 2, true, "last")
                    .replace("<Period ", r#"<Period duration="PT3S" "#),
            }
            .replace(
                r#"<AdaptationSet contentType="audio"><Representation"#,
                r#"<AdaptationSet><Representation mimeType="audio/mp4""#,
            ),
            _ => path.strip_prefix("/live/").unwrap_or(path).to_owned(),
        };
        (200, String::new(), body.into_bytes())
    })
    .await;
    let p = f.params(&format!("http://{addr}/root.mpd"), false);
    tokio::time::timeout(Duration::from_secs(10), run_dash_download(p))
        .await
        .unwrap();
    f.completed(b"v-initv-0?sig=firstv-2?sig=firstv-4?sig=last")
        .await;
    assert_eq!(
        std::fs::read(f.dir.join("out.audio.m4a")).unwrap(),
        b"aia-01a-02a-03"
    );
    assert_eq!(
        f.db.load_task_artifacts(TASK).await.unwrap(),
        ["out.audio.m4a"]
    );
    assert_eq!(
        hit_targets(&hits),
        [
            "/root.mpd",
            "/live/r.mpd",
            "/live/v-init",
            "/live/v-0?sig=first",
            "/live/ai",
            "/live/a-01",
            "/live/v-2?sig=first",
            "/live/a-02",
            "/live/r.mpd",
            "/live/r.mpd",
            "/live/v-4?sig=last",
            "/live/a-03"
        ]
    );
}

#[tokio::test]
async fn stop_publishes_only_complete_media_and_never_overwrites() {
    let f = Fixture::new().await;
    let (addr, _) = serve(Arc::new(|request| match request_target(request) {
        "/m.mpd" => (200, mpd(true, 0, 0, false, "live").into_bytes()),
        "/v-init" => (200, b"init".to_vec()),
        _ => (200, b"one".to_vec()),
    }))
    .await;
    let mut p = f.params(&format!("http://{addr}/m.mpd"), false);
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    p.progress_tx = tx.into();
    let token = p.cancel_token.clone();
    let control = Control::new(TASK);
    let observe = async {
        let mut stopped = false;
        while let Some(update) = rx.recv().await {
            if update.status == 1 && update.downloaded_bytes == 7 && !stopped {
                assert_eq!(update.runtime.unwrap().recording, Some("dash"));
                std::fs::write(f.dir.join("out.mp4"), b"unrelated").unwrap();
                control.save();
                token.cancel();
                stopped = true;
            }
        }
        assert!(stopped);
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(run_dash_download_with_identity(p, None, &control), observe);
    })
    .await
    .unwrap();
    f.completed(b"initone").await;
    assert_eq!(std::fs::read(f.dir.join("out.mp4")).unwrap(), b"unrelated");
}

#[tokio::test]
async fn preserve_then_resume_static_uses_saved_quality_and_absolute_watermark() {
    let f = Fixture::new().await;
    let count = AtomicUsize::new(0);
    let (addr, hits) = serve(Arc::new(move |req| {
        let path = request_target(req);
        let data = match path {
            "/m.mpd" => match count.fetch_add(1, Ordering::SeqCst) {
                0 => mpd(true, 0, 0, false, "sensitive"),
                _ => mpd(false, 0, 1, false, "new").replace(
                    "</AdaptationSet>",
                    r#"<Representation id="higher" bandwidth="999"/></AdaptationSet>"#,
                ),
            },
            "/v-init" => "init".into(),
            "/v-0?sig=sensitive" => "one".into(),
            "/v-2?sig=new" => "two".into(),
            _ => return (404, vec![]),
        };
        (200, data.into_bytes())
    }))
    .await;
    let url = format!("http://{addr}/m.mpd");
    let mut p = f.params(&url, false);
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    p.progress_tx = tx.into();
    let token = p.cancel_token.clone();
    let control = Control::new(TASK);
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(run_dash_download_with_identity(p, None, &control), async {
            while let Some(update) = rx.recv().await {
                if update.status == 1 && update.downloaded_bytes == 7 {
                    control.preserve();
                    token.cancel();
                }
            }
        });
    })
    .await
    .unwrap();
    let raw = f.db.get_config(PRIMARY).await.unwrap().unwrap();
    assert!(!raw.contains("sensitive"));
    assert_eq!(std::fs::read(f.partial()).unwrap(), b"initone");
    assert!(!f.dir.join("out.mp4").exists());
    run_dash_download(f.params(&url, true)).await;
    f.completed(b"initonetwo").await;
    assert_eq!(
        hit_targets(&hits),
        [
            "/m.mpd",
            "/v-init",
            "/v-0?sig=sensitive",
            "/m.mpd",
            "/v-init",
            "/v-2?sig=new"
        ]
    );
}

#[tokio::test]
async fn static_tail_without_new_media_can_finish_after_init_expires() {
    let f = Fixture::new().await;
    let count = AtomicUsize::new(0);
    let (addr, hits) = serve(Arc::new(move |req| match request_target(req) {
        "/m.mpd" => {
            let first = count.fetch_add(1, Ordering::SeqCst) == 0;
            (200, mpd(first, 0, 0, false, "one").into_bytes())
        }
        "/v-init" if count.load(Ordering::SeqCst) == 1 => (200, b"init".to_vec()),
        "/v-0?sig=one" => (200, b"one".to_vec()),
        _ => (403, vec![]),
    }))
    .await;
    let url = format!("http://{addr}/m.mpd");
    let mut p = f.params(&url, false);
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    p.progress_tx = tx.into();
    let token = p.cancel_token.clone();
    let control = Control::new(TASK);
    tokio::join!(run_dash_download_with_identity(p, None, &control), async {
        while let Some(update) = rx.recv().await {
            if update.status == 1 && update.downloaded_bytes == 7 {
                control.preserve();
                token.cancel();
            }
        }
    });
    assert_eq!(std::fs::read(f.partial()).unwrap(), b"initone");
    run_dash_download(f.params(&url, true)).await;
    f.completed(b"initone").await;
    assert_eq!(
        hit_targets(&hits),
        ["/m.mpd", "/v-init", "/v-0?sig=one", "/m.mpd"]
    );
}

#[tokio::test]
async fn signed_init_rotation_checks_content_on_refresh_and_same_url_resume() {
    let f = Fixture::new().await;
    let count = AtomicUsize::new(0);
    let (addr, hits) = serve(Arc::new(move |req| {
        let path = request_target(req);
        let body = match path {
            "/m.mpd" => {
                let n = count.fetch_add(1, Ordering::SeqCst);
                let init = match n {
                    0 => "ai?sig=secret1",
                    2 => "new-ai",
                    _ => "ai?sig=secret2",
                };
                mpd(n < 2, 0, n.min(2) as u64, true, "live")
                    .replace(r#""ai""#, &format!(r#""{init}""#))
            }
            "/ai?sig=secret1" => "audio".into(),
            "/ai?sig=secret2" if count.load(Ordering::SeqCst) == 2 => "audio".into(),
            "/new-ai" | "/ai?sig=secret2" => "changed".into(),
            _ => path.trim_start_matches('/').to_owned(),
        };
        (200, body.into_bytes())
    }))
    .await;
    let url = format!("http://{addr}/m.mpd");
    for resume in [false, true] {
        tokio::time::timeout(
            Duration::from_secs(5),
            run_dash_download(f.params(&url, resume)),
        )
        .await
        .unwrap();
        assert_eq!(f.status().await, 4);
        for key in [PRIMARY, AUDIO] {
            let raw = f.db.get_config(key).await.unwrap().unwrap();
            assert!(!raw.contains("secret"));
        }
        assert_eq!(
            std::fs::read(f.partial()).unwrap(),
            b"v-initv-0?sig=livev-2?sig=live"
        );
        assert_eq!(
            std::fs::read(f.dir.join(format!("out.audio.m4a{TEMP_EXT}"))).unwrap(),
            b"audioa-01a-02"
        );
    }
    assert_eq!(
        hit_targets(&hits),
        [
            "/m.mpd",
            "/v-init",
            "/v-0?sig=live",
            "/ai?sig=secret1",
            "/a-01",
            "/m.mpd",
            "/ai?sig=secret2",
            "/v-2?sig=live",
            "/a-02",
            "/m.mpd",
            "/new-ai",
            "/m.mpd",
            "/v-init",
            "/ai?sig=secret2",
        ]
    );
}

#[tokio::test]
async fn changed_audio_layout_seals_before_appending_either_incompatible_track() {
    let f = Fixture::new().await;
    let count = AtomicUsize::new(0);
    let (addr, hits) = serve(Arc::new(move |req| {
        let path = request_target(req);
        let body = match path {
            "/m.mpd" => {
                let first = count.fetch_add(1, Ordering::SeqCst) == 0;
                let xml = mpd(first, 0, u64::from(!first), true, "abc");
                let stereo = r#"<AudioChannelConfiguration schemeIdUri="urn:mpeg:dash:23003:3:audio_channel_configuration:2011" value="2"/>"#;
                let xml = xml.replace(r#"<AdaptationSet contentType="audio">"#,
                    &format!(r#"<AdaptationSet contentType="audio">{stereo}"#));
                if first {
                    xml
                } else {
                    // An explicit representation-level descriptor supersedes
                    // the inherited stereo configuration.
                    xml.replace(r#"initialization="ai""#, r#"initialization="new-ai""#)
                        .replace(r#"codecs="mp4a.40.2">"#,
                            &format!(r#"codecs="mp4a.40.2">{}"#, stereo.replace(r#"value="2""#, r#"value="6""#)))
                }
            }
            _ => path.trim_start_matches('/').to_owned(),
        };
        (200, body.into_bytes())
    })).await;
    let url = format!("http://{addr}/m.mpd");
    tokio::time::timeout(
        Duration::from_secs(5),
        run_dash_download(f.params(&url, false)),
    )
    .await
    .unwrap();
    f.completed(b"v-initv-0?sig=abc").await;
    assert_eq!(
        std::fs::read(f.dir.join("out.audio.m4a")).unwrap(),
        b"aia-01"
    );
    assert_eq!(
        hit_targets(&hits),
        [
            "/m.mpd",
            "/v-init",
            "/v-0?sig=abc",
            "/ai",
            "/a-01",
            "/m.mpd"
        ]
    );
}

#[tokio::test]
async fn init_alone_or_deleted_recording_never_publishes() {
    for delete in [false, true] {
        let f = Fixture::new().await;
        let control = Control::new(TASK);
        let token = tokio_util::sync::CancellationToken::new();
        let stop = token.clone();
        let signal = control.clone();
        let (addr, _) = serve(Arc::new(move |req| match request_target(req) {
            "/m.mpd" => (200, mpd(true, 0, 1, false, "x").into_bytes()),
            "/v-init" => (200, b"init".to_vec()),
            "/v-0?sig=x" if delete => (200, b"prefix".to_vec()),
            _ => {
                signal.save();
                if delete {
                    signal.delete();
                }
                stop.cancel();
                (200, b"late".to_vec())
            }
        }))
        .await;
        let mut p = f.params(&format!("http://{addr}/m.mpd"), false);
        p.cancel_token = token;
        tokio::time::timeout(
            Duration::from_secs(5),
            run_dash_download_with_identity(p, None, &control),
        )
        .await
        .unwrap();
        assert_ne!(f.status().await, 3);
        assert!(!f.dir.join("out.mp4").exists());
        assert_eq!(
            std::fs::read(f.partial()).unwrap(),
            if delete { &b"initprefix"[..] } else { b"" }
        );
        assert!(f.db.recording_journal(TASK).await.unwrap().is_none());
    }
}

#[tokio::test]
async fn future_media_waits_for_static_tail_and_window_jump_reports_a_gap() {
    let f = Fixture::new().await;
    let count = AtomicUsize::new(0);
    let (addr, hits) = serve(Arc::new(move |request| {
        let path = request_target(request);
        let body = match path {
            "/m.mpd" => match count.fetch_add(1, Ordering::SeqCst) {
                0 => mpd(true, 0, 0, false, "ok"),
                1 => mpd(true, 100_000_000_000, 0, false, "future"),
                _ => mpd(false, 100_000_000_000, 0, false, "tail"),
            },
            "/v-init" => "init".into(),
            "/v-0?sig=ok" => "one".into(),
            "/v-200000000000?sig=tail" => "tail".into(),
            _ => return (404, vec![]),
        };
        (200, body.into_bytes())
    }))
    .await;
    let p = f.params(&format!("http://{addr}/m.mpd"), false);
    tokio::time::timeout(Duration::from_secs(10), run_dash_download(p))
        .await
        .unwrap();
    f.completed(b"initonetail").await;
    assert_eq!(
        hit_targets(&hits),
        [
            "/m.mpd",
            "/v-init",
            "/v-0?sig=ok",
            "/m.mpd",
            "/m.mpd",
            "/v-200000000000?sig=tail"
        ]
    );
    let page =
        f.db.query_task_activity(&crate::model::TaskActivityQuery {
            task_id: TASK.into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        page.entries
            .iter()
            .any(|e| e.kind == "warning" && e.message.contains("2–200000000000"))
    );
}

#[tokio::test]
async fn html_in_static_tail_never_reaches_stop_and_save_after_resume() {
    let f = Fixture::new().await;
    let control = Control::new(TASK);
    let signal = control.clone();
    let token = tokio_util::sync::CancellationToken::new();
    let stop = token.clone();
    let windows = AtomicUsize::new(0);
    let (addr, _) = serve_with_headers(move |request| {
        let body = match request_target(request) {
            "/m.mpd" => match windows.fetch_add(1, Ordering::SeqCst) {
                0 => mpd(true, 0, 0, false, "live"),
                1 => mpd(false, 0, 1, false, "tail"),
                _ => mpd(true, 0, 1, false, "resume"),
            },
            "/v-init" => "init".into(),
            "/v-0?sig=live" => "one".into(),
            "/v-2?sig=tail" => {
                return (
                    200,
                    "Content-Type: Text/HTML; charset=utf-8\r\n".into(),
                    b"<html>login</html>".to_vec(),
                );
            }
            "/v-2?sig=resume" => {
                signal.save();
                stop.cancel();
                "late".into()
            }
            path => panic!("unexpected request {path}"),
        };
        (200, String::new(), body.into_bytes())
    })
    .await;
    let url = format!("http://{addr}/m.mpd");
    run_dash_download(f.params(&url, false)).await;
    let task = f.db.load_task_by_id(TASK).await.unwrap().unwrap();
    assert_eq!(task.status, 4);
    assert!(task.error_message.contains("expected media"));
    assert_eq!(std::fs::read(f.partial()).unwrap(), b"initone");
    assert!(!f.dir.join("out.mp4").exists());

    let mut p = f.params(&url, true);
    p.cancel_token = token;
    tokio::time::timeout(
        Duration::from_secs(5),
        run_dash_download_with_identity(p, None, &control),
    )
    .await
    .unwrap();
    f.completed(b"initone").await;
}

#[tokio::test]
async fn json_initialization_and_media_are_not_recorded() {
    for init in [true, false] {
        let f = Fixture::new().await;
        let (addr, _) = serve_with_headers(move |request| match request_target(request) {
            "/m.mpd" => (200, String::new(), mpd(true, 0, 0, false, "x").into_bytes()),
            "/v-init" if !init => (200, "Content-Type: video/mp4\r\n".into(), b"init".to_vec()),
            "/v-init" => (
                200,
                "Content-Type: application/json\r\n".into(),
                b"{}".to_vec(),
            ),
            _ => (
                200,
                "Content-Type: application/problem+JSON; charset=utf-8\r\n".into(),
                b"{}".to_vec(),
            ),
        })
        .await;
        tokio::time::timeout(
            Duration::from_secs(5),
            run_dash_download(f.params(&format!("http://{addr}/m.mpd"), false)),
        )
        .await
        .unwrap();
        assert_eq!(f.status().await, 4);
        assert_eq!(std::fs::metadata(f.partial()).unwrap().len(), 0);
        assert!(!f.dir.join("out.mp4").exists());
    }
}

#[tokio::test]
async fn rejected_signed_segment_keeps_http_status_but_not_url_in_db_and_event() {
    assert_signed_segment_failure(None, "403").await;
}

#[tokio::test]
async fn signed_redirect_loop_omits_request_url_in_db_and_event() {
    assert_signed_segment_failure(Some("/loop?sig=private-location"), "too many redirects").await;
}

#[tokio::test]
async fn unsupported_redirect_omits_location_in_db_and_event() {
    assert_signed_segment_failure(
        Some("ftp://mirror.example/media?sig=private-location"),
        "unsupported scheme",
    )
    .await;
}

async fn assert_signed_segment_failure(location: Option<&'static str>, reason: &str) {
    let f = Fixture::new().await;
    let (addr, _) = serve_with_headers(move |request| match request_target(request) {
        "/m.mpd" => (
            200,
            String::new(),
            mpd(true, 0, 0, false, "private-signature").into_bytes(),
        ),
        "/v-init" => (200, String::new(), b"init".to_vec()),
        _ => match location {
            Some(url) => (302, format!("Location: {url}\r\n"), vec![]),
            None => (403, String::new(), vec![]),
        },
    })
    .await;
    let mut p = f.params(&format!("http://{addr}/m.mpd"), false);
    p.client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("manual redirect client");
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    p.progress_tx = tx.into();
    run_dash_download(p).await;
    let task = f.db.load_task_by_id(TASK).await.unwrap().unwrap();
    assert_eq!(task.status, 4);
    assert!(
        task.error_message.contains(reason),
        "{}",
        task.error_message
    );
    assert!(!task.error_message.contains("private-signature"));
    assert!(!task.error_message.contains("private-location"));
    assert!(!task.error_message.contains("mirror.example"));
    assert!(!task.error_message.contains(&addr.to_string()));
    let mut failure = None;
    while let Some(event) = rx.recv().await {
        if event.status == 4 {
            failure = Some(event.error_message);
        }
    }
    assert_eq!(failure, Some(task.error_message));
}

#[tokio::test]
async fn partial_http_response_never_commits_failed_segment_or_init() {
    let f = Fixture::new().await;
    let (addr, _) = serve(Arc::new(|request| match request_target(request) {
        "/m.mpd" => (200, mpd(true, 0, 0, false, "partial").into_bytes()),
        "/v-init" => (200, b"init".to_vec()),
        _ => (206, b"part".to_vec()),
    }))
    .await;
    run_dash_download(f.params(&format!("http://{addr}/m.mpd"), false)).await;
    assert_eq!(f.status().await, 4);
    assert_eq!(std::fs::metadata(f.partial()).unwrap().len(), 0);
    assert!(!f.dir.join("out.mp4").exists());
    assert!(f.db.recording_journal(TASK).await.unwrap().is_none());
}

#[tokio::test]
async fn ended_or_incompatible_manifest_saves_verified_prefix_on_resume() {
    // 404, multiple periods, incompatible codec or interval changes all leave
    // the original verified prefix intact and never append from the new MPD.
    for case in 0..4 {
        let f = Fixture::new().await;
        let count = AtomicUsize::new(0);
        let (addr, hits) = serve(Arc::new(move |req| match request_target(req) {
            "/m.mpd" if count.fetch_add(1, Ordering::SeqCst) == 0 => {
                (200, mpd(true, 0, 0, false, "first").into_bytes())
            }
            "/m.mpd" => {
                let xml = mpd(false, 0, 1, false, "changed");
                match case {
                    0 => (404, vec![]),
                    1 => (200, xml.replace("</MPD>", "<Period/></MPD>").into_bytes()),
                    2 => (200, xml.replace("avc1", "hevc").into_bytes()),
                    _ => (
                        200,
                        xml.replace(r#"t="0" d="2""#, r#"t="1" d="1""#).into_bytes(),
                    ),
                }
            }
            "/v-init" => (200, b"init".to_vec()),
            "/v-0?sig=first" => (200, b"one".to_vec()),
            path => panic!("incompatible manifest requested {path}"),
        }))
        .await;
        let url = format!("http://{addr}/m.mpd");
        let mut p = f.params(&url, false);
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        p.progress_tx = tx.into();
        let token = p.cancel_token.clone();
        let control = Control::new(TASK);
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(run_dash_download_with_identity(p, None, &control), async {
                while let Some(update) = rx.recv().await {
                    if update.status == 1 && update.downloaded_bytes == 7 {
                        control.preserve();
                        token.cancel();
                    }
                }
            });
        })
        .await
        .unwrap();
        assert_eq!(std::fs::read(f.partial()).unwrap(), b"initone");
        tokio::time::timeout(
            Duration::from_secs(25),
            run_dash_download(f.params(&url, true)),
        )
        .await
        .unwrap();
        f.completed(b"initone").await;
        let requests = hit_targets(&hits);
        assert_eq!(&requests[..3], ["/m.mpd", "/v-init", "/v-0?sig=first"]);
        assert!(requests[3..].iter().all(|path| path == "/m.mpd"));
        assert_eq!(requests.len(), if case == 0 { 7 } else { 4 });
    }
}

#[tokio::test]
async fn ended_manifest_does_not_publish_a_modified_local_prefix() {
    let f = Fixture::new().await;
    let count = AtomicUsize::new(0);
    let (addr, hits) = serve(Arc::new(move |req| match request_target(req) {
        "/m.mpd" if count.fetch_add(1, Ordering::SeqCst) == 0 => {
            (200, mpd(true, 0, 0, false, "first").into_bytes())
        }
        "/m.mpd" => (404, vec![]),
        "/v-init" => (200, b"init".to_vec()),
        "/v-0?sig=first" => (200, b"one".to_vec()),
        _ => panic!("unexpected request"),
    }))
    .await;
    let url = format!("http://{addr}/m.mpd");
    let mut p = f.params(&url, false);
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    p.progress_tx = tx.into();
    let token = p.cancel_token.clone();
    let control = Control::new(TASK);
    tokio::join!(run_dash_download_with_identity(p, None, &control), async {
        while let Some(update) = rx.recv().await {
            if update.status == 1 && update.downloaded_bytes == 7 {
                control.preserve();
                token.cancel();
            }
        }
    });
    std::fs::write(f.partial(), b"foreign").unwrap();
    run_dash_download(f.params(&url, true)).await;
    assert_eq!(f.status().await, 4);
    assert!(!f.dir.join("out.mp4").exists());
    assert_eq!(std::fs::read(f.partial()).unwrap(), b"foreign");
    assert_eq!(hit_targets(&hits), ["/m.mpd", "/v-init", "/v-0?sig=first"]);
}

#[tokio::test]
async fn one_missing_media_segment_is_retried_skipped_and_recording_continues() {
    let f = Fixture::new().await;
    let count = AtomicUsize::new(0);
    let (addr, hits) = serve(Arc::new(move |req| match request_target(req) {
        "/m.mpd" => {
            let first = count.fetch_add(1, Ordering::SeqCst) == 0;
            (200, mpd(first, 0, 2, false, "live").into_bytes())
        }
        "/v-init" => (200, b"init".to_vec()),
        "/v-0?sig=live" => (200, b"one".to_vec()),
        "/v-2?sig=live" => (404, vec![]),
        "/v-4?sig=live" => (200, b"three".to_vec()),
        _ => panic!("unexpected request"),
    }))
    .await;
    tokio::time::timeout(
        Duration::from_secs(25),
        run_dash_download(f.params(&format!("http://{addr}/m.mpd"), false)),
    )
    .await
    .unwrap();
    f.completed(b"initonethree").await;
    let requests = hit_targets(&hits);
    assert_eq!(
        requests
            .iter()
            .filter(|path| path.as_str() == "/v-2?sig=live")
            .count(),
        4
    );
    let page =
        f.db.query_task_activity(&crate::model::TaskActivityQuery {
            task_id: TASK.into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        page.entries
            .iter()
            .any(|e| e.kind == "warning" && e.message.contains("2–4") && e.message.contains("404"))
    );
}

#[tokio::test]
async fn consecutive_missing_segments_stop_at_verified_prefix() {
    let f = Fixture::new().await;
    let (addr, hits) = serve(Arc::new(|req| match request_target(req) {
        "/m.mpd" => (200, mpd(true, 0, 4, false, "live").into_bytes()),
        "/v-init" => (200, b"init".to_vec()),
        "/v-0?sig=live" => (200, b"one".to_vec()),
        "/v-2?sig=live" | "/v-4?sig=live" | "/v-6?sig=live" => (404, vec![]),
        path => panic!("recording should stop after the third gap: {path}"),
    }))
    .await;
    tokio::time::timeout(
        Duration::from_secs(50),
        run_dash_download(f.params(&format!("http://{addr}/m.mpd"), false)),
    )
    .await
    .unwrap();
    f.completed(b"initone").await;
    let requests = hit_targets(&hits);
    for path in ["/v-2?sig=live", "/v-4?sig=live", "/v-6?sig=live"] {
        assert_eq!(
            requests.iter().filter(|hit| hit.as_str() == path).count(),
            4
        );
    }
    let page =
        f.db.query_task_activity(&crate::model::TaskActivityQuery {
            task_id: TASK.into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        page.entries
            .iter()
            .any(|e| e.kind == "warning" && e.message.contains("连续分片"))
    );
}

#[tokio::test]
async fn shutdown_saves_committed_raw_tracks_without_remux() {
    let f = Fixture::new().await;
    let count = AtomicUsize::new(0);
    let (addr, _) = serve(Arc::new(move |req| match request_target(req) {
        "/m.mpd" => (
            200,
            mpd(
                count.fetch_add(1, Ordering::SeqCst) == 0,
                0,
                0,
                true,
                "live",
            )
            .into_bytes(),
        ),
        "/v-init" => (200, b"init".to_vec()),
        "/v-0?sig=live" => (200, b"one".to_vec()),
        "/ai" => (200, b"ai".to_vec()),
        "/a-01" => (200, b"audio".to_vec()),
        _ => panic!("unexpected request"),
    }))
    .await;
    let mut p = f.params(&format!("http://{addr}/m.mpd"), false);
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    p.progress_tx = tx.into();
    let token = p.cancel_token.clone();
    let control = Control::new(TASK);
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(run_dash_download_with_identity(p, None, &control), async {
            while let Some(update) = rx.recv().await {
                if update.status == 1 && update.downloaded_bytes == 14 {
                    f.db.closing.cancel();
                    control.save();
                    token.cancel();
                }
            }
        });
    })
    .await
    .unwrap();
    f.completed(b"initone").await;
    assert_eq!(
        std::fs::read(f.dir.join("out.audio.m4a")).unwrap(),
        b"aiaudio"
    );
}

#[tokio::test]
async fn malformed_windows_are_rejected_before_any_segment_request() {
    let base = mpd(true, 0, 0, false, "x");
    for xml in [
        base.replace("availabilityStartTime", "unsupported"),
        base.replace("start=\"PT0S\"", ""),
        base.replace("<Period", "<UTCTiming/><Period"),
        base.replace("<SegmentTemplate", "<ContentProtection/><SegmentTemplate"),
        base.replace(
            "<SegmentTemplate",
            "<SegmentTemplate availabilityTimeComplete=\"false\"",
        ),
        base.replace(
            "<SegmentTemplate",
            "<SegmentTemplate availabilityTimeOffset=\"1\"",
        ),
        base.replace("r=\"0\"", "r=\"-1\""),
        base.replace("timescale=\"2\"", "timescale=\"0\""),
        base.replace("r=\"0\"", "r=\"10000\""),
        base.replace("t=\"0\" d=\"2\"", "t=\"18446744073709551614\" d=\"2\""),
        base.replace("PT0.01S", "PT18446744073709551615H"),
        base.replace("$Time$", "$Time%099999999d$"),
        base.replace("</MPD>", "<Period/></MPD>"),
        base.replace("SegmentTimeline", "NoTimeline"),
    ] {
        let f = Fixture::new().await;
        let (addr, hits) = serve(Arc::new(move |_| (200, xml.as_bytes().to_vec()))).await;
        let p = f.params(&format!("http://{addr}/m.mpd"), false);
        tokio::time::timeout(Duration::from_secs(3), run_dash_download(p))
            .await
            .unwrap();
        assert_eq!(f.status().await, 4);
        assert_eq!(hit_targets(&hits), ["/m.mpd"]);
        assert!(!f.partial().exists());
    }
}

#[tokio::test]
async fn transient_manifest_failure_on_resume_keeps_checkpoint_then_recovers() {
    let f = Fixture::new().await;
    let count = AtomicUsize::new(0);
    let (addr, _) = serve(Arc::new(move |request| match request_target(request) {
        "/m.mpd" => match count.fetch_add(1, Ordering::SeqCst) {
            0 => (200, mpd(true, 0, 0, false, "first").into_bytes()),
            1..=4 => (503, b"temporarily unavailable".to_vec()),
            _ => (200, mpd(false, 0, 1, false, "tail").into_bytes()),
        },
        "/v-init" => (200, b"init".to_vec()),
        "/v-0?sig=first" => (200, b"one".to_vec()),
        "/v-2?sig=tail" => (200, b"two".to_vec()),
        _ => (404, vec![]),
    }))
    .await;
    let url = format!("http://{addr}/m.mpd");
    let mut p = f.params(&url, false);
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    p.progress_tx = tx.into();
    let token = p.cancel_token.clone();
    let control = Control::new(TASK);
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(run_dash_download_with_identity(p, None, &control), async {
            while let Some(update) = rx.recv().await {
                if update.status == 1 && update.downloaded_bytes == 7 {
                    control.preserve();
                    token.cancel();
                }
            }
        });
    })
    .await
    .unwrap();
    let saved = f.db.get_config(PRIMARY).await.unwrap();
    tokio::time::timeout(
        Duration::from_secs(30),
        run_dash_download(f.params(&url, true)),
    )
    .await
    .unwrap();
    assert_ne!(f.status().await, 3);
    assert_eq!(f.db.get_config(PRIMARY).await.unwrap(), saved);
    assert_eq!(std::fs::read(f.partial()).unwrap(), b"initone");
    assert!(f.db.recording_journal(TASK).await.unwrap().is_none());
    run_dash_download(f.params(&url, true)).await;
    f.completed(b"initonetwo").await;
}

#[tokio::test]
async fn gateway_html_during_manifest_refresh_is_retried() {
    let f = Fixture::new().await;
    let count = AtomicUsize::new(0);
    let (addr, hits) = serve(Arc::new(move |request| match request_target(request) {
        "/m.mpd" => match count.fetch_add(1, Ordering::SeqCst) {
            0 => (200, mpd(true, 0, 0, false, "first").into_bytes()),
            1 => (200, b"<html><body>gateway error</body></html>".to_vec()),
            _ => (200, mpd(false, 0, 1, false, "tail").into_bytes()),
        },
        "/v-init" => (200, b"init".to_vec()),
        "/v-0?sig=first" => (200, b"one".to_vec()),
        "/v-2?sig=tail" => (200, b"two".to_vec()),
        _ => (404, vec![]),
    }))
    .await;
    tokio::time::timeout(
        Duration::from_secs(15),
        run_dash_download(f.params(&format!("http://{addr}/m.mpd"), false)),
    )
    .await
    .unwrap();
    f.completed(b"initonetwo").await;
    assert_eq!(
        hit_targets(&hits)
            .iter()
            .filter(|path| **path == "/m.mpd")
            .count(),
        3
    );
}
