#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::Command;

struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("CLI test directory cleanup failed: {error}");
        }
    }
}

#[tokio::test]
async fn local_add_uses_absolute_destination_without_a_working_directory() {
    let root = TestDir(std::env::temp_dir().join(format!(
        "fluxdown-cli-no-cwd-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
    )));
    let cwd = root.0.join("cwd");
    let destination = root.0.join("destination");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir(&destination).unwrap();
    std::fs::write(destination.join("untracked.bin"), b"abc").unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let mut socket = BufReader::new(socket);
            let mut line = String::new();
            if socket.read_line(&mut line).await.unwrap() == 0 {
                continue;
            }
            let head = line.starts_with("HEAD ");
            loop {
                line.clear();
                if socket.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            if let Err(error) = socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\n")
                .await
            {
                eprintln!("CLI fixture response headers could not be sent: {error}");
                continue;
            }
            if !head && let Err(error) = socket.write_all(b"abc").await {
                eprintln!("CLI fixture response body could not be sent: {error}");
            }
        }
    });

    // Remove only the child's cwd and then start the real CLI in that process.
    let output = tokio::time::timeout(
        Duration::from_secs(10),
        Command::new("/bin/sh")
            .current_dir(&cwd)
            .kill_on_drop(true)
            .env("FLUXDOWN_DATA_DIR", root.0.join("data"))
            .env("NO_PROXY", "127.0.0.1")
            .env("no_proxy", "127.0.0.1")
            .args(["-c", r#"rmdir "$1" || exit; shift; exec "$@""#, "sh"])
            .arg(&cwd)
            .arg(env!("CARGO_BIN_EXE_fluxdown"))
            .args(["add", "--local", "-d"])
            .arg(&destination)
            .args([
                "-o",
                "download.bin",
                "-s",
                "1",
                "--checksum",
                "sha256=ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
                &format!("http://{address}/download.bin"),
            ])
            .output(),
    )
    .await
    .expect("CLI timed out")
    .expect("could not start CLI");
    server.abort();

    assert!(
        output.status.success(),
        "{}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read(destination.join("download.bin")).unwrap(),
        b"abc"
    );
}
