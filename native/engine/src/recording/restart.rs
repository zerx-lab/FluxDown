//! A real process boundary: no Drop, pool close or cooperative cancellation.
use super::{Control, store::Track};
use crate::db::Db;
use std::path::Path;

const CHILD_DIR: &str = "FLUXDOWN_TEST_RECORDING_CHILD_DIR";
const INTERRUPTED: i32 = 87;

async fn open(
    db: &Db,
    dir: &Path,
    resume: bool,
) -> Result<Track, crate::downloader::DownloadError> {
    Track::open(
        db,
        &Control::new("restart"),
        &dir.join("live.ts.fdownloading"),
        "hls_resume_restart",
        resume,
        "hls:video",
    )
    .await
}

#[tokio::test]
async fn restart_preserves_committed_prefix() -> Result<(), Box<dyn std::error::Error>> {
    if let Some(path) = std::env::var_os(CHILD_DIR) {
        let dir = Path::new(&path);
        let db = Db::open(dir).await?;
        let mut track = open(&db, dir, false).await?;
        track.append(11, b"init", b"first").await?;
        std::process::exit(INTERRUPTED);
    }

    let dir = super::fixtures::Directory::new()?;
    #[cfg(windows)]
    if super::fixtures::barrier_denied(&dir.0).await {
        return Ok(());
    }
    exercise(&dir.0).await
}

async fn exercise(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let db = Db::open(dir).await?;
    db.insert_task(
        "restart",
        "https://example.org/live.m3u8",
        "live.ts",
        &dir.to_string_lossy(),
        0,
        0,
        "",
        "",
        "",
        0,
    )
    .await?;
    db.close().await;
    let mut child = tokio::process::Command::new(std::env::current_exe()?);
    crate::proc::no_console_window(&mut child);
    child
        .args([
            "--exact",
            "recording::restart::restart_preserves_committed_prefix",
        ])
        .env(CHILD_DIR, dir)
        .kill_on_drop(true);
    let mut process = child.spawn()?;
    let status =
        match tokio::time::timeout(std::time::Duration::from_secs(30), process.wait()).await {
            Ok(status) => status?,
            Err(timeout) => {
                process.kill().await?;
                return Err(timeout.into());
            }
        };
    if status.code() != Some(INTERRUPTED) {
        return Err(format!("recording child did not reach the durable commit: {status}").into());
    }
    for attempt in 0..2 {
        let db = Db::open(dir).await?;
        let mut track = open(&db, dir, true).await?;
        assert_eq!(
            (track.units(), track.bytes(), track.next()),
            (1, 9, Some(11))
        );
        assert!(track.append(11, b"", b"duplicate").await.is_err());
        if attempt == 1 {
            track.append(12, b"", b"second").await?;
        }
        drop(track);
        db.close().await;
    }
    assert_eq!(
        tokio::fs::read(dir.join("live.ts.fdownloading")).await?,
        b"initfirstsecond"
    );
    Ok(())
}
