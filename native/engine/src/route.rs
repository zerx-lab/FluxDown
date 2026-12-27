//! `tasks.auto_route` 的 wire 标签（任务详情「链路」行的事实源）。空串 = 任务尚未
//! 启动过，或出口 client 构建失败退回全局直连（不对路由做声明）。
//!
//! 代理类标签带候选来源后缀 `:system`（系统代理检测）/ `:manual`（手动
//! 字段回退），UI 通用解析后缀展示「最终用的是谁」；无后缀的裸标签是
//! 旧库存量值，语义不变。非 Auto 的 `global:*` / `task:*` / `bt:*` 标签只做展示与
//! 日志，不参与 Auto 换路（[`route_of_label`](super::route_of_label) 对它们返回 `None`）。

use crate::route;

/// Auto 直连（默认路径，未探索任何备选路径）。
pub const DIRECT: &str = "direct";
/// 备选代理路径已被实测，直连仍是主导路径。
pub const DIRECT_SAMPLED: &str = "direct:sampled";
/// 代理路径 validator 不一致被踢除（完整性优先），直连主导。
pub const DIRECT_PINNED: &str = "direct:pinned";
/// 代理失败后自动回退直连。
pub const DIRECT_FAILOVER: &str = "direct:failover";
/// 运行中实测使代理路径成为主导路径。
pub const PROXY_SAMPLED: &str = "proxy:sampled";
/// 起飞时按跨任务先验直接走代理。
pub const PROXY_CACHED: &str = "proxy:cached";
/// 直连失败后经代理自动换路重试。
pub const PROXY_FAILOVER: &str = "proxy:failover";
/// 带来源后缀的代理标签（base × {system,manual}，全部静态）。
pub const PROXY_SAMPLED_SYSTEM: &str = "proxy:sampled:system";
pub const PROXY_SAMPLED_MANUAL: &str = "proxy:sampled:manual";
pub const PROXY_CACHED_SYSTEM: &str = "proxy:cached:system";
pub const PROXY_CACHED_MANUAL: &str = "proxy:cached:manual";
pub const PROXY_FAILOVER_SYSTEM: &str = "proxy:failover:system";
pub const PROXY_FAILOVER_MANUAL: &str = "proxy:failover:manual";
/// 站点规则决定任务出口，实际直连（`direct` 动作、`system` 未检测到代理、
/// `manual` 未配置）。
pub const RULE_DIRECT: &str = "rule:direct";
/// 站点规则决定任务出口，经系统代理。
pub const RULE_SYSTEM: &str = "rule:system";
/// 站点规则决定任务出口，经手动代理。
pub const RULE_MANUAL: &str = "rule:manual";
/// 站点规则决定任务出口，经规则自带的自定义代理。
pub const RULE_CUSTOM: &str = "rule:custom";
/// 全局「不使用代理」，或手动 / 系统模式下没有可用代理（手动字段不全、系统未
/// 检测到代理、系统 PAC 结论 DIRECT）。
pub const GLOBAL_DIRECT: &str = "global:direct";
/// 全局代理生效，但本链接命中直连名单（用户例外列表 / 系统例外 / 环回）。
pub const GLOBAL_BYPASS: &str = "global:bypass";
/// 全局手动代理。
pub const GLOBAL_MANUAL: &str = "global:manual";
/// 全局系统代理（静态代理）。
pub const GLOBAL_SYSTEM: &str = "global:system";
/// 全局系统代理模式下按系统 PAC 脚本选中的代理。
pub const GLOBAL_PAC: &str = "global:pac";
/// 任务级专属代理（任务属性里填写的代理地址）。
pub const TASK_PROXY: &str = "task:proxy";
/// 任务级代理实际直连（`direct://`，或 `system://` 但未检测到系统代理）。
pub const TASK_DIRECT: &str = "task:direct";
/// BT 会话直连（未开启 BT 代理，或开启了但没有可用的代理服务器）。
pub const BT_DIRECT: &str = "bt:direct";
/// BT 仅 tracker 与 HTTP 源走代理（对端 / DHT 直连），带来源后缀。
pub const BT_TRACKERS_MANUAL: &str = "bt:trackers:manual";
pub const BT_TRACKERS_SYSTEM: &str = "bt:trackers:system";
/// BT 全部流量走代理（含对端连接与 DHT），带来源后缀。
pub const BT_ALL_MANUAL: &str = "bt:all:manual";
pub const BT_ALL_SYSTEM: &str = "bt:all:system";
/// 协议代理覆盖（设置页「代理 · 按下载协议」）决定出口，实际直连（`direct://`）。
pub const PROTOCOL_DIRECT: &str = "protocol:direct";
/// 协议代理覆盖决定出口，经覆盖里配置的代理（HTTP 家族任务，或 BT 会话）。
pub const PROTOCOL_PROXY: &str = "protocol:proxy";

