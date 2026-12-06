//! 种子字节空间的几何：文件、piece 与上传分片三者的对应关系（纯计算，无 IO）。
//!
//! 种子把全部文件（含 BEP 47 padding）首尾相接成一段字节空间，第 `p` 个 piece 从 `p × piece_length`
//! 起（纯 v2 种子每个文件从 piece 边界开始，文件之间留空隙，piece 不跨文件）。上传分片按文件切：
//! 第 `n` 片（从 1 起）覆盖文件内 `[(n-1) × part_bytes, min(n × part_bytes, size))`，与节点
//! `offline_worker::parts::part_range` 是同一约定（对象存储分片上传的编号规则）。

use std::ops::Range;

/// 种子里的一个文件（下标即种子内文件序号，含 padding）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GeoFile {
    /// 文件在种子字节空间里的起点。
    pub offset: u64,
    pub len: u64,
    /// BEP 47 padding 文件：不下载、不落盘，读出来恒为 0。
    pub padding: bool,
}

impl GeoFile {
    fn end(&self) -> u64 {
        self.offset.saturating_add(self.len)
    }
}

/// 一个 piece 与某个文件相交的那一段（文件内偏移）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileSpan {
    pub file: u32,
    pub start: u64,
    pub end: u64,
}

/// 种子的字节空间几何。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TorrentGeometry {
    piece_length: u64,
    total_pieces: u32,
    files: Vec<GeoFile>,
}

impl TorrentGeometry {
    /// 由 piece 长度、piece 总数与文件表构造；文件偏移必须按下标非递减、且不越出 piece 空间，否则 `None`。
    #[must_use]
    pub fn new(piece_length: u64, total_pieces: u32, files: Vec<GeoFile>) -> Option<Self> {
        if piece_length == 0 || total_pieces == 0 {
            return None;
        }
        let space = piece_length.checked_mul(u64::from(total_pieces))?;
        let mut last = 0u64;
        for file in &files {
            let end = file.offset.checked_add(file.len)?;
            if file.offset < last || end > space {
                return None;
            }
            last = file.offset;
        }
        Some(Self {
            piece_length,
            total_pieces,
            files,
        })
    }

    #[must_use]
    pub fn piece_length(&self) -> u64 {
        self.piece_length
    }

    #[must_use]
    pub fn total_pieces(&self) -> u32 {
        self.total_pieces
    }

    #[must_use]
    pub fn files(&self) -> &[GeoFile] {
        &self.files
    }

    #[must_use]
    pub fn file(&self, idx: u32) -> Option<&GeoFile> {
        self.files.get(usize::try_from(idx).ok()?)
    }

    /// 覆盖文件 `file` 内 `[start, end)` 的 piece 区间；区间为空（或文件不存在）时为空区间。
    #[must_use]
    pub fn pieces_of(&self, file: u32, start: u64, end: u64) -> Range<u32> {
        let Some(geo) = self.file(file) else {
            return 0..0;
        };
        let end = end.min(geo.len);
        if start >= end {
            return 0..0;
        }
        let abs_start = geo.offset + start;
        let abs_end = geo.offset + end;
        let first = abs_start / self.piece_length;
        let last = (abs_end - 1) / self.piece_length;
        let clamp = |piece: u64| {
            u32::try_from(piece).map_or(self.total_pieces, |p| p.min(self.total_pieces))
        };
        clamp(first)..clamp(last.saturating_add(1))
    }

    /// piece `piece` 与各个非空文件相交的段（按文件下标升序；padding 文件也列出，由调用方决定怎么处理）。
    #[must_use]
    pub fn piece_spans(&self, piece: u32) -> Vec<FileSpan> {
        if piece >= self.total_pieces {
            return Vec::new();
        }
        let piece_start = u64::from(piece) * self.piece_length;
        let piece_end = piece_start + self.piece_length;
        // 文件偏移非递减、互不重叠：第一个末尾越过 piece 起点的文件之后，相交的文件是连续的一段。
        let first = self.files.partition_point(|file| file.end() <= piece_start);
        self.files
            .iter()
            .enumerate()
            .skip(first)
            .take_while(|(_, file)| file.offset < piece_end)
            .filter(|(_, file)| file.len > 0)
            .filter_map(|(idx, file)| {
                let start = piece_start.max(file.offset);
                let end = piece_end.min(file.end());
                if start >= end {
                    return None;
                }
                Some(FileSpan {
                    file: u32::try_from(idx).ok()?,
                    start: start - file.offset,
                    end: end - file.offset,
                })
            })
            .collect()
    }

