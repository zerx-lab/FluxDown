use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use fluxdown_protocol::{
    ApplicationErrorCode, ErrorReason, OfflineCreateParams, OfflineHttpRequestDto, OfflinePhase,
    OfflineSourceDto, OfflineSourceKind, ResolveSourceResponse, ResolveSourceUnsupported,
};
use serde_json::json;
use tokio::time::Instant;

use super::cloud::{CloudCreated, CloudFile, CloudFileUrl, CloudTask, task_dto};
use super::paths::{Layout, safe_segment};
use super::renew::{Attempts, Failure, Queue, classify};
use super::request::SourceContext;
use super::resolve::{apply, is_segmented_manifest};
use super::{
    delivery_headers_ok, delivery_url_ok, save_base, select_files, shared_headers, take_track_pair,
    valid_task_id, validate_create,
};
use crate::state::OfflineBinding;

fn create(
    kind: OfflineSourceKind,
    url: Option<&str>,
    torrent: Option<&str>,
) -> OfflineCreateParams {
    OfflineCreateParams {
        source: OfflineSourceDto {
            kind,
            url: url.map(str::to_owned),
            torrent_base64: torrent.map(str::to_owned),
            audio_url: None,
        },
        name: None,
        request: None,
        capture_id: None,
    }
}

fn file(idx: i64, path: &str, ready: bool) -> CloudFile {
    serde_json::from_value(json!({ "idx": idx, "path": path, "size": 10, "ready": ready })).unwrap()
}

fn base() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(r"C:\Downloads")
    } else {
        PathBuf::from("/downloads")
    }
}

/// 落点必须在基准目录之内，且不含任何 `..` / 根 / 盘符成分。
fn assert_inside(dir: &Path, base: &Path) {
    assert!(
        dir.starts_with(base),
        "{} escapes {}",
        dir.display(),
        base.display()
    );
    let rest = dir.strip_prefix(base).unwrap();
    assert!(
        rest.components()
            .all(|part| matches!(part, Component::Normal(_))),
        "{} has non-normal components",
        rest.display()
    );
}

#[test]
fn create_accepts_http_and_magnet_and_strips_foreign_fields() {
    let params = validate_create(create(
        OfflineSourceKind::Http,
        Some("  https://example.com/a.iso  "),
        Some("ZA=="),
    ))
    .unwrap();
    assert_eq!(
        params.source.url.as_deref(),
        Some("https://example.com/a.iso")
    );
    assert_eq!(params.source.torrent_base64, None);

    let magnet = "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a";
    let params = validate_create(create(OfflineSourceKind::Magnet, Some(magnet), None)).unwrap();
    assert_eq!(params.source.url.as_deref(), Some(magnet));
}

#[test]
fn create_rejects_foreign_schemes_and_oversized_sources() {
    let long = format!("https://example.com/{}", "a".repeat(4096));
    for (kind, url) in [
        (OfflineSourceKind::Http, "ftp://example.com/a"),
        (OfflineSourceKind::Http, "file:///etc/passwd"),
        (OfflineSourceKind::Http, "javascript:alert(1)"),
        (OfflineSourceKind::Http, "   "),
        (OfflineSourceKind::Http, long.as_str()),
        (OfflineSourceKind::Magnet, "https://example.com/a.torrent"),
        (OfflineSourceKind::Unknown, "https://example.com/a"),
    ] {
        let error = validate_create(create(kind, Some(url), None)).unwrap_err();
        assert_eq!(
            error.reason,
            Some(ErrorReason::OfflineSourceInvalid),
            "{url}"
        );
        assert_eq!(error.field.as_deref(), Some("source"));
    }
}

