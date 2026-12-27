//! 分块校验与进度映射。

use super::*;

// -------------------------------------------------------------------------
// build_multi_file_segments — subset total with full offsets (F055).
// -------------------------------------------------------------------------

#[test]
fn multi_file_segments_skip_out_of_range_and_no_negative() {
    // Subset selection: total_bytes covers only the first file (100), but
    // file_offsets/file_progress carry the full torrent (3 files).  The
    // second/third files start at offset >= total and must be skipped; no
    // segment may carry a negative downloaded_bytes.
    let total_bytes = 100i64;
    let file_progress = [50u64, 0u64, 0u64];
    // file 0: [0,100), file 1: [100,300), file 2: [300,400)
    let file_offsets = [(0u64, 100u64), (100u64, 200u64), (300u64, 100u64)];
    let segs = super::super::build_multi_file_segments(total_bytes, &file_progress, &file_offsets);
    // Only the in-range file 0 survives.
    assert_eq!(segs.len(), 1);
    let s = &segs[0];
    assert_eq!(s.start_byte, 0);
    assert_eq!(s.end_byte, 99);
    assert_eq!(s.downloaded_bytes, 50);
    for s in &segs {
        assert!(
            s.downloaded_bytes >= 0,
            "downloaded_bytes must be non-negative"
        );
        assert!(s.end_byte >= s.start_byte, "end must not precede start");
    }
}

#[test]
fn display_progress_does_not_reach_total_before_finished() {
    let mut tracker = BtDisplayProgress::default();
    let progress = tracker.update(1000, 1200, 1000, 256, false);
    assert_eq!(progress, 999);
}

#[test]
fn display_progress_can_reach_total_when_finished() {
    let mut tracker = BtDisplayProgress::default();
    let progress = tracker.update(900, 1000, 1000, 256, true);
    assert_eq!(progress, 1000);
}

#[test]
fn display_progress_handles_unknown_total() {
    let mut tracker = BtDisplayProgress::default();
    assert_eq!(tracker.update(0, 12345, 0, 0, false), 12345);
    // Verified bytes below provisional peak stay monotonic; once verified
    // catches up, further progress tracks verified bytes directly.
    assert_eq!(tracker.update(4096, 20000, 0, 0, false), 12345);
    assert_eq!(tracker.update(16384, 50000, 0, 0, false), 16384);
}

#[test]
fn display_progress_stays_monotonic_when_short_tail_verifies_first() {
    let mut tracker = BtDisplayProgress::default();
    let piece_len = 32 * 1024 * 1024_i64;
    let tail_len = 1024 * 1024_i64;
    let total = 2 * piece_len + tail_len; // 65 MiB: two 32 MiB pieces + 1 MiB tail

    // Provisional activity reaches one piece cap while nothing is verified yet.
    let p0 = tracker.update(0, 10 * 1024 * 1024, total, piece_len, false);
    assert_eq!(p0, 10 * 1024 * 1024);
    let p1 = tracker.update(0, piece_len, total, piece_len, false);
    assert_eq!(p1, piece_len - 1);

    // Short 1 MiB tail verifies first: progress must not jump backward to 1 MiB,
    // and inflated fetched_bytes must not push it past the provisional floor.
    let p2 = tracker.update(tail_len, piece_len + tail_len, total, piece_len, false);
    assert_eq!(p2, piece_len - 1);
    let p3 = tracker.update(tail_len, total + 10 * 1024 * 1024, total, piece_len, false);
    assert_eq!(p3, piece_len - 1);

    // Once the first full piece verifies too (33 MiB checked), tracking hands
    // off monotonically to verified bytes and ignores further fetched inflation.
    let p4 = tracker.update(piece_len + tail_len, total * 2, total, piece_len, false);
    assert_eq!(p4, piece_len + tail_len);

    // Completion reaches exact total_bytes.
    let p5 = tracker.update(total, total * 2, total, piece_len, true);
    assert_eq!(p5, total);

    assert!(p0 <= p1 && p1 <= p2 && p2 <= p3 && p3 <= p4 && p4 <= p5);
}

#[test]
fn display_progress_caps_early_fetched_bytes_below_one_piece() {
    let mut tracker = BtDisplayProgress::default();
    let total = 74_626_587_128_i64;
    let piece_len = 33_554_432_i64;
    assert_eq!(
        tracker.update(0, 5_000_000, total, piece_len, false),
        5_000_000
    );
    assert_eq!(
        tracker.update(0, 150_000_000, total, piece_len, false),
        piece_len - 1
    );
    assert_eq!(
        tracker.update(piece_len, 150_000_000, total, piece_len, false),
        piece_len
    );
}

