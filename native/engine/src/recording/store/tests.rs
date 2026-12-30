use super::*;

const TASK: &str = "record";
const KEY: &str = "hls_resume_record";
const ID: &str = "video|640x360|/path:with|pipes";

pub(crate) async fn insert_test_task(db: &Db, task_id: &str, path: &Path) {
    db.insert_task(
        task_id,
        "https://example.invalid/live",
        crate::path_guard::file_name(path)
            .unwrap()
            .strip_suffix(TEMP_EXT)
            .unwrap(),
        path.parent().unwrap().to_str().unwrap(),
        1,
        0,
        "",
        "",
        "",
        0,
    )
    .await
    .unwrap();
}

/// The checkpoint a build or kernel without birthtime support would have written.
#[cfg(unix)]
pub(crate) fn without_birthtime(raw: &str) -> String {
    let (pos, mut proof, identity) = parse(raw).unwrap();
    proof.created = None;
    encode(pos, &proof, identity).unwrap()
}

struct Fixture {
    db: Db,
    control: Control,
    path: PathBuf,
}

impl Fixture {
    async fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("recording-{}", uuid::Uuid::new_v4()));
        let db = Db::connect("sqlite::memory:").await.unwrap();
        let fixture = Self {
            db,
            control: Control::new(TASK),
            path: dir.join(format!("live.ts{TEMP_EXT}")),
        };
        std::fs::create_dir(dir).unwrap();
        insert_test_task(&fixture.db, TASK, &fixture.path).await;
        fixture
    }

    async fn open(&self, resume: bool) -> Result<Track, DownloadError> {
        Track::open(&self.db, &self.control, &self.path, KEY, resume, ID).await
    }

    async fn checkpoint(&self) -> String {
        self.db.get_config(KEY).await.unwrap().unwrap()
    }

    async fn record(&self) {
        self.open(false)
            .await
            .unwrap()
            .append(42, b"init", b"one")
            .await
            .unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(dir) = self.path.parent()
            && let Err(error) = std::fs::remove_dir_all(dir)
            && error.kind() != io::ErrorKind::NotFound
        {
            eprintln!("remove recording fixture {}: {error}", dir.display());
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn remount_requires_birthtime_exact_length_and_prefix() {
    let f = Fixture::new().await;
    f.record().await;
    let raw = f.checkpoint().await;
    let (pos, mut proof, identity) = parse(&raw).unwrap();
    let actual = proof.version.clone();
    let Version::Unix { device, .. } = &mut proof.version else {
        unreachable!()
    };
    *device ^= 1;
    let changed = encode(pos, &proof, identity).unwrap();
    f.db.set_config(KEY, &changed).await.unwrap();
    if proof.created.is_none() {
        // No birthtime on this volume: covered by the renumbering tests below.
        return;
    }
    let refreshed = verify_source(TASK, KEY, changed.clone(), &f.path, &actual)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        committed_version(TASK, KEY, refreshed.values().1),
        Some(actual.clone())
    );
    drop(refreshed);
    drop(f.open(true).await.unwrap());
    assert_eq!(
        committed_version(TASK, KEY, &f.checkpoint().await),
        Some(actual)
    );
    f.db.set_config(KEY, &changed).await.unwrap();
    std::fs::write(&f.path, b"wrong!!").unwrap();
    assert!(f.open(true).await.is_err());
    std::fs::write(&f.path, b"initoneextra").unwrap();
    assert!(f.open(true).await.is_err());
    std::fs::write(&f.path, b"initone").unwrap();
    proof.created = None;
    f.db.set_config(KEY, &encode(pos, &proof, identity).unwrap())
        .await
        .unwrap();
    assert!(f.open(true).await.is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn without_birthtime_attribute_changes_and_a_remount_are_checked_by_content() {
    let f = Fixture::new().await;
    f.record().await;
    let _hidden = crate::file_hash::hidden_birthtime::hide(&f.path).unwrap();
    let raw = without_birthtime(&f.checkpoint().await);
    f.db.set_config(KEY, &raw).await.unwrap();
    crate::recording::fixtures::change_ctime(&f.path).unwrap();
    let current = Version::capture(&f.path).await.unwrap().unwrap();
    let refreshed = verify_source(TASK, KEY, raw.clone(), &f.path, &current)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(refreshed.version(), &current);
    drop(refreshed);
    drop(f.open(true).await.unwrap());

    let raw = f.checkpoint().await;
    let (pos, mut proof, identity) = parse(&raw).unwrap();
    let Version::Unix { device, .. } = &mut proof.version else {
        unreachable!()
    };
    *device ^= 1;
    let moved = encode(pos, &proof, identity).unwrap();
    f.db.set_config(KEY, &moved).await.unwrap();
    let refreshed = verify_source(TASK, KEY, moved, &f.path, &current)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(refreshed.version(), &current);
    drop(refreshed);
    drop(f.open(true).await.unwrap());
    assert_eq!(std::fs::read(&f.path).unwrap(), b"initone");
}

/// The same checkpoint after a remount that renumbered the device and the file.
#[cfg(unix)]
pub(crate) fn renumbered(raw: &str) -> String {
    let (pos, mut proof, identity) = parse(raw).unwrap();
    let Version::Unix { device, inode, .. } = &mut proof.version else {
        unreachable!()
    };
    *device ^= 1;
    *inode ^= 1;
    encode(pos, &proof, identity).unwrap()
}

#[cfg(unix)]
#[tokio::test]
async fn first_write_may_renumber_the_open_file() -> Result<(), DownloadError> {
    let f = Fixture::new().await;
    let mut track = f.open(false).await?;
    // What append does, with the inode of the empty file replaced in between.
    track.check_file().await?;
    track.pending = true;
    track.file.write_all(b"one").await?;
    track.file.flush().await?;
    crate::output::flush_data(&track.file).await?;
    track.hash.update(b"one");
    let Version::Unix { inode, .. } = &mut track.version else {
        unreachable!()
    };
    *inode ^= 1;
    let pos = Position {
        units: 1,
        bytes: 3,
        next: 1,
    };
    // Another file at the same path is still refused, even with equal bytes.
    let original = f.path.with_extension("original");
    std::fs::rename(&f.path, &original)?;
    std::fs::write(&f.path, b"one")?;
    assert!(track.commit(pos).await.is_err());
    std::fs::rename(&original, &f.path)?;
    track.commit(pos).await?;
    track.append(2, b"", b"two").await?;
    drop(track);
    assert_eq!(f.open(true).await?.bytes(), 6);
    assert_eq!(std::fs::read(&f.path)?, b"onetwo");
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn renumbered_track_resumes_and_seals_only_with_matching_content() -> Result<(), DownloadError>
{
    let f = Fixture::new().await;
    f.record().await;
    let raw = renumbered(&f.checkpoint().await);
    let seal = async || {
        let current = Version::capture(&f.path).await?.ok_or_else(conflict)?;
        verify_source(TASK, KEY, raw.clone(), &f.path, &current)
            .await
            .map(|refresh| refresh.map(|refresh| refresh.version().clone()))
    };
    f.db.set_config(KEY, &raw).await?;
    assert!(seal().await.is_err(), "stable numbers must still match");
    assert!(f.open(true).await.is_err());

    let _hidden = crate::file_hash::hidden_birthtime::hide(&f.path)?;
    for bytes in [b"initBAD".as_slice(), b"short"] {
        std::fs::write(&f.path, bytes)?;
        assert!(seal().await.is_err());
        assert!(f.open(true).await.is_err());
        assert_eq!(std::fs::read(&f.path)?, bytes);
    }
    std::fs::write(&f.path, b"initonetail")?;
    assert!(seal().await.is_err(), "sealing never drops a tail");
    std::fs::write(&f.path, b"initone")?;
    let alias = f.path.with_extension("alias");
    std::fs::hard_link(&f.path, &alias)?;
    assert!(seal().await.is_err());
    assert!(f.open(true).await.is_err());
    std::fs::remove_file(alias)?;
    assert_eq!(seal().await?, Version::capture(&f.path).await?);

    std::fs::write(&f.path, b"initonetail")?;
    let mut track = f.open(true).await?;
    track.append(43, b"", b"two").await?;
    drop(track);
    assert_eq!(std::fs::read(&f.path)?, b"initonetwo");
    assert_eq!(
        committed_version(TASK, KEY, &f.checkpoint().await),
        Version::capture(&f.path).await?
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn removal_reads_content_only_where_a_remount_changes_the_numbers()
-> Result<(), DownloadError> {
    let f = Fixture::new().await;
    f.record().await;
    let raw = f.checkpoint().await;
    let soon = Some(Instant::now() + std::time::Duration::from_secs(60));
    let same = committed_proof(TASK, KEY, &raw).ok_or_else(conflict)?;
    assert!(same.allows_removal(&f.path, None).await?);

    let mut remounted = same.clone();
    let Version::Unix { device, .. } = &mut remounted.version else {
        unreachable!()
    };
    *device ^= 1;
    if same.created.is_some() {
        assert!(remounted.allows_removal(&f.path, soon).await?);
        assert!(!remounted.allows_removal(&f.path, None).await?);
    }
    let mut moved = same.clone();
    moved.version = parse(&renumbered(&raw)).ok_or_else(conflict)?.1.version;
    assert!(
        !moved.allows_removal(&f.path, soon).await?,
        "stable numbers must still match"
    );

    let _hidden = crate::file_hash::hidden_birthtime::hide(&f.path)?;
    assert!(moved.allows_removal(&f.path, soon).await?);
    assert!(!moved.allows_removal(&f.path, None).await?);
    let unconfirmed = |result| matches!(result, Err(DownloadError::RecordingUnconfirmed(_)));
    assert!(unconfirmed(
        moved.allows_removal(&f.path, Some(Instant::now())).await
    ));
    // Resuming would cut off an unfinished segment; removal may take it too.
    std::fs::write(&f.path, b"initonetail")?;
    assert!(moved.allows_removal(&f.path, soon).await?);
    for bytes in [b"initBAD".as_slice(), b"short"] {
        std::fs::write(&f.path, bytes)?;
        assert!(unconfirmed(moved.allows_removal(&f.path, soon).await));
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn renumbered_empty_checkpoint_never_adopts_existing_bytes() -> Result<(), DownloadError> {
    let f = Fixture::new().await;
    f.open(false).await?.skip(39).await?;
    let raw = renumbered(&f.checkpoint().await);
    f.db.set_config(KEY, &raw).await?;
    let _hidden = crate::file_hash::hidden_birthtime::hide(&f.path)?;
    std::fs::write(&f.path, b"foreign")?;
    assert!(f.open(true).await.is_err());
    assert_eq!(std::fs::read(&f.path)?, b"foreign");
    std::fs::write(&f.path, b"")?;
    assert_eq!(f.open(true).await?.next(), Some(39));
    Ok(())
}

#[tokio::test]
async fn resume_keeps_independent_cursor_and_committed_media() {
    let f = Fixture::new().await;
    let mut track = f.open(false).await.unwrap();
    assert!(
        f.open(true).await.is_err(),
        "reentrant lease must not grant a second writer"
    );
    assert!(track.append(38, b"init", b"").await.is_err());
    track.skip(39).await.unwrap();
    drop(track);
    let mut track = f.open(true).await.unwrap();
    assert_eq!(
        (track.units(), track.bytes(), track.next()),
        (0, 0, Some(39))
    );
    track.append(42, b"init", b"one").await.unwrap();
    track.skip(45).await.unwrap();
    assert!(track.append(45, b"", b"repeat").await.is_err());
    assert!(track.skip(44).await.is_err());
    drop(track);
    let raw = f.checkpoint().await;
    assert_eq!(identity(&raw), Some(ID));
    assert_eq!(committed_version(TASK, KEY, &raw).unwrap().len(), 7);
    assert!(committed_version("another", KEY, &raw).is_none());
    assert!(committed_version(TASK, "hls_audio_resume_record", &raw).is_none());
    let mut track = f.open(true).await.unwrap();
    assert_eq!(
        (track.units(), track.bytes(), track.next()),
        (1, 7, Some(45))
    );
    track.append(u64::MAX, b"", b"two").await.unwrap();
    drop(track);
    assert_eq!(std::fs::read(&f.path).unwrap(), b"initonetwo");
    assert_eq!(f.open(true).await.unwrap().next(), Some(u64::MAX));
}

#[tokio::test]
async fn recording_stop_drains_one_admitted_batch_without_accepting_more()
-> Result<(), DownloadError> {
    let f = Fixture::new().await;
    let mut track = f.open(false).await?;
    let batch = track.batch()?;
    f.control.save();
    assert!(f.control.is_saving());
    assert!(f.control.seal(true).is_err());
    batch.append(7, b"header", b"tag").await?;
    assert!(track.batch().is_err());
    assert_eq!(track.bytes(), 9);
    assert_eq!(track.next(), Some(7));
    drop(track);
    assert_eq!(std::fs::read(&f.path)?, b"headertag");
    f.control.seal(true)?;
    Ok(())
}

#[tokio::test]
async fn recording_cursor_and_timeline_identity_commit_together() -> Result<(), DownloadError> {
    let f = Fixture::new().await;
    let mut track = f.open(false).await?;
    track.set_next_identity("dash:track:10".into())?;
    track.append(20, b"init", b"frame").await?;
    track.set_next_identity("dash:track:18".into())?;
    assert!(track.append(20, b"", b"overlap").await.is_err());
    drop(track);
    assert_eq!(identity(&f.checkpoint().await), Some("dash:track:10"));
    let reopened = Track::open(&f.db, &f.control, &f.path, KEY, true, "dash:track:10").await?;
    assert_eq!(reopened.next(), Some(20));
    drop(reopened);
    assert_eq!(std::fs::read(&f.path)?, b"initframe");
    Ok(())
}

#[tokio::test]
async fn stopped_generation_cannot_write_or_reopen_with_a_replacement_waiting() {
    for stop in [Control::preserve, Control::delete, Control::save] {
        let f = Fixture::new().await;
        let mut track = f.open(false).await.unwrap();
        let checkpoint = f.checkpoint().await;
        let replacement = Control::new(TASK);
        let reopen = || Track::open(&f.db, &replacement, &f.path, KEY, true, ID);
        stop(&f.control);
        assert!(reopen().await.is_err());
        assert!(matches!(
            track.append(5, b"", b"forbidden").await,
            Err(DownloadError::Cancelled)
        ));
        assert!(matches!(track.skip(5).await, Err(DownloadError::Cancelled)));
        drop(track);
        assert!(f.open(true).await.is_err());
        assert_eq!(f.checkpoint().await, checkpoint);
        assert_eq!(std::fs::metadata(&f.path).unwrap().len(), 0);
        reopen()
            .await
            .unwrap()
            .append(5, b"", b"new")
            .await
            .unwrap();
        assert_eq!(std::fs::read(&f.path).unwrap(), b"new");
    }
}

#[tokio::test]
async fn concurrent_primary_paths_share_one_task_claim() {
    let f = Fixture::new().await;
    let other = f.path.with_file_name(format!("other.ts{TEMP_EXT}"));
    let (first, second) = tokio::join!(
        biased;
        f.open(false),
        Track::open(&f.db, &f.control, &other, KEY, false, ID)
    );
    let mut track = first.unwrap();
    assert!(second.is_err());
    assert!(!other.exists());
    track.append(1, b"", b"first").await.unwrap();
    drop(track);
    assert_eq!(f.open(true).await.unwrap().bytes(), 5);
    assert_eq!(std::fs::read(&f.path).unwrap(), b"first");
}

#[tokio::test]
async fn foreign_or_unrelated_keys_cannot_register_a_partial() {
    let f = Fixture::new().await;
    for key in [
        "unrelated",
        "hls_resume_other",
        "hls_audio_resume_other",
        "hls_resume_record_",
    ] {
        assert!(
            Track::open(&f.db, &f.control, &f.path, key, false, ID)
                .await
                .is_err()
        );
        assert!(f.db.get_config(key).await.unwrap().is_none());
    }
    assert!(!f.path.exists());
    assert!(
        f.db.load_cleanup_task(TASK)
            .await
            .unwrap()
            .unwrap()
            .http_partial_name
            .is_empty()
    );
}

#[tokio::test]
async fn pending_publication_blocks_resume_before_tail_repair() {
    let f = Fixture::new().await;
    f.record().await;
    let checkpoint = f.checkpoint().await;
    std::fs::write(&f.path, b"initonetail").unwrap();
    f.db.set_config("recording_seal_record", "pending")
        .await
        .unwrap();
    assert!(f.open(true).await.is_err());
    assert_eq!(std::fs::read(&f.path).unwrap(), b"initonetail");
    assert_eq!(f.checkpoint().await, checkpoint);
}

#[test]
fn advance_preserves_exact_limits_and_rejects_overflow() {
    let pos = Position {
        units: 1,
        bytes: i64::MAX - 3,
        next: 5,
    };
    let last = advance(pos, false, u64::MAX, Some((1, 2))).unwrap();
    assert_eq!((last.units, last.bytes, last.next), (2, i64::MAX, u64::MAX));
    assert!(advance(pos, false, 6, Some((1, 3))).is_none());
    assert!(advance(pos, false, 6, Some((usize::MAX, 2))).is_none());
    let wide = advance(Position::default(), false, 1, Some((0, usize::MAX)));
    if usize::BITS == 32 {
        assert_eq!(wide.unwrap().bytes, i64::from(u32::MAX));
    } else {
        assert!(wide.is_none());
    }
    let full = Position {
        units: u64::MAX,
        ..Position::default()
    };
    assert!(advance(full, false, 6, Some((0, 1))).is_none());
    assert_eq!(advance(full, false, 6, None).unwrap().units, u64::MAX);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Cut {
    Admitted,
    Init,
    Media,
    Flushed,
    Synced,
    Committed,
}

impl Track {
    pub(super) fn interrupt_at(&self, cut: Cut) -> io::Result<()> {
        if self.interrupt == Some(cut) {
            return Err(io::Error::other("interrupted watermark"));
        }
        Ok(())
    }
}

async fn interrupted_watermarks(pg_url: Option<&str>) {
    let f = Fixture::new().await;
    #[cfg(windows)]
    if crate::recording::fixtures::barrier_denied(f.path.parent().unwrap()).await {
        return;
    }
    let sqlite = crate::db::sqlite_url(&f.path.with_extension("sqlite"));
    let url = pg_url.unwrap_or(&sqlite);
    for cut in [
        Cut::Admitted,
        Cut::Init,
        Cut::Media,
        Cut::Flushed,
        Cut::Synced,
        Cut::Committed,
    ] {
        let task = uuid::Uuid::new_v4().to_string();
        let key = format!("hls_resume_{task}");
        let path = f.path.with_file_name(format!("{task}{TEMP_EXT}"));
        let db = Db::connect(url).await.unwrap();
        insert_test_task(&db, &task, &path).await;
        {
            let control = Control::new(&task);
            let mut track = Track::open(&db, &control, &path, &key, false, ID)
                .await
                .unwrap();
            track.append(1, b"", b"one").await.unwrap();
            track.set_next_identity("next".into()).unwrap();
            track.interrupt = Some(cut);
            let err = track.append(2, b"i", b"two").await.unwrap_err();
            assert!(
                matches!(&err, DownloadError::Io(e) if e.to_string() == "interrupted watermark"),
                "{cut:?}: {err}"
            );
            assert_eq!(
                (track.units(), track.bytes(), track.next()),
                (1, 3, Some(1))
            );
            track.interrupt = None;
            assert!(track.skip(3).await.is_err());
            assert!(track.append(3, b"", b"later").await.is_err());
            // Wait for Tokio's already submitted writes before releasing the lease.
            drop(track.file.into_std().await);
        }
        db.pool().close().await;
        let committed = cut == Cut::Committed;
        let tag = if committed { "next" } else { ID };
        for round in 0..2 {
            let db = Db::connect(url).await.unwrap();
            let raw = db.get_config(&key).await.unwrap().unwrap();
            assert_eq!(identity(&raw), Some(tag), "{cut:?} round {round}");
            let control = Control::new(&task);
            let track = Track::open(&db, &control, &path, &key, true, tag)
                .await
                .unwrap();
            let expected = if committed {
                (2, 7, Some(2))
            } else {
                (1, 3, Some(1))
            };
            assert_eq!((track.units(), track.bytes(), track.next()), expected);
            drop(track);
            let bytes: &[u8] = if committed { b"oneitwo" } else { b"one" };
            assert_eq!(
                std::fs::read(&path).unwrap(),
                bytes,
                "{cut:?} round {round}"
            );
            if round == 1 {
                db.delete_config(&key).await.unwrap();
                db.delete_task(&task).await.unwrap();
            }
            db.pool().close().await;
        }
    }
}

#[tokio::test]
async fn sqlite_interrupted_watermarks_recover_twice() {
    interrupted_watermarks(None).await;
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL instance (set PG_TEST_URL)"]
async fn pg_interrupted_watermarks_recover_twice() {
    crate::recording::fixtures::with_pg(async |url| interrupted_watermarks(Some(&url)).await).await;
}

#[tokio::test]
async fn lost_skip_acknowledgement_recovers_only_the_cursor() {
    let f = Fixture::new().await;
    #[cfg(windows)]
    if crate::recording::fixtures::barrier_denied(f.path.parent().unwrap()).await {
        return;
    }
    f.record().await;
    let mut track = f.open(true).await.unwrap();
    track.interrupt = Some(Cut::Committed);
    assert!(matches!(track.skip(44).await, Err(DownloadError::Io(_))));
    assert_eq!(track.next(), Some(42));
    track.interrupt = None;
    assert!(track.append(45, b"", b"late").await.is_err());
    drop(track);
    for _ in 0..2 {
        let mut track = f.open(true).await.unwrap();
        assert_eq!(
            (track.units(), track.bytes(), track.next()),
            (1, 7, Some(44))
        );
        assert!(track.append(44, b"", b"repeat").await.is_err());
    }
    assert_eq!(std::fs::read(&f.path).unwrap(), b"initone");
}

#[tokio::test]
async fn database_failure_leaves_only_a_recoverable_unconfirmed_tail() {
    let f = Fixture::new().await;
    f.record().await;
    let mut track = f.open(true).await.unwrap();
    let checkpoint = f.checkpoint().await;
    sqlx::query(
        "CREATE TRIGGER reject_watermark BEFORE UPDATE ON config
         BEGIN SELECT RAISE(ABORT, 'checkpoint failure'); END",
    )
    .execute(f.db.pool())
    .await
    .unwrap();
    assert!(matches!(
        track.append(43, b"", b"uncommitted").await,
        Err(DownloadError::Db(_))
    ));
    assert_eq!(
        (track.units(), track.bytes(), track.next()),
        (1, 7, Some(42))
    );
    assert_eq!(f.checkpoint().await, checkpoint);
    sqlx::query("DROP TRIGGER reject_watermark")
        .execute(f.db.pool())
        .await
        .unwrap();
    assert!(track.skip(44).await.is_err());
    drop(track);
    assert_eq!(std::fs::read(&f.path).unwrap(), b"initoneuncommitted");
    assert!(
        Track::open(&f.db, &f.control, &f.path, KEY, true, "other")
            .await
            .is_err()
    );
    assert!(f.open(false).await.is_err());
    assert_eq!(std::fs::read(&f.path).unwrap(), b"initoneuncommitted");
    let mut track = f.open(true).await.unwrap();
    track.append(43, b"", b"two").await.unwrap();
    drop(track);
    assert_eq!(std::fs::read(&f.path).unwrap(), b"initonetwo");
    assert_eq!(f.open(true).await.unwrap().units(), 2);
}

#[tokio::test]
async fn changed_prefix_short_file_and_replaced_object_are_never_truncated() {
    let f = Fixture::new().await;
    f.record().await;
    let checkpoint = f.checkpoint().await;
    for bytes in [b"initBADtail".as_slice(), b"short"] {
        std::fs::write(&f.path, bytes).unwrap();
        assert!(f.open(true).await.is_err());
        assert_eq!(std::fs::read(&f.path).unwrap(), bytes);
    }
    std::fs::rename(&f.path, f.path.with_extension("saved")).unwrap();
    std::fs::write(&f.path, b"initoneforeign").unwrap();
    assert!(f.open(true).await.is_err());
    assert_eq!(std::fs::read(&f.path).unwrap(), b"initoneforeign");
    assert_eq!(f.checkpoint().await, checkpoint);
}

#[tokio::test]
async fn unclaimed_path_or_missing_proof_never_implies_resume_from_zero() {
    let f = Fixture::new().await;
    std::fs::write(&f.path, b"existing").unwrap();
    assert!(f.open(false).await.is_err());
    assert!(f.open(true).await.is_err());
    assert!(f.db.get_config(KEY).await.unwrap().is_none());
    assert!(
        f.db.load_cleanup_task(TASK)
            .await
            .unwrap()
            .unwrap()
            .http_partial_name
            .is_empty()
    );
    f.db.record_http_partial(TASK, crate::path_guard::file_name(&f.path).unwrap())
        .await
        .unwrap();
    for bad in ["1:8:5", "1:8:5:live2|unknown|video", "1:-1:5:live1|x|video"] {
        f.db.set_config(KEY, bad).await.unwrap();
        assert!(f.open(true).await.is_err());
        assert_eq!(f.checkpoint().await, bad);
    }
    assert_eq!(std::fs::read(&f.path).unwrap(), b"existing");
}

#[tokio::test]
async fn unclaimed_audio_is_not_promoted_to_the_primary_track() {
    let f = Fixture::new().await;
    f.record().await;
    let primary = f.checkpoint().await;
    let path = f.path.with_file_name(format!("live.audio.m4a{TEMP_EXT}"));
    let key = "hls_audio_resume_record";
    let open = || Track::open(&f.db, &f.control, &path, key, false, "audio");
    assert!(open().await.is_err());
    assert!(!path.exists());
    f.db.record_audio_partial(TASK, crate::path_guard::file_name(&path).unwrap())
        .await
        .unwrap();
    let video = f.open(true).await.unwrap();
    assert!(
        Track::open(&f.db, &Control::new(TASK), &path, key, false, "audio")
            .await
            .is_err()
    );
    open()
        .await
        .unwrap()
        .append(3, b"", b"audio")
        .await
        .unwrap();
    let audio = f.db.get_config(key).await.unwrap().unwrap();
    assert_eq!(identity(&audio), Some("audio"));
    assert_eq!(f.checkpoint().await, primary);
    drop(video);
    assert_eq!(std::fs::read(&path).unwrap(), b"audio");
    assert_eq!(std::fs::read(&f.path).unwrap(), b"initone");
}

#[tokio::test]
async fn registration_failure_does_not_leave_a_claim_or_a_new_file() {
    let f = Fixture::new().await;
    sqlx::query(
        "CREATE TRIGGER reject_track BEFORE UPDATE OF http_partial_name ON tasks
         BEGIN SELECT RAISE(ABORT, 'claim rejected'); END",
    )
    .execute(f.db.pool())
    .await
    .unwrap();
    assert!(matches!(f.open(false).await, Err(DownloadError::Db(_))));
    assert!(!f.path.exists());
    assert!(f.db.get_config(KEY).await.unwrap().is_none());
}

#[tokio::test]
async fn failed_initial_watermark_rolls_back_registration_and_allows_resume() {
    let f = Fixture::new().await;
    sqlx::query(
        "CREATE TRIGGER reject_initial BEFORE INSERT ON config
         WHEN NEW.key = 'hls_resume_record'
         BEGIN SELECT RAISE(ABORT, 'initial watermark failure'); END",
    )
    .execute(f.db.pool())
    .await
    .unwrap();
    assert!(matches!(f.open(false).await, Err(DownloadError::Db(_))));
    assert!(!f.path.exists());
    assert!(f.db.get_config(KEY).await.unwrap().is_none());
    assert!(
        f.db.load_cleanup_task(TASK)
            .await
            .unwrap()
            .unwrap()
            .http_partial_name
            .is_empty()
    );
    sqlx::query("DROP TRIGGER reject_initial")
        .execute(f.db.pool())
        .await
        .unwrap();
    f.open(true)
        .await
        .unwrap()
        .append(1, b"", b"media")
        .await
        .unwrap();
    assert_eq!(f.open(true).await.unwrap().bytes(), 5);
    assert_eq!(std::fs::read(&f.path).unwrap(), b"media");
}

#[tokio::test]
async fn lost_initial_commit_acknowledgement_preserves_the_durable_file() {
    let f = Fixture::new().await;
    let track = f.open(false).await.unwrap();
    let checkpoint = f.checkpoint().await;
    // Run the error path as if COMMIT succeeded but its response was lost.
    track
        .remove_unclaimed(crate::path_guard::file_name(&f.path).unwrap(), false)
        .await
        .unwrap();
    assert!(f.path.is_file());
    assert_eq!(f.checkpoint().await, checkpoint);
    f.open(true)
        .await
        .unwrap()
        .append(1, b"", b"saved")
        .await
        .unwrap();
    assert_eq!(std::fs::read(&f.path).unwrap(), b"saved");
}

#[tokio::test]
async fn initial_cleanup_never_removes_or_adopts_an_empty_replacement() {
    let f = Fixture::new().await;
    let track = f.open(false).await.unwrap();
    sqlx::query("DELETE FROM config WHERE key = $1")
        .bind(KEY)
        .execute(f.db.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE tasks SET http_partial_name = '' WHERE id = $1")
        .bind(TASK)
        .execute(f.db.pool())
        .await
        .unwrap();
    std::fs::rename(&f.path, f.path.with_extension("original")).unwrap();
    std::fs::write(&f.path, b"").unwrap();
    track
        .remove_unclaimed(crate::path_guard::file_name(&f.path).unwrap(), false)
        .await
        .unwrap();
    assert!(f.path.is_file());
    assert!(f.open(true).await.is_err());
    assert!(f.db.get_config(KEY).await.unwrap().is_none());
}

#[tokio::test]
async fn legacy_migration_requires_the_exact_task_checkpoint_and_length() {
    let f = Fixture::new().await;
    let adopt = |position| Track::adopt_legacy(&f.db, &f.control, &f.path, KEY, ID, position);
    std::fs::write(&f.path, b"legacytail").unwrap();
    f.db.set_config(KEY, "2:6:9:100|640x360|/first")
        .await
        .unwrap();
    assert!(adopt((2, 6, 9)).await.is_err());
    assert_eq!(std::fs::read(&f.path).unwrap(), b"legacytail");
    std::fs::write(&f.path, b"legacy").unwrap();
    assert!(adopt((2, 6, 10)).await.is_err());
    f.db.set_config(KEY, "2:6:9:vod1|hash|tag").await.unwrap();
    assert!(adopt((2, 6, 9)).await.is_err());
    f.db.set_config(KEY, "2:6:9").await.unwrap();
    let track = adopt((2, 6, 9)).await.unwrap();
    assert_eq!(
        (track.units(), track.bytes(), track.next()),
        (2, 6, Some(9))
    );
    drop(track);
    assert!(adopt((2, 6, 9)).await.is_err());
    assert_eq!(identity(&f.checkpoint().await), Some(ID));
    assert_eq!(f.open(true).await.unwrap().next(), Some(9));
    assert_eq!(std::fs::read(&f.path).unwrap(), b"legacy");
}

#[cfg(unix)]
#[tokio::test]
async fn attribute_changes_never_interrupt_a_recording() -> Result<(), DownloadError> {
    use crate::recording::fixtures::change_ctime;

    let f = Fixture::new().await;
    let mut track = f.open(false).await?;
    // iOS assigns a document id shortly after creation, before the first segment.
    change_ctime(&f.path)?;
    track.append(1, b"init", b"one").await?;
    change_ctime(&f.path)?;
    track.append(2, b"", b"two").await?;
    change_ctime(&f.path)?;
    track.skip(4).await?;
    drop(track);
    change_ctime(&f.path)?;
    let mut track = f.open(true).await?;
    track.append(5, b"", b"three").await?;
    drop(track);
    assert_eq!(std::fs::read(&f.path)?, b"initonetwothree");
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn a_rewritten_or_replaced_track_still_stops_the_recording() -> Result<(), DownloadError> {
    for replace in [false, true] {
        let f = Fixture::new().await;
        let mut track = f.open(false).await?;
        track.append(1, b"", b"one").await?;
        let modified = std::fs::metadata(&f.path)?.modified()?;
        if replace {
            std::fs::rename(&f.path, f.path.with_extension("original"))?;
        }
        std::fs::write(&f.path, b"bad")?;
        let changed = modified + std::time::Duration::from_secs(u64::from(!replace));
        std::fs::File::options()
            .write(true)
            .open(&f.path)?
            .set_modified(changed)?;
        assert!(track.append(2, b"", b"two").await.is_err());
        assert_eq!(std::fs::read(&f.path)?, b"bad");
    }
    Ok(())
}