#[test]
fn create_checks_torrent_payload_shape() {
    let engine = base64::engine::general_purpose::STANDARD;
    let good = engine.encode(b"d4:infod4:name1:aee");
    let params = validate_create(create(
        OfflineSourceKind::Torrent,
        Some("https://ignored.example"),
        Some(&good),
    ))
    .unwrap();
    assert_eq!(params.source.url, None);
    assert_eq!(params.source.torrent_base64.as_deref(), Some(good.as_str()));

    let not_bencode = engine.encode(b"<html>");
    let oversized = engine.encode(vec![b'd'; 4 * 1024 * 1024 + 1]);
    for payload in [
        "@@@not-base64",
        not_bencode.as_str(),
        oversized.as_str(),
        "",
    ] {
        let error =
            validate_create(create(OfflineSourceKind::Torrent, None, Some(payload))).unwrap_err();
        assert_eq!(error.reason, Some(ErrorReason::OfflineSourceInvalid));
    }
}

#[test]
fn create_trims_and_caps_names() {
    let mut params = create(OfflineSourceKind::Http, Some("https://example.com/a"), None);
    params.name = Some("  ".to_owned());
    assert_eq!(validate_create(params.clone()).unwrap().name, None);
    params.name = Some(format!(" {} ", "名".repeat(300)));
    let name = validate_create(params).unwrap().name.unwrap();
    assert_eq!(name.chars().count(), 255);
}

#[test]
fn request_context_and_captures_only_ride_on_http_sources() {
    let magnet = "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a";
    let mut params = create(OfflineSourceKind::Magnet, Some(magnet), None);
    params.request = Some(OfflineHttpRequestDto {
        cookies: "sid=1".to_owned(),
        ..OfflineHttpRequestDto::default()
    });
    // 磁力不取 HTTP 源：请求上下文丢弃。
    assert_eq!(validate_create(params.clone()).unwrap().request, None);
    // 带捕获则拒绝，不悄悄吞掉一个待确认的捕获。
    params.capture_id = Some("tx-1".to_owned());
    let error = validate_create(params).unwrap_err();
    assert_eq!(error.field.as_deref(), Some("captureId"));

    let mut params = create(OfflineSourceKind::Http, Some("https://example.com/a"), None);
    params.capture_id = Some("  ".to_owned());
    assert_eq!(validate_create(params.clone()).unwrap().capture_id, None);
    params.capture_id = Some(" tx-1 ".to_owned());
    assert_eq!(
        validate_create(params.clone())
            .unwrap()
            .capture_id
            .as_deref(),
        Some("tx-1")
    );
    params.capture_id = Some("x".repeat(129));
    assert_eq!(
        validate_create(params).unwrap_err().field.as_deref(),
        Some("captureId")
    );
}

#[test]
fn task_ids_cannot_smuggle_path_segments() {
    assert!(valid_task_id("0b1d6f9e-2c1a-4a43-9e0e-6b2f4f0c9a11").is_ok());
    for bad in [
        "",
        "../quota",
        "a/b",
        "a%2Fb",
        "a?file=1",
        "a b",
        &"a".repeat(65),
    ] {
        let error = valid_task_id(bad).unwrap_err();
        assert_eq!(error.code, ApplicationErrorCode::InvalidArgument, "{bad}");
        assert_eq!(error.field.as_deref(), Some("taskId"));
    }
}

#[test]
fn save_dir_must_be_absolute() {
    assert_eq!(save_base(None).unwrap(), None);
    assert_eq!(save_base(Some("  ")).unwrap(), None);
    assert_eq!(
        save_base(Some(base().to_str().unwrap())).unwrap(),
        Some(base())
    );
    assert!(save_base(Some("relative/dir")).is_err());
}

#[test]
fn delivery_urls_must_be_plain_https() {
    assert!(delivery_url_ok(
        "https://dl.example.com/c/ab?auth_key=1-2-3",
        false
    ));
    assert!(!delivery_url_ok("http://dl.example.com/c/ab", false));
    assert!(delivery_url_ok("http://127.0.0.1:9000/c/ab", true));
    for bad in [
        "file:///etc/passwd",
        "javascript:alert(1)",
        "https://user:pass@dl.example.com/a",
        "not a url",
        "https://:443/nohost",
    ] {
        assert!(!delivery_url_ok(bad, true), "{bad}");
    }
}

