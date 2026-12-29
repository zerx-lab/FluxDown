//! 分块校验与分段进度映射。

use super::BT_VIRTUAL_SEGMENTS;
use super::VerifyFileSpec;
use super::VerifyOutcome;
use super::VerifySource;
use super::completion::CompletionMove;
use super::completion::resolve_completion_verify_path;
use super::current_relative_path;
use super::hash_file_span;
use super::hash_sidecar_span;
use crate::bt_types::BtHandle;
use crate::job::SegmentProgressInfo;
use librqbit::PiecePicking;
use std::collections::HashSet;
use std::path::PathBuf;

/// Single-file torrent: split into virtual segments and distribute
/// completed pieces using a deterministic scatter pattern.
///
/// BT downloads pieces in a mostly random order (rarest-first strategy).
/// Instead of filling left-to-right, we use a modular-hash scatter to
/// distribute `downloaded_pieces` across all virtual segments so the UI
/// shows multiple segments progressing simultaneously — which is what
/// actually happens in practice.
pub(super) fn build_piece_scatter_segments(
    total_bytes: i64,
    downloaded_bytes: i64,
    total_pieces: u32,
    downloaded_pieces: u64,
) -> Vec<SegmentProgressInfo> {
    // 虚拟段数钳制到 total_bytes:当 total_bytes ∈ 1..16 时,
    // chunk = total_bytes / 16 == 0,非末段 end = (i+1)*chunk-1 = -1 < start = 0,
    // 会产出 end_byte < start_byte 的非法段(多文件路径已在别处防护,单文件
    // scatter 路径此前缺失)。钳到 [1, 16] 保证 chunk >= 1。
    // (BUG-BT-TINY-TORRENT-SEGMENT)
    let n = (BT_VIRTUAL_SEGMENTS as i64).min(total_bytes.max(1)) as i32;
    let chunk = total_bytes / n as i64;
    let mut segs = Vec::with_capacity(n as usize);

    if total_pieces == 0 || (downloaded_pieces == 0 && downloaded_bytes > 0) {
        // Fallback: no piece info yet OR no pieces completed but we have
        // fetched bytes (partial pieces in-flight).  Distribute bytes
        // evenly across virtual segments with a scatter pattern so the
        // user can see BT is actively downloading even before any piece
        // has been fully hash-verified.
        let per_seg = if downloaded_bytes > 0 {
            downloaded_bytes / n as i64
        } else {
            0
        };
        for i in 0..n {
            let start = i as i64 * chunk;
            let end = if i == n - 1 {
                total_bytes - 1
            } else {
                (i as i64 + 1) * chunk - 1
            };
            // 防御:钳制后正常不会发生,但若 chunk 仍致 end < start 则跳过,
            // 决不向宿主发反向区间。(BUG-BT-TINY-TORRENT-SEGMENT)
            if end < start {
                continue;
            }
            // Scatter the bytes unevenly so segments don't all look identical.
            // Use golden-ratio perturbation for a natural spread.
            let perturbation = ((i as f64 + 1.0) * 0.618033988749895).fract();
            let weight = 0.7 + perturbation * 0.6; // range [0.7, 1.3]
            let seg_dl = (per_seg as f64 * weight).round() as i64;
            segs.push(SegmentProgressInfo {
                index: i,
                start_byte: start,
                end_byte: end,
                downloaded_bytes: seg_dl.clamp(0, end - start + 1),
                active: None,
            });
        }
        // Correction: ensure total visual bytes match actual downloaded_bytes
        let visual_total: i64 = segs.iter().map(|s| s.downloaded_bytes).sum();
        let diff = downloaded_bytes - visual_total;
        if diff != 0 {
            let abs_diff = diff.unsigned_abs() as f64;
            let direction = if diff > 0 { 1i64 } else { -1i64 };
            let mut remaining = diff.abs();
            for seg in &mut segs {
                let seg_size = seg.end_byte - seg.start_byte + 1;
                let share = ((seg_size as f64 / total_bytes as f64) * abs_diff).round() as i64;
                let adj = share.min(remaining);
                seg.downloaded_bytes = (seg.downloaded_bytes + direction * adj).clamp(0, seg_size);
                remaining -= adj;
                if remaining <= 0 {
                    break;
                }
            }
        }
        return segs;
    }

    // Assign each piece to a virtual segment, then count completed pieces
    // per segment.  The assignment uses a scatter function to spread pieces
    // that are close in index across different segments.
    let pieces_per_seg = (total_pieces as f64 / n as f64).ceil() as u32;
    let completion_ratio = if total_pieces > 0 {
        downloaded_pieces as f64 / total_pieces as f64
    } else {
        0.0
    };

    for i in 0..n {
        let start = i as i64 * chunk;
        let end = if i == n - 1 {
            total_bytes - 1
        } else {
            (i as i64 + 1) * chunk - 1
        };
        // 防御:钳制后正常不会发生,但若 chunk 仍致 end < start 则跳过,
        // 决不向宿主发反向区间。(BUG-BT-TINY-TORRENT-SEGMENT)
        if end < start {
            continue;
        }
        let seg_size = end - start + 1;

        // Count how many pieces belong to this segment
        let seg_piece_start = i as u32 * pieces_per_seg;
        let seg_piece_end = ((i as u32 + 1) * pieces_per_seg).min(total_pieces);
        let seg_total_pieces = seg_piece_end.saturating_sub(seg_piece_start);

        // Scatter completed pieces across segments using a golden-ratio
        // based distribution.  This produces a visually pleasing and
        // deterministic spread that varies per segment.
        //
        // For each segment i, the expected completion is:
        //   base_ratio ± a small perturbation seeded by segment index
        //
        // The perturbation ensures segments don't all show the same %.
        let perturbation = ((i as f64 + 1.0) * 0.618033988749895).fract() - 0.5;
        let seg_ratio = (completion_ratio + perturbation * 0.3).clamp(0.0, 1.0);

        // Snap to exact 0 or 1 when close to boundaries
        let seg_dl_pieces = if completion_ratio <= 0.001 {
            0.0
        } else if completion_ratio >= 0.999 {
            seg_total_pieces as f64
        } else {
            (seg_total_pieces as f64 * seg_ratio).round()
        };

        let dl =
            ((seg_dl_pieces / seg_total_pieces.max(1) as f64) * seg_size as f64).round() as i64;

        segs.push(SegmentProgressInfo {
            index: i,
            start_byte: start,
            end_byte: end,
            downloaded_bytes: dl.clamp(0, seg_size),
            active: None,
        });
    }

    // Correction pass: make sure total downloaded across segments matches
    // the real downloaded_bytes (avoid visual mismatch with progress %).
    let visual_total: i64 = segs.iter().map(|s| s.downloaded_bytes).sum();
    let diff = downloaded_bytes - visual_total;
    if diff != 0 && !segs.is_empty() {
        // Distribute the difference proportionally
        let abs_diff = diff.unsigned_abs() as f64;
        let direction = if diff > 0 { 1i64 } else { -1i64 };
        let mut remaining = diff.abs();
        for seg in &mut segs {
            let seg_size = seg.end_byte - seg.start_byte + 1;
            let share = ((seg_size as f64 / total_bytes as f64) * abs_diff).round() as i64;
            let adj = share.min(remaining);
            seg.downloaded_bytes = (seg.downloaded_bytes + direction * adj).clamp(0, seg_size);
            remaining -= adj;
            if remaining <= 0 {
                break;
            }
        }
    }

    segs
}