    /// 文件内偏移 `offset` 所在的种子 piece 及其在 piece 内的偏移。
    #[must_use]
    pub fn piece_at(&self, file: u32, offset: u64) -> Option<(u32, u64)> {
        let geo = self.file(file)?;
        let abs = geo.offset.checked_add(offset)?;
        let piece = u32::try_from(abs / self.piece_length).ok()?;
        (piece < self.total_pieces).then_some((piece, abs % self.piece_length))
    }
}

/// 第 `number` 片（从 1 起）在文件内的 `[start, end)`；越界的编号得到空区间。
#[must_use]
pub fn part_range(number: u32, size: u64, part_bytes: u64) -> (u64, u64) {
    let start = u64::from(number.saturating_sub(1))
        .saturating_mul(part_bytes)
        .min(size);
    let end = start.saturating_add(part_bytes).min(size);
    (start, end)
}

/// 文件内偏移 `offset` 落在第几片（从 1 起）、片内偏移多少。
#[must_use]
pub fn part_at(offset: u64, part_bytes: u64) -> Option<(u32, u64)> {
    if part_bytes == 0 {
        return None;
    }
    let number = u32::try_from(offset / part_bytes).ok()?.checked_add(1)?;
    Some((number, offset % part_bytes))
}

/// 文件的分片数（空文件没有分片）。
#[must_use]
pub fn part_count(size: u64, part_bytes: u64) -> u32 {
    if part_bytes == 0 {
        return 0;
    }
    u32::try_from(size.div_ceil(part_bytes)).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(offset: u64, len: u64) -> GeoFile {
        GeoFile {
            offset,
            len,
            padding: false,
        }
    }

    #[test]
    fn pieces_and_spans_agree_across_file_boundaries() {
        // piece 10 字节；文件 a 25 字节、空文件、文件 b 12 字节：piece 2 横跨 a 的尾巴与 b 的开头。
        let geo = TorrentGeometry::new(10, 4, vec![file(0, 25), file(25, 0), file(25, 12)])
            .expect("geometry");
        assert_eq!(geo.pieces_of(0, 0, 25), 0..3);
        assert_eq!(geo.pieces_of(2, 0, 12), 2..4);
        assert_eq!(geo.pieces_of(2, 5, 6), 3..4);
        assert_eq!(geo.pieces_of(1, 0, 0), 0..0);
        assert_eq!(
            geo.piece_spans(2),
            vec![
                FileSpan {
                    file: 0,
                    start: 20,
                    end: 25
                },
                FileSpan {
                    file: 2,
                    start: 0,
                    end: 5
                },
            ]
        );
        assert_eq!(
            geo.piece_spans(3),
            vec![FileSpan {
                file: 2,
                start: 5,
                end: 12
            }]
        );
        assert!(geo.piece_spans(4).is_empty());
        assert_eq!(geo.piece_at(2, 7), Some((3, 2)));
    }

    #[test]
    fn aligned_v2_layout_leaves_gaps_between_files() {
        // 纯 v2：第二个文件从 piece 边界开始，piece 1 只含文件 a 的尾巴。
        let geo = TorrentGeometry::new(10, 3, vec![file(0, 15), file(20, 5)]).expect("geometry");
        assert_eq!(
            geo.piece_spans(1),
            vec![FileSpan {
                file: 0,
                start: 10,
                end: 15
            }]
        );
        assert_eq!(geo.pieces_of(1, 0, 5), 2..3);
    }

    #[test]
    fn rejects_files_out_of_order_or_beyond_the_piece_space() {
        assert!(TorrentGeometry::new(10, 2, vec![file(10, 5), file(0, 5)]).is_none());
        assert!(TorrentGeometry::new(10, 2, vec![file(0, 21)]).is_none());
        assert!(TorrentGeometry::new(0, 2, vec![file(0, 1)]).is_none());
    }

    #[test]
    fn part_numbering_matches_multipart_convention() {
        assert_eq!(part_range(1, 25, 10), (0, 10));
        assert_eq!(part_range(3, 25, 10), (20, 25));
        assert_eq!(part_range(4, 25, 10), (25, 25));
        assert_eq!(part_at(19, 10), Some((2, 9)));
        assert_eq!(part_count(25, 10), 3);
        assert_eq!(part_count(0, 10), 0);
    }
}
