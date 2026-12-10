//! 分片映射：文件字节区间 <-> 与服务端同口径的 part number。
//!
//! 分片大小按文件定（[`part_bytes`]，与 FluxCloud `part_bytes` 同一个公式；租约里的 `partBytes` 优先）：
//! part number 从 1 起，第 `n` 片覆盖 `[(n-1)*part_bytes, min(n*part_bytes, size))`（[`part_range`]，与 BT
//! 窗口存储按分片落盘用的是同一组函数）。公式里的下限生产恒为 [`MIN_PART_BYTES`]，由调用方传入；只有集成测试
//! 会把它调小，用小文件演练多分片。空文件没有分片：worker 不为它签名、不上传，服务端在收尾时直接落定。

pub use fluxdown_engine::bt_window::geometry::{part_count, part_range};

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
}