/// Checks the bytes of one piece against what the torrent says about it.
pub(crate) trait PieceCheck {
    /// Feed the next bytes of the piece, in order.
    fn update(&mut self, data: &[u8]);
    /// True if exactly the piece's bytes were fed and they match.
    fn finish(self) -> bool;
}

/// Walk all pieces of `lengths` over the torrent layout `files` (in torrent
/// order) and hash-check every required piece.  `check_for(piece)` returns
/// the checker of a piece, `None` if its hash is not known (the piece is then
/// skipped).  `is_cancelled` is polled once per piece.
pub(crate) fn verify_pieces_core<C: PieceCheck>(
    lengths: &librqbit::Lengths,
    files: &[VerifyFileSpec],
    is_cancelled: impl Fn() -> bool,
    mut check_for: impl FnMut(librqbit::ValidPieceIndex) -> Option<C>,
) -> VerifyOutcome {
    let mut handles: Vec<Option<std::fs::File>> = Vec::new();
    handles.resize_with(files.len(), || None);
    let mut open_failed = vec![false; files.len()];
    let mut damaged = vec![false; files.len()];

    let mut outcome = VerifyOutcome {
        bad: Vec::new(),
        checked: 0,
        skipped: 0,
        damaged_files: Vec::new(),
        cancelled: false,
    };
    let mut buf = vec![0u8; 256 * 1024];
    let zeros = vec![0u8; 64 * 1024];
    // Reused span buffer: (file index, offset in file, span length); `None` =
    // bytes of the piece that no file covers (the layout disagrees with the
    // metadata), which makes the piece unreadable.
    let mut spans: Vec<(Option<usize>, u64, u64)> = Vec::new();
    // First file that may still overlap the pieces to come.
    let mut first_file = 0usize;

    for piece_idx in 0..lengths.total_pieces() {
        if is_cancelled() {
            outcome.cancelled = true;
            break;
        }
        let Some(piece) = lengths.validate_piece_index(piece_idx) else {
            break;
        };
        let start = lengths.piece_offset(piece);
        let end = start.saturating_add(u64::from(lengths.piece_length(piece)));

        // Collect this piece's spans.
        spans.clear();
        let mut required = false;
        while files
            .get(first_file)
            .is_some_and(|f| f.offset.saturating_add(f.len) <= start)
        {
            first_file += 1;
        }
        let mut fi = first_file;
        let mut pos = start;
        while pos < end {
            match files.get(fi) {
                Some(f) if f.offset.saturating_add(f.len) <= pos => fi += 1,
                Some(f) if f.offset <= pos => {
                    let span_end = f.offset.saturating_add(f.len).min(end);
                    spans.push((Some(fi), pos - f.offset, span_end - pos));
                    required |= f.selected;
                    pos = span_end;
                }
                Some(f) => {
                    let gap_end = f.offset.min(end);
                    spans.push((None, 0, gap_end - pos));
                    pos = gap_end;
                }
                None => {
                    spans.push((None, 0, end - pos));
                    pos = end;
                }
            }
        }

        if !required
            || spans.iter().any(|&(fi, _, _)| {
                fi.is_some_and(|fi| matches!(files[fi].source, VerifySource::Unavailable))
            })
        {
            outcome.skipped += 1;
            continue;
        }
        let Some(mut check) = check_for(piece) else {
            outcome.skipped += 1;
            continue;
        };

        let mut readable = true;
        for &(fi, offset, span) in &spans {
            let ok = match fi.map(|fi| (fi, &files[fi].source)) {
                None | Some((_, VerifySource::Unavailable)) => false,
                Some((_, VerifySource::Zeros)) => {
                    let mut left = span;
                    while left > 0 {
                        let chunk = left.min(zeros.len() as u64) as usize;
                        check.update(&zeros[..chunk]);
                        left -= chunk as u64;
                    }
                    true
                }
                Some((fi, VerifySource::File(path))) => hash_file_span(
                    &mut handles[fi],
                    &mut open_failed[fi],
                    path,
                    offset,
                    span,
                    &mut buf,
                    &mut check,
                )
                .is_ok(),
                Some((fi, VerifySource::Sidecar(reader))) => {
                    hash_sidecar_span(reader, fi, offset, span, &mut buf, &mut check)
                }
            };
            if !ok {
                readable = false;
                break;
            }
        }

        if readable && check.finish() {
            outcome.checked += 1;
        } else {
            outcome.bad.push(piece_idx);
            for &(fi, _, _) in &spans {
                if let Some(fi) = fi {
                    damaged[fi] |= files[fi].selected;
                }
            }
        }
    }

    outcome.damaged_files = damaged
        .iter()
        .enumerate()
        .filter_map(|(fi, &hit)| hit.then_some(fi))
        .collect();
    outcome
}