/// 是否为站点规则标签（Auto 故障转移等 Auto 专属逻辑必须跳过这类任务）。
pub fn is_rule_label(label: &str) -> bool {
    label.starts_with("rule:")
}

/// 代理基础标签 + 候选来源 → 带后缀标签（非代理基础标签原样返回）。
pub fn with_source(base: &'static str, source: CandidateSource) -> &'static str {
    match (base, source) {
        (PROXY_SAMPLED, CandidateSource::System) => PROXY_SAMPLED_SYSTEM,
        (PROXY_SAMPLED, CandidateSource::ManualFields) => PROXY_SAMPLED_MANUAL,
        (PROXY_CACHED, CandidateSource::System) => PROXY_CACHED_SYSTEM,
        (PROXY_CACHED, CandidateSource::ManualFields) => PROXY_CACHED_MANUAL,
        (PROXY_FAILOVER, CandidateSource::System) => PROXY_FAILOVER_SYSTEM,
        (PROXY_FAILOVER, CandidateSource::ManualFields) => PROXY_FAILOVER_MANUAL,
        _ => base,
    }
}

/// 任意代理标签 → failover 变体（保留来源后缀；非代理标签原样返回）。
pub fn to_failover(label: &'static str) -> &'static str {
    if !label.starts_with("proxy") {
        return label;
    }
    if label.ends_with(":system") {
        PROXY_FAILOVER_SYSTEM
    } else if label.ends_with(":manual") {
        PROXY_FAILOVER_MANUAL
    } else {
        PROXY_FAILOVER
    }
}

/// Auto 候选代理的来源（决定 wire 标签后缀，供 UI 展示「最终用的是谁」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CandidateSource {
    /// 系统代理检测命中（Windows 注册表等）。
    System,
    /// 用户在设置中填写的手动代理地址。
    ManualFields,
}

/// 任务的一条下载路径（多路径池内每个槽位归属其一）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RoutePath {
    /// 直连（SYS 槽位或多 CDN 钉定节点）。
    Direct,
    /// 经指定来源的候选代理。
    Proxy(CandidateSource),
    /// 出口绑定到指定网卡（OS 接口索引）的直连额外链路（多网卡聚合，见
    /// [`crate::multi_nic`]）。与其它路径容量独立，派工按独立容量均衡。
    Link(u32),
}

impl RoutePath {
    /// 路径作为「主导链路」时的采样标签（运行中由实测转为主导）。网卡链路
    /// 本质是直连，与 Auto 多路径互斥（manager 保证），按直连归类。
    #[must_use]
    pub fn sampled_label(self) -> &'static str {
        match self {
            Self::Direct | Self::Link(_) => route::DIRECT_SAMPLED,
            Self::Proxy(source) => route::with_source(route::PROXY_SAMPLED, source),
        }
    }

    /// 是否多网卡聚合的额外链路。
    #[must_use]
    pub fn is_link(self) -> bool {
        matches!(self, Self::Link(_))
    }
}