#[test]
fn delivery_headers_only_allow_custom_x_headers() {
    let ok: BTreeMap<String, String> = [("X-Fd-Key".to_owned(), "abc123".to_owned())].into();
    assert!(delivery_headers_ok(&ok));
    assert!(delivery_headers_ok(&BTreeMap::new()));
    for (name, value) in [
        ("Cookie", "a=b"),
        ("Host", "evil.example"),
        ("Authorization", "Bearer x"),
        ("X-Key", "a\r\nCookie: b"),
        ("X-Key", "has space"),
        ("X-Key", ""),
        ("X_Key", "v"),
    ] {
        let headers: BTreeMap<String, String> = [(name.to_owned(), value.to_owned())].into();
        assert!(!delivery_headers_ok(&headers), "{name}: {value}");
    }
    let many: BTreeMap<String, String> = (0..5)
        .map(|i| (format!("X-K{i}"), "v".to_owned()))
        .collect();
    assert!(!delivery_headers_ok(&many));
}

#[test]
fn file_selection_requires_ready_existing_files() {
    let files = vec![
        file(0, "a/1.bin", true),
        file(1, "a/2.bin", false),
        file(-1, "bad", true),
    ];

    let all = select_files(&files, &[]).unwrap();
    assert_eq!(all.iter().map(|(idx, _)| *idx).collect::<Vec<_>>(), vec![0]);

    let deduped = select_files(&files, &[0, 0]).unwrap();
    assert_eq!(deduped.len(), 1);

    let error = select_files(&files, &[1]).unwrap_err();
    assert_eq!(error.reason, Some(ErrorReason::OfflineNotReady));

    let error = select_files(&files, &[7]).unwrap_err();
    assert_eq!(error.code, ApplicationErrorCode::NotFound);

    let none_ready = vec![file(0, "x", false)];
    let error = select_files(&none_ready, &[]).unwrap_err();
    assert_eq!(error.reason, Some(ErrorReason::OfflineNotReady));
}

#[test]
fn hostile_paths_stay_inside_the_save_dir() {
    let base = base();
    let hostile = [
        "../../etc/passwd",
        "/etc/shadow",
        r"..\..\Windows\System32\evil.dll",
        r"C:\Windows\evil.dll",
        "a/./../../b/c.txt",
        "dir/\u{0}nul\u{7}.txt",
    ];
    let layout = Layout::new("task", "t-1", hostile.iter().copied());
    for path in hostile {
        let target = layout.target(path, Some(&base), || None).unwrap();
        assert_inside(target.dir.as_deref().unwrap(), &base);
        assert!(!target.file_name.contains(['/', '\\', '\0']), "{path}");
        assert!(target.file_name != ".." && target.file_name != ".");
    }
    // 单文件任务：只取最后一段做文件名，目录就是保存目录本身。
    let single = Layout::new("x", "t-2", ["../../etc/passwd"].into_iter());
    let target = single
        .target("../../etc/passwd", Some(&base), || None)
        .unwrap();
    assert_eq!(target.dir.as_deref(), Some(base.as_path()));
    assert_eq!(target.file_name, "passwd");
}

#[test]
fn unusable_paths_are_rejected() {
    let layout = Layout::new("x", "t", ["..", "a"].into_iter());
    assert!(layout.target("../..", Some(&base()), || None).is_none());
    let deep = vec!["d"; 40].join("/");
    assert!(layout.target(&deep, Some(&base()), || None).is_none());
    // 多文件任务没有用户目录也没有默认目录时无法建子目录。
    assert!(layout.target("a", None, || None).is_none());
}

