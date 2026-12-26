use std::sync::atomic::Ordering;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

use super::{FiletrackTestDir, sched_manager};
use crate::db::Db;
use crate::download_manager::{DownloadManager, NewTaskSpec};
use crate::file_exists::FileExistsBehavior;

const MEDIA: &str = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:1\n\
    #EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:1,\nclip\n#EXT-X-ENDLIST\n";
const TITLE: &str = "Content-Disposition: attachment; filename=\"Chapter 12.m3u8\"\r\n";

async fn serve(listener: TcpListener, mut stop: tokio::sync::oneshot::Receiver<()>) -> Vec<String> {
    let mut requests = Vec::new();
    loop {
        let socket = tokio::select! {
            socket = listener.accept() => socket.unwrap().0,
            _ = &mut stop => return requests,
        };
        let mut socket = BufReader::new(socket);
        let mut request = String::new();
        socket.read_line(&mut request).await.unwrap();
        let path = request.split_whitespace().nth(1).unwrap();
        loop {
            let mut header = String::new();
            if socket.read_line(&mut header).await.unwrap() == 0 || header == "\r\n" {
                break;
            }
        }
        let mut status = "200 OK";
        let (headers, body) = match path {
            "/redirect.m3u8" => {
                status = "302 Found";
                ("Location: /Final.m3u8\r\n", "")
            }
            "/Final.m3u8" => ("", MEDIA),
            "/hidden.m3u8" | "/hidden-collision.m3u8" => (
                "Content-Disposition: attachment; filename=.concert\r\n",
                MEDIA,
            ),
            "/master.m3u8" => (
                TITLE,
                "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1000\nchild.m3u8\n",
            ),
            "/child.m3u8" => (
                "Content-Disposition: attachment; filename=child.m3u8\r\n",
                MEDIA,
            ),
            "/init.mp4" => ("", "init"),
            "/clip" => ("", "video"),
            p if p.starts_with("/query.m3u8?") => ("", MEDIA),
            _ => (TITLE, MEDIA),
        };
        let response = format!(
            "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            if request.starts_with("HEAD ") {
                ""
            } else {
                body
            }
        );
        requests.push(request.trim().to_string());
        socket
            .get_mut()
            .write_all(response.as_bytes())
            .await
            .unwrap();
    }
}

