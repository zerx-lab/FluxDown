//! 分片映射：文件字节区间 <-> 与服务端同口径的 part number，以及「哪些分片的字节已经全部落盘」。
//!
//! 分片大小按文件定（[`part_bytes`]，与 FluxCloud `part_bytes` 同一个公式；租约里的 `partBytes` 优先）：
//! part number 从 1 起，第 `n` 片覆盖 `[(n-1)*part_bytes, min(n*part_bytes, size))`。
//! 公式里的下限生产恒为 [`MIN_PART_BYTES`]，由调用方传入；只有集成测试会把它调小，用小文件演练多分片。
//! 空文件没有分片：worker 不为它签名、不上传，服务端在收尾时直接落定。
//!
//! 引擎对 HTTP 是多段并发写、对 BT 是乱序校验落片，所以「已落盘」用区间集合表达，
//! 分片只要被区间集合完整覆盖就能上传，与到达顺序无关。

use std::collections::BTreeMap;

const MIB: u64 = 1024 * 1024;

/// 分片大小下限。
pub const MIN_PART_BYTES: u64 = 16 * MIB;
/// 对象存储单个 multipart 最多允许的分片数。
pub const MAX_PARTS: u64 = 10_000;

/// 文件的分片大小：`max(floor, round_up(ceil(size / 10000), 1 MiB))`，保证分片数不超过 10 000。
/// 生产的 `floor` 是 [`MIN_PART_BYTES`]（16 MiB）。
#[must_use]
pub fn part_bytes(size: u64, floor: u64) -> u64 {
    let per_part = size.div_ceil(MAX_PARTS);
    per_part
        .div_ceil(MIB)
        .saturating_mul(MIB)
        .max(floor.max(MIB))
}

/// 租约给出的分片大小；缺省 / 不合理（小于 1 MiB）时按公式算。
#[must_use]
pub fn effective_part_bytes(leased: Option<u64>, size: u64, floor: u64) -> u64 {
    leased
        .filter(|value| *value >= MIB)
        .unwrap_or_else(|| part_bytes(size, floor))
}

/// 文件分片数（空文件为 0）。
#[must_use]
pub fn part_count(size: u64, part_bytes: u64) -> u32 {
    u32::try_from(size.div_ceil(part_bytes.max(1))).unwrap_or(u32::MAX)
}

/// 分片 `number` 在文件里的半开区间 `[start, end)`。
#[must_use]
pub fn part_range(number: u32, size: u64, part_bytes: u64) -> (u64, u64) {
    let start = u64::from(number.saturating_sub(1)).saturating_mul(part_bytes);
    let start = start.min(size);
    let end = start.saturating_add(part_bytes).min(size);
    (start, end)
}

/// 已落盘字节区间的并集（半开区间，自动合并相邻 / 重叠）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Coverage {
    /// `start -> end`，互不相交且不相邻。
    ranges: BTreeMap<u64, u64>,
}

impl Coverage {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 并入 `[start, end)`。
    pub fn add(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        let mut new_start = start;
        let mut new_end = end;
        // 所有与 [start, end] 相交或相邻的区间都并进来。
        let touching: Vec<u64> = self
            .ranges
            .range(..=end)
            .filter(|(_, range_end)| **range_end >= start)
            .map(|(range_start, _)| *range_start)
            .collect();
        for key in touching {
            if let Some(range_end) = self.ranges.remove(&key) {
                new_start = new_start.min(key);
                new_end = new_end.max(range_end);
            }
        }
        self.ranges.insert(new_start, new_end);
    }

    /// `[start, end)` 是否被完整覆盖；空区间恒为真。
    #[must_use]
    pub fn covers(&self, start: u64, end: u64) -> bool {
        if start >= end {
            return true;
        }
        self.ranges
            .range(..=start)
            .next_back()
            .is_some_and(|(_, range_end)| *range_end >= end)
    }

    /// 从 0 开始连续覆盖的长度。
    #[must_use]
    pub fn prefix(&self) -> u64 {
        match self.ranges.iter().next() {
            Some((0, end)) => *end,
            _ => 0,
        }
    }

    /// 覆盖的总字节数。
    #[must_use]
    pub fn total(&self) -> u64 {
        self.ranges.iter().map(|(start, end)| end - start).sum()
    }
}

/// 现在可以上传的分片：被覆盖完整、尚未上传、也不在传输中，升序。空文件没有分片。
#[must_use]
pub fn ready_parts(
    coverage: &Coverage,
    size: u64,
    part_bytes: u64,
    is_done: impl Fn(u32) -> bool,
    is_inflight: impl Fn(u32) -> bool,
) -> Vec<u32> {
    (1..=part_count(size, part_bytes))
        .filter(|number| !is_done(*number) && !is_inflight(*number))
        .filter(|number| {
            let (start, end) = part_range(*number, size, part_bytes);
            coverage.covers(start, end)
        })
        .collect()
}