#[test]
fn multi_file_layout_wraps_or_reuses_the_common_root() {
    let base = base();
    let shared = Layout::new("Show", "t", ["Show/e1.mkv", "Show/sub/e2.mkv"].into_iter());
    let target = shared
        .target("Show/sub/e2.mkv", Some(&base), || None)
        .unwrap();
    assert_eq!(target.dir, Some(base.join("Show").join("sub")));

    let loose = Layout::new("My: Pack?", "t", ["a.bin", "b.bin"].into_iter());
    let target = loose.target("a.bin", None, || Some(base.clone())).unwrap();
    assert_eq!(target.dir, Some(base.join("My_ Pack_")));
    assert_eq!(target.file_name, "a.bin");

    let unnamed = Layout::new("..", "0b1d6f9e-2c1a", ["a", "b"].into_iter());
    let target = unnamed.target("a", Some(&base), || None).unwrap();
    assert_eq!(target.dir, Some(base.join("offline-0b1d6f9e")));

    // 单文件任务不选目录时交给 daemon 默认目录（及分类路由）。
    let single = Layout::new("x", "t", ["a.iso"].into_iter());
    assert_eq!(single.target("a.iso", None, || None).unwrap().dir, None);
}

#[test]
fn segments_are_sanitized_for_every_platform() {
    assert_eq!(safe_segment("CON.txt").as_deref(), Some("_CON.txt"));
    assert_eq!(safe_segment("com1").as_deref(), Some("_com1"));
    assert_eq!(safe_segment("name. . ").as_deref(), Some("name"));
    assert_eq!(safe_segment("a<b>c|d").as_deref(), Some("a_b_c_d"));
    assert_eq!(safe_segment(" .. "), None);

    let long = format!("{}.mkv", "剧".repeat(300));
    let cut = safe_segment(&long).unwrap();
    assert!(cut.len() <= 200);
    assert!(cut.ends_with(".mkv"));
    assert!(cut.starts_with('剧'));
}

#[test]
fn renewal_classifies_engine_failures() {
    let cases = [
        (
            "HTTP status client error (403 Forbidden) for url (https://cdn.example.com/v123/a.bin)",
            Some(Failure::Expired),
        ),
        ("HTTP 410", Some(Failure::Expired)),
        (
            "HTTP status server error (502 Bad Gateway)",
            Some(Failure::Delivery),
        ),
        ("HTTP 429", Some(Failure::Delivery)),
        (
            "error sending request for url (https://x.example/404/a) [net:refused]",
            Some(Failure::Delivery),
        ),
        ("HTTP 416 range not satisfiable", None),
        ("No space left on device (os error 28)", None),
        ("permission denied: /downloads/a.bin", None),
    ];
    for (message, expected) in cases {
        assert_eq!(classify(message), expected, "{message}");
    }
}

#[test]
fn renewal_attempts_are_capped_per_window() {
    let attempts = Attempts::default();
    let start = Instant::now();
    for _ in 0..6 {
        assert!(attempts.allow("t1", start));
    }
    assert!(!attempts.allow("t1", start));
    assert!(attempts.allow("t2", start), "limits are per task");
    assert!(attempts.allow("t1", start + Duration::from_secs(31 * 60)));
}

#[test]
fn renewal_jobs_coalesce_by_attempt_while_a_reply_is_in_flight() {
    let mut queue = Queue::default();
    queue.failed("a".into(), Failure::Expired, Some(1));
    queue.failed("b".into(), Failure::Expired, None);
    queue.failed("a".into(), Failure::Delivery, Some(1));
    queue.failed("a".into(), Failure::Expired, None);
    let (first, failure, ended) = queue.next().unwrap();
    assert_eq!((&*first, failure), ("a", Failure::Delivery));
    let (second, failure, _) = queue.next().unwrap();
    assert_eq!((&*second, failure), ("b", Failure::Expired));

    // The original attempt's duplicate must not cause another renewal.
    queue.failed(first.clone(), Failure::Delivery, Some(1));
    assert!(queue.next().is_none());

    // The reset/failure frames for the restarted transfer race ahead of the
    // original RPC reply. Retain the new failure, without renewing in parallel.
    queue.restarted(&first);
    assert!(ended.ended.is_cancelled());
    queue.failed(first.clone(), Failure::Expired, Some(2));
    queue.failed(first.clone(), Failure::Delivery, Some(2));
    assert!(queue.next().is_none());
    queue.completed(first.clone());
    let (next, failure, ended) = queue.next().unwrap();
    assert_eq!((next, failure), (first.clone(), Failure::Delivery));
    assert!(!ended.ended.is_cancelled());

    // An acknowledgement alone does not start another attempt.
    queue.completed(first.clone());
    // Neither a lost observation nor a duplicate failure proves a new attempt.
    queue.lagged();
    queue.failed(first, Failure::Delivery, Some(2));
    assert!(queue.next().is_none());
}

