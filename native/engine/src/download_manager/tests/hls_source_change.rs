use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

use super::{FiletrackTestDir, sched_manager};
use crate::db::Db;
use crate::download_manager::{DownloadManager, NewTaskSpec};
use crate::path_guard::TEMP_EXT;

const PLAYLIST: &[u8] = b"\xef\xbb\xbf#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:1\n\
    #EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:1,\nfirst\n#EXTINF:1,\nlast\n#EXT-X-ENDLIST\n";
const MP4: &[u8] = b"\0\0\0\x18ftypisom";

async fn serve(
    listener: TcpListener,
    mut stopped: tokio::sync::oneshot::Receiver<()>,
) -> Vec<String> {
    let mut requests = Vec::new();
    loop {
        let stream = tokio::select! {
            result = listener.accept() => result.unwrap().0,
            _ = &mut stopped => return requests,
        };
        let mut stream = BufReader::new(stream);
        let mut request = String::new();
        stream.read_line(&mut request).await.unwrap();
        let path = request.split_whitespace().nth(1).unwrap();
        loop {
            let mut header = String::new();
            if stream.read_line(&mut header).await.unwrap() == 0 || header == "\r\n" {
                break;
            }
        }
        let large;
        let body: &[u8] = match path {
            "/large" => {
                large = MP4.repeat(110_000);
                &large
            }
            "/encfile?sign=new" | "/renewed" => PLAYLIST,
            "/init.mp4" => b"init",
            "/first" => b"first123",
            "/last" => b"last",
            "/encfile?sign=direct" => MP4,
            "/bad" => b"<html>signed URL expired</html>",
            "/stations" => b"#EXTM3U\n#EXT-X-CUSTOM:radio\n#EXTINF:-1,radio\nradio\n",
            "/partial" => MP4,
            _ => b"unexpected",
        };
        requests.push(request.trim().to_owned());
        // 不处理 Range 请求，所以也不声明支持：否则正文没被一次读完时下载端会拆段并反复重试。
        let status = if path == "/partial" {
            "206 Partial Content\r\nContent-Range: bytes 0-11/256"
        } else {
            "200 OK"
        };
        let mut response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        if !request.starts_with("HEAD ") {
            response.extend_from_slice(body);
        }
        // 客户端认出内容类型后就可能断开，不等正文收完。
        if let Err(error) = stream.get_mut().write_all(&response).await {
            assert!(
                matches!(
                    error.kind(),
                    std::io::ErrorKind::BrokenPipe
                        | std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionAborted
                ),
                "{error}"
            );
        }
    }
}

