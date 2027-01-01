#![allow(clippy::unwrap_used, clippy::expect_used)]

use fluxlink_xfer::RangeRequest;

use super::*;
use crate::testing::{Fixture, URL, query};

fn resource(fixture: &Fixture) -> Resource {
    Resource::admit(&query(fixture, URL)).unwrap()
}

fn indexes(shelf: &Shelf) -> usize {
    std::fs::read_dir(shelf.dir.join("index")).unwrap().count()
}

fn current(shelf: &Shelf, retention_secs: i64) -> Vec<ContentBinding> {
    let mut current = Vec::new();
    for listed in shelf.listed(retention_secs).into_values() {
        let (ready, gone) = listed.look();
        shelf.discard(&gone).unwrap();
        current.extend(ready);
    }
    current
}

fn add(
    shelf: &Shelf,
    path: &Path,
    fixture: &Fixture,
    known: Option<ContentBinding>,
    wanted: &dyn Fn() -> bool,
) -> io::Result<ContentId> {
    let draft = shelf.draft(path.to_owned(), resource(fixture), known)?;
    shelf.add(draft.build(wanted)?, wanted)
}

fn seed(shelf: &Shelf, binding: ContentBinding) -> Option<Arc<FileSeed>> {
    let opened = shelf.locate(binding)?.open().ok()?;
    Some(shelf.keep(opened?))
}

#[tokio::test]
async fn a_shared_file_is_ready_after_a_restart_until_it_changes() {
    let fixture = Fixture::new(3);
    let (dir, path) = (
        fixture.dir.path().join("own"),
        fixture.dir.path().join("source"),
    );
    let shelf = Shelf::open(&dir).unwrap();
    let content = add(&shelf, &path, &fixture, None, &|| true).unwrap();
    assert_eq!(content, fixture.binding.content_id);
    // 放行之前不公告，也不提供。
    assert!(current(&shelf, 0).is_empty());
    assert!(seed(&shelf, fixture.binding).is_none());
    let pending = |unreported| Pending {
        resource: resource(&fixture),
        content,
        unreported,
    };
    assert_eq!(shelf.pending(), [pending(true)]);
    shelf.reported(content, None).unwrap();
    assert_eq!(shelf.pending(), [pending(false)]);
    let mapping = Some(fixture.binding.mapping_id);
    shelf.reported(content, mapping).unwrap();
    drop(shelf);

    let shelf = Shelf::open(&dir).unwrap();
    assert_eq!(current(&shelf, 0), [fixture.binding]);
    let opened = seed(&shelf, fixture.binding).unwrap();
    let whole = RangeRequest {
        content_id: content,
        start_group: 0,
        group_count: 4,
        omit_proof: false,
    };
    assert!(opened.encode(&whole).is_ok());

    let mut changed = fixture.data.clone();
    changed[5] ^= 1;
    std::fs::write(&path, changed).unwrap();
    drop(opened);
    assert!(seed(&shelf, fixture.binding).is_none());
    assert!(current(&shelf, 0).is_empty());
    assert_eq!(indexes(&shelf), 0);
}

#[tokio::test]
async fn files_are_dropped_on_rejection_expiry_or_request() {
    let fixture = Fixture::new(1);
    let (dir, path) = (
        fixture.dir.path().join("own"),
        fixture.dir.path().join("source"),
    );
    let shelf = Shelf::open(&dir).unwrap();
    let again = || {
        let known = Some(fixture.binding);
        add(&shelf, &path, &fixture, known, &|| true).unwrap();
        assert_eq!(indexes(&shelf), 1);
    };
    again();
    shelf.reject(&[[8; 16]]).unwrap();
    assert_eq!(current(&shelf, 60).len(), 1);
    shelf.reject(&[fixture.binding.mapping_id]).unwrap();
    assert_eq!(indexes(&shelf), 0);
    again();
    let revision = shelf.revision();
    assert!(shelf.can_renew(revision, 60, 1));
    assert!(!shelf.can_renew(revision, 60, 0));
    assert!(shelf.available_for(fixture.binding, 60).is_some());
    shelf.items()[0].added -= 100;
    assert!(!shelf.can_renew(revision, 60, 1));
    assert!(shelf.available_for(fixture.binding, 60).is_none());
    assert!(current(&shelf, 60).is_empty());
    again();
    shelf.clear().unwrap();
    assert_eq!((indexes(&shelf), shelf.items().len()), (0, 0));

    let mut other = fixture.binding;
    other.content_id.blake3_root_hash = [1; 32];
    let refused = add(&shelf, &path, &fixture, Some(other), &|| true);
    assert!(refused.is_err());
    assert_eq!(indexes(&shelf), 0);
}