#[test]
fn renewal_gap_requeues_only_work_that_cannot_have_committed() {
    use std::sync::atomic::Ordering;

    let mut queue = Queue::default();
    queue.failed("dispatched".into(), Failure::Expired, Some(1));
    queue.failed("waiting".into(), Failure::Expired, Some(1));
    let (dispatched, _, rpc) = queue.next().unwrap();
    let (waiting, _, queued) = queue.next().unwrap();
    rpc.commit_possible.store(true, Ordering::Relaxed);
    queue.lagged();
    assert!(queued.ended.is_cancelled());
    queue.completed(dispatched);
    queue.reconnected("dispatched");
    queue.completed(waiting);
    let (retry, _, new_job) = queue.next().unwrap();
    assert_eq!(&*retry, "waiting");
    assert!(!new_job.ended.is_cancelled());
    assert!(queue.next().is_none());
}

#[test]
fn cloud_tasks_map_to_wire_with_local_state_and_no_torrent_echo() {
    let created: CloudCreated = serde_json::from_value(json!({
        "id": "t1",
        "name": "Pack",
        "source": { "kind": "torrent" },
        "phase": "done",
        "bytesTotal": -5,
        "bytesDone": -1,
        "cacheHit": true,
        "files": [
            { "idx": 0, "path": "Pack/a.bin", "size": 100, "ready": true },
            { "idx": -3, "path": "bad", "size": 1, "ready": true },
            { "idx": 1, "path": "Pack/b.bin", "size": -9, "ready": false }
        ],
        "createdAt": "2026-12-04T00:00:00Z",
        "created": false
    }))
    .unwrap();
    assert!(!created.created);
    let local: BTreeMap<u32, String> = [(0, "local-1".to_owned())].into();
    let dto = task_dto(created.task, Some(&local));
    assert_eq!(dto.phase, OfflinePhase::Done);
    assert_eq!(dto.bytes_total, None);
    assert_eq!(dto.bytes_done, 0);
    assert_eq!(dto.fetched_files, 1);
    assert_eq!(dto.source.torrent_base64, None);
    assert_eq!(dto.files.len(), 2);
    assert_eq!(dto.files[0].local_task_id.as_deref(), Some("local-1"));
    assert_eq!(dto.files[1].size, 0);
    assert_eq!(dto.files[1].local_task_id, None);

    // 旧云端没有 `created` 字段时按新建处理。
    let legacy: CloudCreated = serde_json::from_value(json!({
        "id": "t2", "name": "a", "source": { "kind": "http", "url": "https://e.example/a" },
        "phase": "queued", "createdAt": "2026-12-04T00:00:00Z"
    }))
    .unwrap();
    assert!(legacy.created);
    let task: CloudTask = legacy.task;
    assert_eq!(task_dto(task, None).fetched_files, 0);
}

#[test]
fn file_url_headers_are_optional() {
    let issued: CloudFileUrl = serde_json::from_value(json!({
        "url": "https://dl.example.com/a", "expiresAt": "2026-12-04T00:15:00Z",
        "fileName": "a.bin", "size": 3, "domainId": "d1"
    }))
    .unwrap();
    assert!(issued.headers.is_empty());
    assert_eq!(issued.domain_id.as_deref(), Some("d1"));
}

fn http_create(url: &str, audio: Option<&str>) -> OfflineCreateParams {
    let mut params = create(OfflineSourceKind::Http, Some(url), None);
    params.source.audio_url = audio.map(str::to_owned);
    params
}

