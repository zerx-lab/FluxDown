//! 心跳里的系统指标：网卡累计收发字节（进程启动以来）与磁盘剩余。

use std::path::Path;

/// 解析 `/proc/net/dev`：累加所有非回环网卡的 `(rx_bytes, tx_bytes)`。
#[must_use]
pub fn parse_proc_net_dev(text: &str) -> (u64, u64) {
    text.lines()
        .filter_map(|line| line.split_once(':'))
        .filter(|(name, _)| name.trim() != "lo")
        .fold((0u64, 0u64), |(rx, tx), (_, counters)| {
            let fields: Vec<u64> = counters
                .split_whitespace()
                .map(|field| field.parse::<u64>().unwrap_or(0))
                .collect();
            // 列：rx bytes 为第 0 列，tx bytes 为第 8 列。
            (
                rx.saturating_add(fields.first().copied().unwrap_or(0)),
                tx.saturating_add(fields.get(8).copied().unwrap_or(0)),
            )
        })
}

/// 网卡累计计数，相对进程启动时的基线。
#[derive(Clone, Copy, Debug)]
pub struct NetCounters {
    base_rx: u64,
    base_tx: u64,
}

impl NetCounters {
    fn read() -> (u64, u64) {
        match std::fs::read_to_string("/proc/net/dev") {
            Ok(text) => parse_proc_net_dev(&text),
            Err(_) => (0, 0),
        }
    }

    /// 记录基线（进程启动时调用一次）。
    #[must_use]
    pub fn start() -> Self {
        let (base_rx, base_tx) = Self::read();
        Self { base_rx, base_tx }
    }

    /// 进程启动以来的累计 `(rx, tx)`；非 Linux 恒为 0。
    #[must_use]
    pub fn since_start(&self) -> (u64, u64) {
        let (rx, tx) = Self::read();
        (
            rx.saturating_sub(self.base_rx),
            tx.saturating_sub(self.base_tx),
        )
    }
}

/// 目录所在文件系统的剩余字节；探测失败为 `None`。
pub async fn disk_free_checked(dir: &Path) -> Option<u64> {
    fluxdown_engine::disk_space::available_space_checked(dir.to_path_buf()).await
}

/// 心跳上报用：探测失败按 0。
pub async fn disk_free(dir: &Path) -> u64 {
    disk_free_checked(dir).await.unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo: 1000 10 0 0 0 0 0 0 2000 10 0 0 0 0 0 0
  eth0: 5000 50 0 0 0 0 0 0 7000 40 0 0 0 0 0 0
  eth1: 300 5 0 0 0 0 0 0 100 2 0 0 0 0 0 0
";

    #[test]
    fn loopback_is_excluded_and_interfaces_are_summed() {
        assert_eq!(parse_proc_net_dev(SAMPLE), (5300, 7100));
    }

    #[test]
    fn garbage_input_yields_zero() {
        assert_eq!(parse_proc_net_dev("not a proc file"), (0, 0));
    }
}
