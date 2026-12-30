use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

use super::{FiletrackTestDir, sched_manager};
use crate::db::Db;
use crate::download_manager::{DownloadManager, NewTaskSpec};

type Seen = Arc<Mutex<Vec<(String, String)>>>;

/// 清单第一次请求时下发 `once=1` 并删除 `login`，此后所有请求都要带 `once=1`；`/held` 永不应答，让任务停在中途。
async fn serve(listener: TcpListener, seen: Seen) {
    let mut given = false;
    let mut held = Vec::new();
    loop {
        let Ok((socket, _)) = listener.accept().await else {
            return;
        };
        let mut socket = BufReader::new(socket);
        let mut request = String::new();
        socket.read_line(&mut request).await.unwrap();
        let path = request.split_whitespace().nth(1).unwrap().to_owned();
        let mut cookie = String::new();
        loop {
            let mut header = String::new();
            if socket.read_line(&mut header).await.unwrap() == 0 || header == "\r\n" {
                break;
            }
            if let Some((name, value)) = header.split_once(':')
                && name.eq_ignore_ascii_case("cookie")
            {
                cookie = value.trim().to_owned();
            }
        }
        let resumed = seen.lock().unwrap().iter().any(|(path, _)| path == "/held");
        seen.lock().unwrap().push((path.clone(), cookie.clone()));
        if path == "/held" && !resumed {
            held.push(socket);
            continue;
        }
        let first = path == "/index.m3u8" && !given;
        given |= first;
        let (status, headers, body) = if !first && !cookie.contains("once=1") {
            ("403 Forbidden", "", "")
        } else if path == "/index.m3u8" {
            (
                "200 OK",
                if first {
                    "Set-Cookie: once=1; Path=/\r\nSet-Cookie: login=; Max-Age=0; Path=/\r\n"
                } else {
                    ""
                },
                "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\nheld\n#EXT-X-ENDLIST\n",
            )
        } else {
            ("200 OK", "", "video")
        };
        let response = format!(
            "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        // 对端可能已因暂停断开。
        if socket
            .get_mut()
            .write_all(response.as_bytes())
            .await
            .is_err()
        {
            continue;
        }
    }
}

async fn wait_for(seen: &Seen, path: &str, count: usize) {
    tokio::time::timeout(Duration::from_secs(15), async {
        while seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(seen, _)| seen == path)
            .count()
            < count
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

async fn start_and_pause(dir: &FiletrackTestDir, db: &Db) -> (DownloadManager, String, Seen) {
    let mut manager = sched_manager(db, 1);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/index.m3u8", listener.local_addr().unwrap());
    let seen = Seen::default();
    tokio::spawn(serve(listener, seen.clone()));
    let id = manager
        .create_task(NewTaskSpec {
            url,
            file_name: "clip.ts".into(),
            save_dir: dir.0.to_string_lossy().into_owned(),
            cookies: "login=a".into(),
            unattended_selection: true,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&seen, "/held", 1).await;
    manager.pause_task(&id).await;
    (manager, id, seen)
}

#[tokio::test]
async fn paused_hls_keeps_a_cookie_the_server_sends_only_once() {
    let dir = FiletrackTestDir::new("hls_session_resume");
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let (mut manager, id, seen) = start_and_pause(&dir, &db).await;
    let mut done_rx = manager.take_done_rx().unwrap();

    manager.resume_task(&id).await;
    let row = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let done = done_rx.recv().await.unwrap();
            manager.on_task_done(done).await;
            let row = db.load_task_by_id(&id).await.unwrap().unwrap();
            if matches!(row.status, 3 | 4) {
                break row;
            }
        }
    })
    .await
    .unwrap();

    assert_eq!(row.status, 3, "{} {seen:?}", row.error_message);
    assert!(!manager.hls_sessions.contains_key(&id));
}

async fn resumed_playlist_cookie(manager: &mut DownloadManager, id: &str, seen: &Seen) -> String {
    let mut done_rx = manager.take_done_rx().unwrap();
    manager.resume_task(id).await;
    let requested = wait_for(seen, "/index.m3u8", 2);
    tokio::pin!(requested);
    loop {
        tokio::select! {
            () = &mut requested => break,
            Some(done) = done_rx.recv() => manager.on_task_done(done).await,
        }
    }
    let seen = seen.lock().unwrap();
    let (_, cookie) = seen
        .iter()
        .rfind(|(path, _)| path == "/index.m3u8")
        .unwrap();
    cookie.clone()
}

#[tokio::test]
async fn resumed_hls_resends_the_login_cookie_the_server_deleted() {
    let dir = FiletrackTestDir::new("hls_session_deleted");
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let (mut manager, id, seen) = start_and_pause(&dir, &db).await;
    // 删除在当次运行内生效。
    let held = seen.lock().unwrap().last().unwrap().clone();
    assert_eq!(held, ("/held".to_owned(), "once=1".to_owned()));

    let cookie = resumed_playlist_cookie(&mut manager, &id, &seen).await;
    assert_eq!(cookie, "login=a; once=1");
}

#[tokio::test]
async fn hls_session_is_dropped_when_the_captured_cookie_changes() {
    let dir = FiletrackTestDir::new("hls_session_changed");
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let (mut manager, id, seen) = start_and_pause(&dir, &db).await;

    sqlx::query("UPDATE tasks SET cookies = $1 WHERE id = $2")
        .bind("login=b")
        .bind(&id)
        .execute(db.pool())
        .await
        .unwrap();
    let cookie = resumed_playlist_cookie(&mut manager, &id, &seen).await;
    assert_eq!(cookie, "login=b");
}