async fn resume(db: &Db, id: &str) -> crate::model::TaskInfo {
    // 换链和每次恢复之间重建 manager，不能依赖进程内的捕获信息。
    let mut manager = sched_manager(db, 1);
    let mut done_rx = manager.take_done_rx().unwrap();
    manager.resume_task(id).await;
    let done = tokio::time::timeout(Duration::from_secs(15), done_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(done.task_id, id);
    manager.on_task_done(done).await;
    db.load_task_by_id(id).await.unwrap().unwrap()
}

async fn paused(
    manager: &mut DownloadManager,
    dir: &FiletrackTestDir,
    base: &str,
    captured: bool,
) -> String {
    manager
        .create_task(NewTaskSpec {
            // 仅有断点的旧任务来自常规 .m3u8，不依赖扩展传来的提示。
            url: if captured {
                format!("{base}/encfile?sign=old")
            } else {
                format!("{base}/index.m3u8?sign=old")
            },
            file_name: "clip.mp4".into(),
            save_dir: dir.0.to_string_lossy().into_owned(),
            hls_hint: captured,
            segments: 4,
            start_paused: true,
            unattended_selection: true,
            ..Default::default()
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn single_track_hint_never_moves_unregistered_audio() {
    let dir = FiletrackTestDir::new("single_track_hint");
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let mut manager = sched_manager(&db, 1);
    let id = paused(&mut manager, &dir, "https://example.com", true).await;
    let audio = crate::output::build_audio_path(&dir.0.join("clip.mp4"));
    let partial = std::path::PathBuf::from(format!("{}{TEMP_EXT}", audio.display()));
    for file in [&audio, &partial] {
        std::fs::write(file, b"foreign").unwrap();
    }
    let to = dir.0.join("destination");
    let patch = crate::task_edit::storage_move(&db, &id, to.to_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    let crate::download_manager::TaskEditStep::Started(job) =
        manager.begin_task_edit(patch).await.unwrap()
    else {
        panic!("directory move must publish");
    };
    manager.finish_task_edit(job.await).await.unwrap();
    for file in [&audio, &partial] {
        assert_eq!(std::fs::read(file).unwrap(), b"foreign");
        assert!(!to.join(file.file_name().unwrap()).exists());
    }
    manager.rename_task(&id, "renamed.mp4").await.unwrap();
}

async fn check_replacement(captured: bool, partial: bool, direct: bool) {
    let dir = FiletrackTestDir::new("hls_change");
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let mut manager = sched_manager(&db, 1);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(serve(listener, stopped));
    let id = paused(&mut manager, &dir, &base, captured).await;
    let key = format!("hls_resume_{id}");
    let temp = dir.0.join(format!("clip.ts{TEMP_EXT}"));
    if partial {
        // 即使旧前缀恰好与直链等长，也不能将其视为下载完成。
        db.update_task_file_info(&id, "clip.ts", 12).await.unwrap();
        db.update_task_progress(&id, 12).await.unwrap();
        db.set_config(&key, "1:12:0").await.unwrap();
        std::fs::write(&temp, b"initfirst123").unwrap();
    }
    for path in ["/bad", "/stations", "/partial"] {
        manager
            .change_task_url(&id, &format!("{base}{path}"), None)
            .await
            .unwrap();
        let failed = resume(&db, &id).await;
        assert_eq!(failed.status, 4, "{path} must not be saved");
        assert!(!failed.hls_hint);
        if partial {
            assert_eq!(failed.downloaded_bytes, 12);
            assert_eq!(std::fs::read(&temp).unwrap(), b"initfirst123");
            assert_eq!(
                db.get_config(&key).await.unwrap().as_deref(),
                Some("1:12:0")
            );
        }
    }
    let path = if direct && !partial {
        "/large"
    } else if direct {
        "/encfile?sign=direct"
    } else {
        "/encfile?sign=new"
    };
    manager
        .change_task_url(&id, &format!("{base}{path}"), None)
        .await
        .unwrap();
    drop(manager);
    let task = resume(&db, &id).await;
    stop.send(()).unwrap();
    let requests = server.await.unwrap();
    assert_eq!(task.status, 3, "{}", task.error_message);
    let expected = if direct {
        MP4.repeat(if partial { 1 } else { 110_000 })
    } else {
        b"initfirst123last".to_vec()
    };
    let actual = std::fs::read(dir.0.join(task.file_name)).unwrap();
    assert_eq!(task.total_bytes, i64::try_from(expected.len()).unwrap());
    assert_eq!(actual.len(), expected.len());
    assert!(actual == expected);
    assert_eq!(task.hls_hint, !direct);
    assert!(!db.task_source_changed(&id).await.unwrap());
    assert!(db.get_config(&key).await.unwrap().is_none());
    assert!(!temp.exists());
    let mut expected = vec![
        "GET /bad HTTP/1.1".into(),
        "GET /stations HTTP/1.1".into(),
        "GET /partial HTTP/1.1".into(),
        format!("GET {path} HTTP/1.1"),
    ];
    if !direct {
        expected.push("GET /init.mp4 HTTP/1.1".into());
        expected.push("GET /first HTTP/1.1".into());
        expected.push("GET /last HTTP/1.1".into());
    }
    let mut observed = requests;
    observed.sort();
    expected.sort();
    assert_eq!(observed, expected);
}

#[tokio::test]
async fn queued_hls_starts_with_replacement_instead_of_stale_request() {
    let dir = FiletrackTestDir::new("queued_hls_change");
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let mut manager = sched_manager(&db, 1);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(serve(listener, stopped));
    let mut done_rx = manager.take_done_rx().unwrap();
    for (path, name) in [("/encfile?sign=new", "first.mp4"), ("/stale", "queued.mp4")] {
        let id = manager
            .create_task(NewTaskSpec {
                url: format!("{base}{path}"),
                file_name: name.into(),
                save_dir: dir.0.to_string_lossy().into_owned(),
                hls_hint: true,
                unattended_selection: true,
                ..Default::default()
            })
            .await
            .unwrap();
        if path == "/stale" {
            manager
                .change_task_url(&id, &format!("{base}/renewed"), None)
                .await
                .unwrap();
        }
    }
    for _ in 0..2 {
        let done = tokio::time::timeout(Duration::from_secs(15), done_rx.recv())
            .await
            .unwrap()
            .unwrap();
        manager.on_task_done(done).await;
    }
    stop.send(()).unwrap();
    let requests = server.await.unwrap();
    assert!(!requests.iter().any(|line| line.contains("/stale")));
    assert_eq!(
        requests
            .iter()
            .map(String::as_str)
            .filter(|line| line.contains("/renewed"))
            .collect::<Vec<_>>(),
        ["GET /renewed HTTP/1.1"]
    );
    assert_eq!(
        std::fs::read(dir.0.join("queued.mp4")).unwrap(),
        b"initfirst123last"
    );
}

#[tokio::test]
async fn renewed_signed_hls_survives_restart_before_first_fragment() {
    check_replacement(true, false, false).await;
}

#[tokio::test]
async fn legacy_checkpoint_keeps_hls_but_restarts_unverified_prefix() {
    check_replacement(false, true, false).await;
}

#[cfg(unix)]
#[tokio::test]
async fn direct_file_cannot_discard_a_recording_or_a_replaced_partial() {
    use crate::recording::{Control, store::Track};

    let dir = FiletrackTestDir::new("hls_recording_change");
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let mut manager = sched_manager(&db, 1);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(serve(listener, stopped));
    let id = paused(&mut manager, &dir, &base, true).await;
    db.update_task_file_info(&id, "clip.ts", 12).await.unwrap();
    db.update_task_progress(&id, 12).await.unwrap();
    let key = format!("hls_resume_{id}");
    let temp = dir.0.join(format!("clip.ts{TEMP_EXT}"));
    let mut track = Track::open(&db, &Control::new(&id), &temp, &key, false, "hls:video")
        .await
        .unwrap();
    track.append(5, &[], b"live-prefix!").await.unwrap();
    drop(track);
    let proof = db.get_config(&key).await.unwrap().unwrap();
    manager
        .change_task_url(&id, &format!("{base}/encfile?sign=direct"), None)
        .await
        .unwrap();
    drop(manager);
    std::fs::rename(&temp, dir.0.join("original")).unwrap();
    std::fs::write(&temp, b"foreign-file").unwrap();
    assert_eq!(resume(&db, &id).await.status, 4);
    assert_eq!(std::fs::read(&temp).unwrap(), b"foreign-file");
    assert_eq!(
        db.get_config(&key).await.unwrap().as_deref(),
        Some(proof.as_str())
    );
    assert!(db.task_source_changed(&id).await.unwrap());

    // 即使只剩独立音轨的旧版歧义断点，也不能在 HTTP 交接时悄悄清除。
    let audio = format!("hls_audio_resume_{id}");
    db.set_config(&key, "1:12:0").await.unwrap();
    db.set_config(&audio, "1:12:5").await.unwrap();
    assert_eq!(resume(&db, &id).await.status, 4);
    assert_eq!(
        db.get_config(&audio).await.unwrap().as_deref(),
        Some("1:12:5")
    );
    assert_eq!(std::fs::read(&temp).unwrap(), b"foreign-file");
    stop.send(()).unwrap();
    assert_eq!(server.await.unwrap().len(), 2);
}

#[tokio::test]
async fn direct_file_reuses_the_response_without_splicing_hls_bytes() {
    check_replacement(true, true, true).await;
    check_replacement(true, false, true).await;
}
