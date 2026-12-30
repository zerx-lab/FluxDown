use std::path::PathBuf;

use futures_util::FutureExt as _;

pub(crate) struct Directory(pub(crate) PathBuf);

impl Directory {
    pub(crate) fn new() -> std::io::Result<Self> {
        let path = std::env::temp_dir().join(format!("recording-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            assert!(
                std::thread::panicking(),
                "recording test cleanup failed: {error}"
            );
            eprintln!("recording test cleanup failed: {error}");
        }
    }
}

#[cfg(unix)]
pub(crate) fn birthtime(
    metadata: &std::fs::Metadata,
) -> std::io::Result<Option<std::time::SystemTime>> {
    match metadata.created() {
        Ok(time) => Ok(Some(time)),
        Err(error) if error.kind() == std::io::ErrorKind::Unsupported => Ok(None),
        Err(error) => Err(error),
    }
}

// Some filesystems coalesce several chmod calls into one timestamp tick. Observe
// the change itself rather than guessing the clock resolution with a sleep.
#[cfg(unix)]
pub(crate) fn change_ctime(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    use std::time::{Duration, Instant};

    let file = std::fs::File::open(path)?;
    let before = file.metadata()?;
    let start = Instant::now();
    loop {
        file.set_permissions(std::fs::Permissions::from_mode(before.mode() ^ 0o100))?;
        file.set_permissions(before.permissions())?;
        let after = file.metadata()?;
        if (before.ctime(), before.ctime_nsec()) != (after.ctime(), after.ctime_nsec()) {
            assert_eq!(after.mode(), before.mode());
            assert_eq!((after.dev(), after.ino()), (before.dev(), before.ino()));
            assert_eq!(after.len(), before.len());
            assert_eq!(after.modified()?, before.modified()?);
            assert_eq!(birthtime(&after)?, birthtime(&before)?);
            assert_eq!(after.nlink(), 1);
            return Ok(());
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "ctime never changed"
        );
    }
}

// A failed assertion must not strand a journal or watermark in PG_TEST_URL.
// Only the UUID generated here is interpolated into SQL, never the supplied URL.
pub(crate) async fn with_pg<T>(test: impl AsyncFnOnce(String) -> T) -> T {
    let mut url = url::Url::parse(&std::env::var("PG_TEST_URL").expect("set PG_TEST_URL")).unwrap();
    let admin = sqlx::PgPool::connect(url.as_str()).await.unwrap();
    let name = format!("recording_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&admin)
        .await
        .unwrap();
    url.set_path(&name);
    let result = std::panic::AssertUnwindSafe(async { test(url.into()).await })
        .catch_unwind()
        .await;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE {name} WITH (FORCE)"
    )))
    .execute(&admin)
    .await
    .unwrap();
    admin.close().await;
    result.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

// A non-elevated Windows process cannot open a writable volume handle. Verify
// the real refusal path on that volume rather than reporting a successful write.
#[cfg(windows)]
pub(crate) async fn barrier_denied(dir: &std::path::Path) -> bool {
    use super::{Control, store::Track};
    use crate::{db::Db, error::DownloadError};
    match crate::bt_durability::WindowsVolumeBarrier::open(dir) {
        Ok(_) => return false,
        Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied),
    }
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let path = dir.join("refused.ts.fdownloading");
    super::store::insert_test_task(&db, "refused", &path).await;
    let key = "hls_resume_refused";
    let opened = Track::open(
        &db,
        &Control::new("refused"),
        &path,
        key,
        false,
        "hls:video",
    )
    .await;
    assert!(
        matches!(opened, Err(DownloadError::Io(e)) if e.kind() == std::io::ErrorKind::PermissionDenied)
    );
    assert!(db.get_config(key).await.unwrap().is_none());
    assert!(db.recording_journal("refused").await.unwrap().is_none());
    assert!(!path.try_exists().unwrap());
    db.close().await;
    eprintln!("verified recording refusal: volume write permission denied; recovery not exercised");
    true
}