#[test]
fn segmented_manifest_suffixes_are_rejected_for_both_tracks() {
    for url in [
        "https://cdn.example.com/live/index.m3u8",
        "https://cdn.example.com/live/INDEX.M3U8?token=a.b#frag",
        "http://cdn.example.com/a/list.m3u",
        "https://cdn.example.com/manifest.mpd?x=1",
        "https://cdn.example.com/a.MPD",
    ] {
        assert!(is_segmented_manifest(url), "{url}");
        for params in [
            http_create(url, None),
            http_create("https://example.com/v.mp4", Some(url)),
        ] {
            let error = validate_create(params).unwrap_err();
            assert_eq!(
                error.reason,
                Some(ErrorReason::OfflineSourceUnsupported),
                "{url}"
            );
            assert_eq!(error.code, ApplicationErrorCode::InvalidArgument);
            assert_eq!(error.field.as_deref(), Some("source"));
        }
    }
    // 只看路径后缀：query / fragment / 主机名里的同名片段、更长的后缀都不是清单。
    for url in [
        "https://example.com/video.mp4",
        "https://example.com/a.m3u8.zip",
        "https://example.com/dl?file=a.m3u8",
        "https://example.com/dl#a.mpd",
        "https://host.m3u8/",
        "https://host.mpd",
    ] {
        assert!(!is_segmented_manifest(url), "{url}");
        assert!(validate_create(http_create(url, None)).is_ok(), "{url}");
    }
}

#[test]
fn audio_urls_are_normalized_and_only_ride_on_http_sources() {
    let video = "https://v.example.com/v.mp4";
    let params =
        validate_create(http_create(video, Some("  https://v.example.com/a.m4a  "))).unwrap();
    assert_eq!(
        params.source.audio_url.as_deref(),
        Some("https://v.example.com/a.m4a")
    );
    let params = validate_create(http_create(video, Some("   "))).unwrap();
    assert_eq!(params.source.audio_url, None);

    let long = format!("https://example.com/{}", "a".repeat(4096));
    for bad in ["ftp://v.example.com/a.m4a", "magnet:?xt=urn:btih:x", &long] {
        let error = validate_create(http_create(video, Some(bad))).unwrap_err();
        assert_eq!(
            error.reason,
            Some(ErrorReason::OfflineSourceInvalid),
            "{bad}"
        );
    }

    let mut magnet = create(
        OfflineSourceKind::Magnet,
        Some("magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a"),
        None,
    );
    magnet.source.audio_url = Some("https://v.example.com/a.m4a".to_owned());
    assert_eq!(validate_create(magnet).unwrap().source.audio_url, None);
}

fn matched(url: &str) -> ResolveSourceResponse {
    ResolveSourceResponse {
        matched: true,
        plugin_id: "demo.plugin".to_owned(),
        url: url.to_owned(),
        ..ResolveSourceResponse::default()
    }
}

#[test]
fn unmatched_plugin_results_leave_the_source_and_context_alone() {
    let mut context = SourceContext::from_form(None);
    context.cookies = "mine=1".to_owned();
    let response = ResolveSourceResponse {
        matched: false,
        url: "https://other.example/x".to_owned(),
        cookies: "x=1".to_owned(),
        ..ResolveSourceResponse::default()
    };
    assert!(apply(response, &mut context).unwrap().is_none());
    assert_eq!(context.cookies, "mine=1");
}