async fn finish_download(manager: &mut DownloadManager, id: &str) {
    let mut done_rx = manager.take_done_rx().unwrap();
    loop {
        let done = tokio::time::timeout(Duration::from_secs(15), done_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let last = done.task_id == id;
        manager.on_task_done(done).await;
        if last {
            break;
        }
    }
}

fn assert_single_get(requests: &[String], path: &str) {
    assert!(
        !requests.iter().any(|line| line.starts_with("HEAD ")),
        "{requests:?}"
    );
    let root = format!("GET {path} HTTP/1.1");
    assert_eq!(
        requests.iter().filter(|line| **line == root).count(),
        1,
        "{requests:?}"
    );
}

#[derive(Clone, Copy, PartialEq)]
enum Start {
    Immediate,
    Paused,
    RenamedWhilePaused,
    Queued,
}

async fn check_download(path: &str, name: &str, start: Start, expected: &str) {
    let dir = FiletrackTestDir::new("hls_name");
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let mut manager = sched_manager(&db, 1);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(serve(listener, stopped));
    let save_dir = dir.0.to_string_lossy().into_owned();
    let old = dir.0.join("index.mp4");
    std::fs::write(&old, b"earlier episode").unwrap();
    if path == "/collision.m3u8" {
        std::fs::write(dir.0.join("Chapter 12.mp4"), b"first copy").unwrap();
    } else if path == "/hidden-collision.m3u8" {
        std::fs::write(dir.0.join(".concert.mp4"), b"first copy").unwrap();
    } else if path == "/hidden-partial.m3u8" {
        std::fs::write(dir.0.join(".ts.ts.fdownloading"), b"paused").unwrap();
    } else {
        manager.set_file_exists_behavior(FileExistsBehavior::Overwrite);
    }
    if start == Start::Queued {
        // The first worker retains its slot until on_task_done.
        manager
            .create_task(NewTaskSpec {
                url: format!("{base}/first.m3u8"),
                file_name: "first.mp4".into(),
                save_dir: save_dir.clone(),
                ..Default::default()
            })
            .await
            .unwrap();
    }
    let id = manager
        .create_task(NewTaskSpec {
            url: format!("{base}{path}"),
            hls_hint: path.starts_with("/signed"),
            file_name: name.to_string(),
            save_dir,
            start_paused: matches!(start, Start::Paused | Start::RenamedWhilePaused),
            unattended_selection: true,
            ..Default::default()
        })
        .await
        .unwrap();
    if start != Start::Immediate {
        assert_eq!(manager.probes_outstanding.load(Ordering::Relaxed), 0);
        let row = db.load_task_by_id(&id).await.unwrap().unwrap();
        assert!(!row.file_name.is_empty());
        assert_eq!(row.total_bytes, 0);
    }
    if start == Start::RenamedWhilePaused {
        manager.rename_task(&id, "My chapter.mp4").await.unwrap();
    }
    if matches!(start, Start::Paused | Start::RenamedWhilePaused) {
        drop(manager);
        manager = sched_manager(&db, 1);
        manager.resume_task(&id).await;
    }
    finish_download(&mut manager, &id).await;
    stop.send(()).unwrap();
    let requests = server.await.unwrap();
    assert_single_get(&requests, path);
    let row = db.load_task_by_id(&id).await.unwrap().unwrap();
    assert_eq!(row.status, 3, "{}", row.error_message);
    assert_eq!(row.file_name, expected);
    assert_eq!(std::fs::read(dir.0.join(expected)).unwrap(), b"initvideo");
    assert_eq!(std::fs::read(old).unwrap(), b"earlier episode");
    if path == "/collision.m3u8" {
        assert_eq!(
            std::fs::read(dir.0.join("Chapter 12.mp4")).unwrap(),
            b"first copy"
        );
    }
    if path == "/hidden-collision.m3u8" {
        assert_eq!(
            std::fs::read(dir.0.join(".concert.mp4")).unwrap(),
            b"first copy"
        );
    } else if path == "/hidden-partial.m3u8" {
        assert_eq!(
            std::fs::read(dir.0.join(".ts.ts.fdownloading")).unwrap(),
            b"paused"
        );
    }
    assert_eq!(row.total_bytes, 9);
}

#[tokio::test]
async fn root_get_names_direct_queued_and_paused_tasks_without_a_probe() {
    for start in [Start::Immediate, Start::Queued, Start::Paused] {
        check_download("/index.m3u8", "", start, "Chapter 12.mp4").await;
        check_download("/signed?token=a%2Fb", "", start, "Chapter 12.mp4").await;
    }
}

#[tokio::test]
async fn hidden_manifest_keeps_its_stem_through_remux_and_dedup() {
    assert_eq!(
        crate::hls_downloader::force_ts_extension(".concert"),
        ".concert.ts"
    );
    let device = format!("CON.{}.ts", "a".repeat(193));
    assert_eq!(
        crate::hls_downloader::force_ts_extension(&device),
        format!("_CON.{}.ts", "a".repeat(192))
    );
    check_download(
        "/hidden-partial.m3u8",
        "\u{200b}.ts",
        Start::Immediate,
        ".ts (1).mp4",
    )
    .await;
    check_download("/hidden.m3u8", "", Start::Immediate, ".concert.mp4").await;
    check_download(
        "/hidden-collision.m3u8",
        "",
        Start::Immediate,
        ".concert (1).mp4",
    )
    .await;
}

#[tokio::test]
async fn renamed_hls_resume_keeps_the_bound_partial() {
    let dir = FiletrackTestDir::new("hls_dotfile_resume");
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let mut manager = sched_manager(&db, 1);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/hidden.m3u8", listener.local_addr().unwrap());
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(serve(listener, stopped));
    let id = manager
        .create_task(NewTaskSpec {
            url,
            file_name: "clip.ts".into(),
            save_dir: dir.0.to_string_lossy().into_owned(),
            start_paused: true,
            ..Default::default()
        })
        .await
        .unwrap();
    db.update_task_progress(&id, 9).await.unwrap();
    db.set_config(&format!("hls_resume_{id}"), "1:9:0")
        .await
        .unwrap();
    std::fs::write(dir.0.join("clip.ts.fdownloading"), b"initprior").unwrap();
    manager.rename_task(&id, ".concert").await.unwrap();
    let other = dir.0.join(".concert.ts.fdownloading");
    std::fs::write(&other, b"foreign").unwrap();
    manager.resume_task(&id).await;
    finish_download(&mut manager, &id).await;
    stop.send(()).unwrap();
    let requests = server.await.unwrap();
    assert_single_get(&requests, "/hidden.m3u8");
    let task = db.load_task_by_id(&id).await.unwrap().unwrap();
    assert_eq!(task.status, 3, "{}", task.error_message);
    assert_eq!(std::fs::read(other).unwrap(), b"foreign");
    assert_eq!(
        std::fs::read(dir.0.join(task.file_name)).unwrap(),
        b"initprior"
    );
}

#[tokio::test]
async fn root_name_respects_user_edits_and_existing_outputs() {
    check_download(
        "/index.m3u8",
        "",
        Start::RenamedWhilePaused,
        "My chapter.mp4",
    )
    .await;
    check_download(
        "/collision.m3u8",
        "",
        Start::Immediate,
        "Chapter 12 (1).mp4",
    )
    .await;
}

#[tokio::test]
async fn explicit_title_and_root_name_survive_variant_selection() {
    check_download(
        "/master.m3u8",
        "My video 1080p.mp4",
        Start::Immediate,
        "My video 1080p.mp4",
    )
    .await;
    check_download("/master.m3u8", "", Start::Immediate, "Chapter 12.mp4").await;
}

#[tokio::test]
async fn root_get_respects_redirects_and_signed_query_names() {
    check_download("/redirect.m3u8", "", Start::Immediate, "Final.mp4").await;
    check_download(
        "/query.m3u8?response-content-disposition=attachment%3B%20filename%3DFilm.m3u8",
        "",
        Start::Paused,
        "Film.mp4",
    )
    .await;
    check_download(
        "/index.m3u8?rscd=attachment%3B%20filename%3DFilm.m3u8",
        "",
        Start::Queued,
        "Chapter 12.mp4",
    )
    .await;
}
