//! 当前网络是否按流量计费（Windows「按流量计费的连接」、Linux NetworkManager 的 metered）。
//!
//! 只有系统明确报告计费才返回 `true`：未知、查询失败与没有实现的平台一律按不计费处理，
//! 否则自动更新会在这些机器上无声停掉。

/// 同步阻塞，异步调用方需放入 `spawn_blocking`。
pub(crate) fn is_network_metered() -> bool {
    false
}