#[test]
fn matched_plugin_results_replace_the_source_and_overlay_the_context() {
    let mut context = SourceContext::from_form(None);
    context.cookies = "mine=1".to_owned();
    context.referrer = "https://form.example/".to_owned();
    context.user_agent = "FormUA".to_owned();
    context.http_user = "user".to_owned();
    context.headers = [
        ("cookie".to_owned(), "header=1".to_owned()),
        ("X-Keep".to_owned(), "k".to_owned()),
        ("x-token".to_owned(), "old".to_owned()),
    ]
    .into_iter()
    .collect();
    let response = ResolveSourceResponse {
        audio_url: Some(" https://cdn.example.com/a.m4s ".to_owned()),
        file_name: Some("Title.mp4".to_owned()),
        cookies: "sid=plugin".to_owned(),
        referrer: "https://site.example/p".to_owned(),
        user_agent: "PluginUA".to_owned(),
        headers: [("X-Token".to_owned(), "t".to_owned())].into(),
        ..matched(" https://cdn.example.com/v.m4s ")
    };
    let resolved = apply(response, &mut context).unwrap().unwrap();
    assert_eq!(resolved.url, "https://cdn.example.com/v.m4s");
    assert_eq!(
        resolved.audio_url.as_deref(),
        Some("https://cdn.example.com/a.m4s")
    );
    assert_eq!(resolved.file_name.as_deref(), Some("Title.mp4"));
    assert_eq!(context.cookies, "sid=plugin");
    assert_eq!(context.referrer, "https://site.example/p");
    assert_eq!(context.user_agent, "PluginUA");
    // 插件的 Cookie 取代表单的 Cookie 头；同名头（不分大小写）被替换而不是并存。
    assert_eq!(context.headers.len(), 2, "{:?}", context.headers.keys());
    assert_eq!(context.headers.get("X-Keep").map(String::as_str), Some("k"));
    assert_eq!(
        context.headers.get("X-Token").map(String::as_str),
        Some("t")
    );
    // 不属于解析结果的字段保持不变。
    assert_eq!(context.http_user, "user");
}

#[test]
fn plugin_failures_and_unusable_results_are_unsupported() {
    let long = format!("https://cdn.example.com/{}", "a".repeat(4096));
    let mut cases = vec![
        ResolveSourceResponse {
            error: "login required".to_owned(),
            ..matched("https://cdn.example.com/v.mp4")
        },
        matched(""),
        matched(&long),
        matched("https://cdn.example.com/master.m3u8?sig=1"),
        matched("ftp://cdn.example.com/v.mp4"),
        ResolveSourceResponse {
            audio_url: Some("https://cdn.example.com/a.mpd".to_owned()),
            ..matched("https://cdn.example.com/v.mp4")
        },
    ];
    for reason in [
        ResolveSourceUnsupported::Manifest,
        ResolveSourceUnsupported::Ephemeral,
        ResolveSourceUnsupported::Request,
        ResolveSourceUnsupported::Segmented,
        ResolveSourceUnsupported::Unknown,
    ] {
        cases.push(ResolveSourceResponse {
            unsupported: Some(reason),
            ..matched("https://cdn.example.com/v.mp4")
        });
    }
    for mut response in cases {
        response.cookies = "sid=plugin".to_owned();
        let mut context = SourceContext::from_form(None);
        let label = format!("{:?}", response.unsupported);
        let Err(error) = apply(response, &mut context) else {
            panic!("{label} must be rejected");
        };
        assert_eq!(
            error.reason,
            Some(ErrorReason::OfflineSourceUnsupported),
            "{label}"
        );
        // 被拒的结果不污染取源上下文。
        assert!(context.cookies.is_empty(), "{label}");
    }
}

#[test]
fn cloud_task_views_carry_retry_state_and_track_pairs() {
    let task: CloudTask = serde_json::from_value(json!({
        "id": "t3", "name": "clip", "source": { "kind": "http", "url": "https://e.example/v" },
        "phase": "queued", "attempts": 3, "retryAt": "2026-12-04T00:01:00Z", "trackPair": true,
        "error": { "code": "source_unreachable", "message": "云端节点无法连接下载源" },
        "createdAt": "2026-12-04T00:00:00Z"
    }))
    .unwrap();
    let dto = task_dto(task, None);
    assert_eq!(dto.attempts, 3);
    assert_eq!(dto.retry_at.as_deref(), Some("2026-12-04T00:01:00Z"));
    assert!(dto.track_pair);
    assert_eq!(dto.error.unwrap().code, "source_unreachable");
    assert_eq!(
        dto.source.audio_url, None,
        "the audio address is never echoed"
    );

    // 旧云端不发送这些字段；损坏的负值钳到 0。
    let legacy: CloudTask = serde_json::from_value(json!({
        "id": "t4", "name": "a", "source": { "kind": "http", "url": "https://e.example/a" },
        "phase": "queued", "attempts": -2, "createdAt": "2026-12-04T00:00:00Z"
    }))
    .unwrap();
    let dto = task_dto(legacy, None);
    assert_eq!(
        (dto.attempts, dto.retry_at.clone(), dto.track_pair),
        (0, None, false)
    );
    let wire = serde_json::to_value(&dto).unwrap();
    assert!(wire.get("trackPair").is_none() && wire.get("retryAt").is_none());
}