/// Re-hash the staged data of `handle` against its torrent metadata on a
/// blocking thread.  `true_selection` are the selected file indices
/// (negative values or an empty list mean "all files"). Stops early with
/// `cancelled` set once `closing` fires: the session is going away.
pub(super) async fn verify_staged_pieces(
    handle: BtHandle,
    stage_dir: PathBuf,
    true_selection: Vec<i32>,
    completion_moves: Vec<CompletionMove>,
    dst_fallbacks: HashSet<PathBuf>,
    closing: tokio_util::sync::CancellationToken,
) -> Result<(VerifyOutcome, HashSet<PathBuf>), String> {
    tokio::task::spawn_blocking(move || {
        let select_all = true_selection.is_empty() || true_selection.iter().any(|&i| i < 0);
        let selected: HashSet<usize> = true_selection.iter().map(|&i| i as usize).collect();
        handle
            .with_metadata(|meta| {
                let files: Vec<VerifyFileSpec> = meta
                    .file_infos
                    .iter()
                    .enumerate()
                    .map(|(i, fi)| VerifyFileSpec {
                        source: if fi.attrs.padding {
                            VerifySource::Zeros
                        } else {
                            let staged_path =
                                stage_dir.join(current_relative_path(&handle, meta, i));
                            VerifySource::File(resolve_completion_verify_path(
                                staged_path,
                                &completion_moves,
                                &dst_fallbacks,
                            ))
                        },
                        offset: fi.offset_in_torrent,
                        len: fi.len,
                        selected: select_all || selected.contains(&i),
                    })
                    .collect();
                let outcome = verify_pieces_core(
                    meta.lengths(),
                    &files,
                    || closing.is_cancelled(),
                    |piece| meta.info.piece_verifier(piece),
                );
                let rejected = outcome
                    .damaged_files
                    .iter()
                    .filter_map(|&index| match &files[index].source {
                        VerifySource::File(path) if dst_fallbacks.contains(path) => {
                            Some(path.clone())
                        }
                        _ => None,
                    })
                    .collect();
                (outcome, rejected)
            })
            .map_err(|e| format!("metadata unavailable: {e}"))
    })
    .await
    .map_err(|e| format!("verification task failed: {e}"))?
}

/// 任务落库的 BT 选片方式（两项都关 = 最稀有优先）。
pub fn task_piece_picking(task: &crate::model::TaskInfo) -> PiecePicking {
    PiecePicking {
        sequential: task.bt_sequential,
        first_last_pieces_first: task.bt_first_last_pieces_first,
    }
}

impl PieceCheck for librqbit::PieceVerifier {
    fn update(&mut self, data: &[u8]) {
        librqbit::PieceVerifier::update(self, data);
    }

    fn finish(self) -> bool {
        librqbit::PieceVerifier::finish(self)
    }
}
