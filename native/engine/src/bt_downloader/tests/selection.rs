//! 文件选择。

use super::*;

#[test]
fn display_progress_resets_provisional_floor_when_selection_total_changes() {
    let mut tracker = BtDisplayProgress::default();
    let piece_len = 32 * 1024 * 1024_i64;
    let initial_total = 65 * 1024 * 1024_i64;
    assert_eq!(
        tracker.update(0, piece_len, initial_total, piece_len, false),
        piece_len - 1
    );

    // User narrows file selection to a 10 MiB subset with 2 MiB already verified.
    let new_total = 10 * 1024 * 1024_i64;
    let verified = 2 * 1024 * 1024_i64;
    assert_eq!(
        tracker.update(verified, piece_len * 2, new_total, piece_len, false),
        verified
    );
}

/// Pieces that overlap no selected file are skipped, while a piece
/// straddling the selected/unselected boundary is still required —
/// matching librqbit's chunk-tracker selection rule so the repair loop
/// never demands pieces the engine does not promise.
#[test]
fn verify_pieces_core_skips_unselected_only_pieces() {
    let dir = unique_test_dir("verify_sel");
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let sel = dir.join("selected.bin");
    let unsel = dir.join("unselected.bin");
    // piece_length 4: file A = 6 bytes (pieces 0, 1), file B = 6 bytes
    // (pieces 1, 2).  Piece 1 straddles both; piece 2 is B-only.
    std::fs::write(&sel, b"AAAAAA")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(&unsel, b"BBBBBB")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let hashes = [sha1_of(b"AAAA"), sha1_of(b"AABB"), sha1_of(b"BBBB")];

    let files = [
        super::super::VerifyFileSpec {
            source: super::super::VerifySource::File(sel),
            offset: 0,
            len: 6,
            selected: true,
        },
        super::super::VerifyFileSpec {
            source: super::super::VerifySource::File(unsel),
            offset: 6,
            len: 6,
            selected: false,
        },
    ];
    let outcome = crate::bt_downloader::verify::verify_pieces_core(
        &contiguous(12),
        &files,
        || false,
        sha1_checks(&hashes),
    );
    assert!(outcome.bad.is_empty(), "bad: {:?}", outcome.bad);
    assert_eq!(outcome.checked, 2, "pieces 0 and 1 are required");
    assert_eq!(outcome.skipped, 1, "piece 2 overlaps no selected file");

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}