#[test]
fn bindings_from_older_state_files_are_plain_single_file_bindings() {
    let legacy: OfflineBinding =
        serde_json::from_value(json!({ "taskId": "t", "fileIdx": 1, "domainId": "d" })).unwrap();
    assert_eq!(legacy.audio_file_idx, None);
    let pair = OfflineBinding {
        task_id: "t".to_owned(),
        file_idx: 0,
        audio_file_idx: Some(1),
        domain_id: None,
        audio_domain_id: Some("audio-domain".into()),
    };
    let restored: OfflineBinding =
        serde_json::from_value(serde_json::to_value(&pair).unwrap()).unwrap();
    assert_eq!(restored, pair);
}

fn pair_task(track_pair: bool) -> CloudTask {
    serde_json::from_value(json!({
        "id": "t5", "name": "clip", "source": { "kind": "http", "url": "https://e.example/v" },
        "phase": "done", "trackPair": track_pair, "createdAt": "2026-12-04T00:00:00Z"
    }))
    .unwrap()
}

#[test]
fn only_a_complete_track_pair_is_taken_from_the_todo_list() {
    let video = file(0, "clip.mp4", true);
    let audio = file(1, "clip.m4a", true);
    let extra = file(2, "clip.txt", true);

    let mut todo = vec![(0, &video), (1, &audio), (2, &extra)];
    let (taken_video, taken_audio) = take_track_pair(&pair_task(true), &mut todo).unwrap();
    assert_eq!(
        (taken_video.path.as_str(), taken_audio.path.as_str()),
        ("clip.mp4", "clip.m4a")
    );
    assert_eq!(todo.iter().map(|(idx, _)| *idx).collect::<Vec<_>>(), [2]);

    // 只选了其中一个文件：按普通单文件取回，待办原样保留。
    for single in [vec![(0, &video)], vec![(1, &audio)]] {
        let mut todo = single.clone();
        assert!(take_track_pair(&pair_task(true), &mut todo).is_none());
        assert_eq!(todo.len(), single.len());
    }
    // 不是分轨任务：即使 0、1 号文件都在也不合并。
    let mut todo = vec![(0, &video), (1, &audio)];
    assert!(take_track_pair(&pair_task(false), &mut todo).is_none());
    assert_eq!(todo.len(), 2);
}

#[test]
fn track_pair_headers_merge_only_when_both_issues_agree() {
    let key = |value: &str| BTreeMap::from([("X-FluxCloud-Key".to_owned(), value.to_owned())]);
    assert_eq!(shared_headers(key("a"), key("a")), Some(key("a")));
    let lower = BTreeMap::from([("x-fluxcloud-key".to_owned(), "a".to_owned())]);
    assert_eq!(shared_headers(key("a"), lower), Some(key("a")));
    assert_eq!(shared_headers(key("a"), key("b")), None);
    assert_eq!(shared_headers(BTreeMap::new(), key("b")), Some(key("b")));
    let mut both = key("a");
    both.insert("X-Other".to_owned(), "1".to_owned());
    let other = BTreeMap::from([("X-Other".to_owned(), "1".to_owned())]);
    assert_eq!(shared_headers(key("a"), other), Some(both));
}