#[tokio::test]
async fn a_failed_write_does_not_restore_rejected_mappings() -> io::Result<()> {
    let fixture = Fixture::new(1);
    let dir = fixture.dir.path().join("own");
    let offline = fixture.dir.path().join("offline");
    let shelf = Shelf::open(&dir)?;
    let path = fixture.dir.path().join("source");
    add(&shelf, &path, &fixture, Some(fixture.binding), &|| true)?;
    let revision = shelf.revision();
    std::fs::rename(&dir, &offline)?;
    std::fs::write(&dir, b"blocked")?;
    assert!(shelf.reject(&[fixture.binding.mapping_id]).is_err());
    assert!(!shelf.can_renew(revision, 0, 1));
    assert!(shelf.locate(fixture.binding).is_none());
    std::fs::remove_file(&dir)?;
    std::fs::rename(offline, &dir)?;
    shelf.flush_removals()?;
    let reopened = Shelf::open(&dir)?;
    assert!(reopened.locate(fixture.binding).is_none());
    assert_eq!(indexes(&reopened), 0);
    Ok(())
}

#[tokio::test]
async fn a_deleted_file_stops_at_once_but_an_unplugged_drive_comes_back() {
    let fixture = Fixture::new(2);
    let drive = fixture.dir.path().join("drive");
    std::fs::create_dir(&drive).unwrap();
    let path = drive.join("a.iso");
    std::fs::write(&path, &fixture.data).unwrap();
    let shelf = Shelf::open(&fixture.dir.path().join("own")).unwrap();
    let known = Some(fixture.binding);
    add(&shelf, &path, &fixture, known, &|| true).unwrap();

    let away = fixture.dir.path().join("away");
    std::fs::rename(&drive, &away).unwrap();
    assert!(current(&shelf, 0).is_empty());
    assert!(seed(&shelf, fixture.binding).is_none());
    std::fs::rename(&away, &drive).unwrap();
    assert_eq!(current(&shelf, 0), [fixture.binding]);

    // 两个会话同时打开时共用一份，先打开的不受影响。
    let open = || {
        shelf
            .locate(fixture.binding)
            .unwrap()
            .open()
            .ok()
            .flatten()
            .unwrap()
    };
    let (first, second) = (open(), open());
    assert!(!Arc::ptr_eq(&first, &second));
    let first = shelf.keep(first);
    assert!(Arc::ptr_eq(&first, &shelf.keep(second)));

    // 句柄还开着，但用户已经删掉了它。
    std::fs::remove_file(&path).unwrap();
    assert!(seed(&shelf, fixture.binding).is_none());
    assert!(current(&shelf, 0).is_empty());
    assert!(shelf.items().is_empty());
}

#[tokio::test]
async fn an_index_abandoned_at_any_point_leaves_nothing_behind() {
    let fixture = Fixture::new(40);
    let path = fixture.dir.path().join("source");
    let dir = fixture.dir.path().join("own");
    let shelf = Shelf::open(&dir).unwrap();
    let asked = std::cell::Cell::new(0);
    let known = Some(fixture.binding);
    let count = || {
        asked.set(asked.get() + 1);
        true
    };
    add(&shelf, &path, &fixture, known, &count).unwrap();
    shelf.clear().unwrap();
    let last = asked.replace(0);
    for stop in [1, 2, last - 1, last] {
        asked.set(0);
        let wanted = || {
            asked.set(asked.get() + 1);
            asked.get() < stop
        };
        let added = add(&shelf, &path, &fixture, known, &wanted);
        assert!(added.is_err(), "{stop} of {last}");
        assert_eq!((indexes(&shelf), shelf.items().len()), (0, 0));
    }
    drop(shelf);
    assert!(Shelf::open(&dir).unwrap().items().is_empty());
}

#[tokio::test]
async fn an_index_is_not_swept_while_another_file_is_dropped() {
    let fixture = Fixture::new(2);
    let root = fixture.dir.path();
    let (kept, dropped) = (root.join("source"), root.join("other"));
    let mut data = fixture.data.clone();
    data[0] ^= 1;
    std::fs::write(&dropped, data).unwrap();
    let shelf = Shelf::open(&root.join("own")).unwrap();
    for _ in 0..40 {
        let gone = add(&shelf, &dropped, &fixture, None, &|| true).unwrap();
        let draft = shelf.draft(kept.clone(), resource(&fixture), Some(fixture.binding));
        let built = draft.unwrap().build(&|| true).unwrap();
        std::thread::scope(|threads| {
            threads.spawn(|| shelf.forget(gone).unwrap());
            threads.spawn(|| shelf.add(built, &|| true).unwrap());
        });
        assert!(seed(&shelf, fixture.binding).is_some());
        shelf.clear().unwrap();
    }
}