/// 种子文件在种子字节流里的位置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TorrentSpan {
    pub offset: u64,
    pub size: u64,
}

/// 把 have 位图（librqbit 快速恢复格式：第 `i` 片 = 第 `i / 8` 字节的 `0x80 >> (i % 8)` 位）
/// 折算成每个文件内部的已落盘区间。`files` 下标对齐返回值；跨文件的片只把落在本文件内的一段计入。
#[must_use]
pub fn file_coverage_from_pieces(
    piece_length: u64,
    files: &[TorrentSpan],
    have: &[u8],
) -> Vec<Coverage> {
    files
        .iter()
        .map(|file| {
            let mut coverage = Coverage::new();
            if piece_length == 0 || file.size == 0 {
                return coverage;
            }
            let first = file.offset / piece_length;
            let last = (file.offset + file.size - 1) / piece_length;
            for piece in first..=last {
                let Ok(index) = usize::try_from(piece) else {
                    break;
                };
                let have_it = have
                    .get(index / 8)
                    .is_some_and(|byte| byte & (0x80 >> (index % 8)) != 0);
                if !have_it {
                    continue;
                }
                let piece_start = piece * piece_length;
                let piece_end = piece_start + piece_length;
                let start = piece_start.max(file.offset) - file.offset;
                let end = piece_end.min(file.offset + file.size) - file.offset;
                coverage.add(start, end);
            }
            coverage
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn part_mapping_is_one_based_and_aligned_to_the_part_size() {
        let p = MIN_PART_BYTES;
        assert_eq!(part_count(0, p), 0, "空文件没有分片");
        assert_eq!(part_count(1, p), 1);
        assert_eq!(part_count(p, p), 1);
        assert_eq!(part_count(p + 1, p), 2);
        assert_eq!(part_range(1, 40 * MIB, p), (0, 16 * MIB));
        assert_eq!(part_range(3, 40 * MIB, p), (32 * MIB, 40 * MIB));
        assert_eq!(part_range(1, 0, p), (0, 0));
        assert_eq!(part_range(2, 40 * MIB, 32 * MIB), (32 * MIB, 40 * MIB));
    }

    #[test]
    fn part_size_follows_the_shared_formula_and_never_exceeds_10000_parts() {
        let floor = MIN_PART_BYTES;
        assert_eq!(part_bytes(0, floor), 16 * MIB);
        assert_eq!(part_bytes(1, floor), 16 * MIB);
        // 156.25 GiB 恰好 10 000 个 16 MiB 分片：公式仍给 16 MiB。
        assert_eq!(part_bytes(10_000 * 16 * MIB, floor), 16 * MIB);
        // 再多 1 字节就必须放大到 17 MiB（向上取整到 MiB）。
        assert_eq!(part_bytes(10_000 * 16 * MIB + 1, floor), 17 * MIB);
        // 1 TiB：ceil(1 TiB / 10000) = 109 951 163 字节 -> 105 MiB。
        let tib = 1024 * 1024 * MIB;
        assert_eq!(part_bytes(tib, floor), 105 * MIB);
        for size in [1, 16 * MIB, tib, 5 * tib, u64::MAX / 2] {
            let p = part_bytes(size, floor);
            assert_eq!(p % MIB, 0);
            assert!(u64::from(part_count(size, p)) <= MAX_PARTS, "size={size}");
        }
        // 调小下限（集成测试用）：1 MiB 起步，仍按 MiB 取整、不低于 1 MiB。
        assert_eq!(part_bytes(5 * MIB, MIB), MIB);
        assert_eq!(part_bytes(5 * MIB, 0), MIB);
    }

    #[test]
    fn leased_part_size_wins_but_nonsense_falls_back_to_the_formula() {
        let floor = MIN_PART_BYTES;
        assert_eq!(
            effective_part_bytes(Some(32 * MIB), 5 * MIB, floor),
            32 * MIB
        );
        assert_eq!(effective_part_bytes(None, 5 * MIB, floor), 16 * MIB);
        assert_eq!(effective_part_bytes(Some(0), 5 * MIB, floor), 16 * MIB);
        assert_eq!(effective_part_bytes(Some(1), 5 * MIB, floor), 16 * MIB);
        assert_eq!(effective_part_bytes(None, 5 * MIB, MIB), MIB);
    }

    #[test]
    fn coverage_merges_adjacent_and_overlapping_ranges() {
        let mut coverage = Coverage::new();
        coverage.add(10, 20);
        coverage.add(30, 40);
        coverage.add(20, 30);
        assert!(coverage.covers(10, 40));
        assert!(!coverage.covers(9, 40));
        coverage.add(5, 12);
        assert!(coverage.covers(5, 40));
        assert_eq!(coverage.total(), 35);
        assert_eq!(coverage.prefix(), 0);
        coverage.add(0, 5);
        assert_eq!(coverage.prefix(), 40);
    }

    #[test]
    fn out_of_order_http_segments_release_parts_as_they_fill() {
        // 40 MiB 文件分三段并发：最后一段先完成，中间段只写了一半。
        let size = 40 * MIB;
        let mut coverage = Coverage::new();
        let ready = |cov: &Coverage, done: &[u32]| {
            ready_parts(cov, size, MIN_PART_BYTES, |n| done.contains(&n), |_| false)
        };

        coverage.add(32 * MIB, 40 * MIB);
        assert_eq!(ready(&coverage, &[]), vec![3]);

        coverage.add(16 * MIB, 28 * MIB);
        assert_eq!(ready(&coverage, &[]), vec![3]);

        coverage.add(28 * MIB, 32 * MIB);
        assert_eq!(ready(&coverage, &[]), vec![2, 3]);

        coverage.add(0, 15 * MIB);
        assert_eq!(ready(&coverage, &[3]), vec![2]);
        coverage.add(15 * MIB, 16 * MIB);
        assert_eq!(ready(&coverage, &[3]), vec![1, 2]);
    }

    #[test]
    fn inflight_and_done_parts_are_not_offered_again() {
        let mut coverage = Coverage::new();
        coverage.add(0, 32 * MIB);
        let offered = ready_parts(&coverage, 32 * MIB, MIN_PART_BYTES, |n| n == 1, |n| n == 2);
        assert!(offered.is_empty());
    }

    #[test]
    fn empty_file_has_nothing_to_upload() {
        let coverage = Coverage::new();
        assert!(ready_parts(&coverage, 0, MIN_PART_BYTES, |_| false, |_| false).is_empty());
    }

    #[test]
    fn bt_pieces_arriving_out_of_order_map_to_file_parts() {
        // 两个文件：A = 20 MiB（[0, 20MiB)），B = 12 MiB（[20MiB, 32MiB)）；片长 4 MiB，共 8 片。
        let piece = 4 * MIB;
        let files = [
            TorrentSpan {
                offset: 0,
                size: 20 * MIB,
            },
            TorrentSpan {
                offset: 20 * MIB,
                size: 12 * MIB,
            },
        ];
        // 只有第 4..=7 片（偏移 16..32 MiB）到手：A 只有尾部 4 MiB，B 完整。
        let mut have = [0u8; 1];
        for index in 4..8usize {
            have[index / 8] |= 0x80 >> (index % 8);
        }
        let coverage = file_coverage_from_pieces(piece, &files, &have);
        assert!(coverage[0].covers(16 * MIB, 20 * MIB));
        assert!(!coverage[0].covers(0, 16 * MIB));
        // 末片 `[16, 20) MiB` 先到手：第 2 分片不必等第 1 分片就能上传（乱序上传）。
        assert_eq!(
            ready_parts(&coverage[0], 20 * MIB, MIN_PART_BYTES, |_| false, |_| false),
            vec![2]
        );
        assert_eq!(
            ready_parts(&coverage[1], 12 * MIB, MIN_PART_BYTES, |_| false, |_| false),
            vec![1]
        );

        // 补齐第 0..=3 片：A 的第 1 分片随之可用。
        for index in 0..4usize {
            have[index / 8] |= 0x80 >> (index % 8);
        }
        let coverage = file_coverage_from_pieces(piece, &files, &have);
        assert_eq!(
            ready_parts(&coverage[0], 20 * MIB, MIN_PART_BYTES, |_| false, |_| false),
            vec![1, 2]
        );
    }

    #[test]
    fn piece_straddling_two_files_only_counts_its_own_slice() {
        // 片长 8 MiB，文件 A = 5 MiB，文件 B = 11 MiB；第 0 片跨 A 与 B。
        let files = [
            TorrentSpan {
                offset: 0,
                size: 5 * MIB,
            },
            TorrentSpan {
                offset: 5 * MIB,
                size: 11 * MIB,
            },
        ];
        let have = [0x80u8];
        let coverage = file_coverage_from_pieces(8 * MIB, &files, &have);
        assert!(coverage[0].covers(0, 5 * MIB));
        assert!(coverage[1].covers(0, 3 * MIB));
        assert!(!coverage[1].covers(0, 3 * MIB + 1));
    }

    #[test]
    fn short_bitfield_counts_missing_pieces_as_absent() {
        let files = [TorrentSpan {
            offset: 0,
            size: 64 * MIB,
        }];
        let coverage = file_coverage_from_pieces(MIB, &files, &[0xff]);
        assert!(coverage[0].covers(0, 8 * MIB));
        assert!(!coverage[0].covers(0, 9 * MIB));
    }
}