#[test]
fn display_progress_early_fetched_never_reaches_total_on_small_or_single_piece_torrent() {
    let mut single = BtDisplayProgress::default();
    assert_eq!(single.update(0, 500_000, 500_000, 524_288, false), 499_999);

    let mut subset = BtDisplayProgress::default();
    assert_eq!(subset.update(0, 20_000, 10_000, 33_554_432, false), 9_999);

    let mut one_byte = BtDisplayProgress::default();
    assert_eq!(one_byte.update(0, 10, 1, 1, false), 0);
    assert_eq!(one_byte.update(0, 10, 1, 1, true), 1);
}

#[test]
fn display_progress_handles_zero_piece_length_and_negative_inputs() {
    let mut zero_piece = BtDisplayProgress::default();
    assert_eq!(zero_piece.update(0, 1000, 1000, 0, false), 999);

    let mut negative = BtDisplayProgress::default();
    assert_eq!(negative.update(-50, -10, 1000, 256, false), 0);
    assert_eq!(negative.update(-50, 128, 1000, 256, false), 128);
}

/// Layout: one selected 2.5-piece file (piece_length = 4).
/// All pieces intact → no bad pieces.
#[test]
fn verify_pieces_core_accepts_valid_data() {
    let dir = unique_test_dir("verify_ok");
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let content = b"0123456789"; // 10 bytes → pieces "0123","4567","89"
    let path = dir.join("data.bin");
    std::fs::write(&path, content)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let hashes = [sha1_of(b"0123"), sha1_of(b"4567"), sha1_of(b"89")];

    let files = [super::super::VerifyFileSpec {
        source: super::super::VerifySource::File(path),
        offset: 0,
        len: content.len() as u64,
        selected: true,
    }];
    let outcome = crate::bt_downloader::verify::verify_pieces_core(
        &contiguous(10),
        &files,
        || false,
        sha1_checks(&hashes),
    );
    assert!(outcome.bad.is_empty(), "bad: {:?}", outcome.bad);
    assert_eq!(outcome.checked, 3);
    assert_eq!(outcome.skipped, 0);

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

/// A zero-filled hole in the middle of otherwise-valid data must be
/// reported as exactly that bad piece — the incident scenario where a
/// stale .bitv claimed pieces whose staging data had been lost.
#[test]
fn verify_pieces_core_detects_zero_filled_pieces() {
    let dir = unique_test_dir("verify_zero");
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let good = b"0123456789";
    // Piece 1 ("4567") zeroed out on disk.
    let on_disk = b"0123\0\0\0\089";
    let path = dir.join("data.bin");
    std::fs::write(&path, on_disk)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let hashes = [sha1_of(b"0123"), sha1_of(b"4567"), sha1_of(b"89")];

    let files = [super::super::VerifyFileSpec {
        source: super::super::VerifySource::File(path),
        offset: 0,
        len: good.len() as u64,
        selected: true,
    }];
    let outcome = crate::bt_downloader::verify::verify_pieces_core(
        &contiguous(10),
        &files,
        || false,
        sha1_checks(&hashes),
    );
    assert_eq!(outcome.bad, vec![1]);
    assert_eq!(outcome.checked, 2);

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

/// A missing or truncated selected file makes its pieces provably bad
/// (read failure), unlike librqbit's Windows pread_exact which silently
/// succeeds past EOF.
#[test]
fn verify_pieces_core_flags_missing_and_truncated_files() {
    let dir = unique_test_dir("verify_missing");
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

    // Missing file entirely.
    let files = [super::super::VerifyFileSpec {
        source: super::super::VerifySource::File(dir.join("nonexistent.bin")),
        offset: 0,
        len: 10,
        selected: true,
    }];
    let outcome = crate::bt_downloader::verify::verify_pieces_core(
        &contiguous(10),
        &files,
        || false,
        |_| Some(sha1_check(None)),
    );
    assert_eq!(outcome.bad, vec![0, 1, 2]);

    // Truncated file: only 5 of 10 bytes on disk → pieces 1 and 2
    // unreadable; piece 0 readable (hash check decides it).
    let path = dir.join("short.bin");
    std::fs::write(&path, b"01234")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let files = [super::super::VerifyFileSpec {
        source: super::super::VerifySource::File(path),
        offset: 0,
        len: 10,
        selected: true,
    }];
    let outcome = crate::bt_downloader::verify::verify_pieces_core(
        &contiguous(10),
        &files,
        || false,
        |piece| {
            Some(sha1_check(Some(if piece.get() == 0 {
                sha1_of(b"0123")
            } else {
                [0; 20]
            })))
        },
    );
    assert_eq!(outcome.bad, vec![1, 2]);
    assert_eq!(outcome.checked, 1);

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

/// BEP-47 padding files contribute virtual zero bytes without any disk I/O.
#[test]
fn verify_pieces_core_hashes_padding_as_zeros() {
    let dir = unique_test_dir("verify_pad");
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let path = dir.join("data.bin");
    std::fs::write(&path, b"XY")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    // Layout: 2-byte real file + 2-byte padding → one piece "XY\0\0".
    let hashes = [sha1_of(b"XY\0\0")];

    let files = [
        super::super::VerifyFileSpec {
            source: super::super::VerifySource::File(path),
            offset: 0,
            len: 2,
            selected: true,
        },
        super::super::VerifyFileSpec {
            source: super::super::VerifySource::Zeros,
            offset: 2,
            len: 2,
            selected: false,
        },
    ];
    let outcome = crate::bt_downloader::verify::verify_pieces_core(
        &contiguous(4),
        &files,
        || false,
        sha1_checks(&hashes),
    );
    assert!(outcome.bad.is_empty(), "bad: {:?}", outcome.bad);
    assert_eq!(outcome.checked, 1);

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

/// v2-only layout: every file starts on a piece boundary and its last
/// piece is short; a damaged byte is attributed to the right piece and file.
#[test]
fn verify_pieces_core_follows_piece_aligned_files() {
    let dir = unique_test_dir("verify_aligned");
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let a = dir.join("a.bin");
    let b = dir.join("b.bin");
    std::fs::write(&a, b"AAAAAA")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(&b, b"BBX")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    // a = pieces 0 ("AAAA") and 1 ("AA", short); b starts at offset 8 = piece 2.
    let lengths = librqbit::Lengths::new_aligned([6, 0, 3], 4).expect("lengths");
    let hashes = [sha1_of(b"AAAA"), sha1_of(b"AA"), sha1_of(b"BBB")];
    let files = [
        super::super::VerifyFileSpec {
            source: super::super::VerifySource::File(a),
            offset: 0,
            len: 6,
            selected: true,
        },
        super::super::VerifyFileSpec {
            source: super::super::VerifySource::File(dir.join("empty.bin")),
            offset: 8,
            len: 0,
            selected: true,
        },
        super::super::VerifyFileSpec {
            source: super::super::VerifySource::File(b),
            offset: 8,
            len: 3,
            selected: true,
        },
    ];
    let outcome = crate::bt_downloader::verify::verify_pieces_core(
        &lengths,
        &files,
        || false,
        sha1_checks(&hashes),
    );
    assert_eq!(outcome.bad, vec![2]);
    assert_eq!(outcome.checked, 2);
    assert_eq!(outcome.damaged_files, vec![2]);

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

/// A piece whose hash is not known yet (v2 piece layer not fetched) is
/// skipped, never reported bad: the repair path could not fix it anyway.
#[test]
fn verify_pieces_core_skips_pieces_without_a_known_hash() {
    let dir = unique_test_dir("verify_unknown");
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let path = dir.join("data.bin");
    std::fs::write(&path, b"0123XXXX89")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let files = [super::super::VerifyFileSpec {
        source: super::super::VerifySource::File(path),
        offset: 0,
        len: 10,
        selected: true,
    }];
    let outcome = crate::bt_downloader::verify::verify_pieces_core(
        &contiguous(10),
        &files,
        || false,
        |piece| match piece.get() {
            0 => Some(sha1_check(Some(sha1_of(b"0123")))),
            2 => Some(sha1_check(Some(sha1_of(b"89")))),
            _ => None,
        },
    );
    assert!(outcome.bad.is_empty(), "bad: {:?}", outcome.bad);
    assert_eq!((outcome.checked, outcome.skipped), (2, 1));

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

#[test]
fn slow_first_piece_never_reports_display_bytes_as_writes_or_stalls() {
    let mut tracker = BtDisplayProgress::default();
    let mut windows = crate::diagnostic_windows::DiagnosticWindows::default();
    let runtime = crate::bt_downloader::bt_runtime("slow", 8192, None);
    let start = std::time::Instant::now();
    for tick in 0..=6 {
        let now = start + std::time::Duration::from_secs(tick * 10);
        let displayed = tracker.update(0, tick as i64 * 1024, 8192, 4096, false);
        windows.observe_progress(now, &runtime, None, displayed, 1, false);
        assert!(windows.snapshot(now).is_none());
    }
}
