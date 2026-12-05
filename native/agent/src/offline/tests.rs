use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use base64::Engine as _;
use fluxdown_protocol::{
    ApplicationErrorCode, ErrorReason, OfflineCreateParams, OfflineHttpRequestDto, OfflinePhase,
    OfflineSourceDto, OfflineSourceKind,
};
use serde_json::json;

use super::cloud::{CloudCreated, CloudFile, CloudFileUrl, CloudTask, task_dto};
use super::paths::{Layout, safe_segment};
use super::renew::{Attempts, Failure, classify, coalesce};
use super::{
    delivery_headers_ok, delivery_url_ok, save_base, select_files, valid_task_id, validate_create,
};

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
fn renewal_jobs_coalesce_per_task() {
    let jobs = vec![
        ("a".to_owned(), Failure::Expired),
        ("b".to_owned(), Failure::Expired),
        ("a".to_owned(), Failure::Delivery),
        ("a".to_owned(), Failure::Expired),
    ];
    assert_eq!(
        coalesce(jobs),
        vec![
            ("a".to_owned(), Failure::Delivery),
            ("b".to_owned(), Failure::Expired)
        ]
    );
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
