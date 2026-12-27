//! 并发爬升、冻结与软探测判定。

use super::split::MIN_SPLIT_BYTES;
use crate::segment_advisor::SEGMENT_HARD_CAP;

// ---------------------------------------------------------------------------
// 渐进启动 / 自适应连接调度
// ---------------------------------------------------------------------------
// `initial_segment_count` 的语义是【最大连接数上限】而非启动并发：coordinator
// 从 RAMP_INITIAL_WORKERS 条连接起步，每个评估窗口测一次总吞吐，健康（稳定
// 206、无 403/429、吞吐仍有增益）则倍增额度直至上限；扩容后吞吐无增益则冻结
// 在当前规模（找到服务器/链路的实际并发甜点）。分段规划不变——连接数 =
// 存活 worker 数，与预切分段数解耦（段只是 worker 的工作队列）。

/// 启动时的初始并发连接数（ramp-up 起点）。4 条与浏览器对同主机的常规并发
/// 同量级（Chrome 6 条/主机），不会单凭起步触发反多线程风控；从 2 起步要多
/// 一个 2s 评估窗才到 8 条，小文件 / 高 RTT 链路上大半时间都花在爬坡上
/// （实测 GitHub 9.6MB：GD3 起步 8 条 7.5s，FD 起步 2 条 11.3s）。
pub(super) const RAMP_INITIAL_WORKERS: usize = 4;

/// ramp 评估窗口间隔（秒）：每窗口测一次总吞吐，决定扩容/冻结。
pub(super) const RAMP_TICK_SECS: u64 = 2;

/// open-ended 首响应即时放队后的最短完整评估窗（毫秒）。
/// 短于此时长的 tick 只做槽位对账 + 按额度补队，跳过吞吐采样/评估/shrink/
/// 扩容，且不推进 `ramp_last_*` 窗口边界——保证下个整窗测速干净。
pub(super) const RAMP_MIN_EVAL_WINDOW_MS: u128 = 500;

/// 软冻结冷却：Freeze 后等待此数量的完整 ramp tick（× [`RAMP_TICK_SECS`]）
/// 再发起 +1 试探。15 × 2s ≈ 30s，足以让瞬时噪声谷过去，又不会把一次
/// 误冻结钉死到任务结束。
pub(super) const RAMP_SOFT_PROBE_COOLDOWN_TICKS: u32 = 15;

/// 单次 Soft 生命周期内最多 +1 试探次数。两次失败即升 Hard——持续无增益
/// 说明当前规模已是甜点，再探只会空烧连接建立开销。
pub(super) const RAMP_SOFT_PROBE_MAX_ATTEMPTS: u32 = 2;

/// 整任务累计软试探次数上限（跨多次进 Soft）。6 次 × 平均冷却覆盖约数分钟
/// 量级的再探预算；超额后 Freeze 直接进 Hard，防止长任务反复软解冻抖动。
pub(super) const RAMP_SOFT_PROBE_TASK_BUDGET: u32 = 6;

/// hint 解封天花板：在无负面域名 cap、且存在正面 hint 时，允许把 `worker_cap`
/// 抬到 `hint × 2`（下一档探索空间），但仍受此平台上限与 [`SEGMENT_HARD_CAP`] 钳制。
/// 移动端连接/电量更敏感，上限减半；桌面端封顶 64（自动探索不进入高风险区间）。
/// 证据门槛：仅当调用方显式允许（用户 Auto 默认档）且无未过期负面 cap 时生效；
/// ramp 的 IMPROVE/Collapse/reject 反馈闭环全额保留，解封只放宽天花板不跳过评估。
#[cfg(any(target_os = "android", target_os = "ios"))]
pub(super) const HINT_UNCAP_MAX: usize = 32;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(super) const HINT_UNCAP_MAX: usize = 64;

/// 扩容有效判据：扩容后窗口吞吐 >= 扩容前吞吐 × 此系数才继续扩容，
/// 否则冻结（新增连接没有带来净收益，继续加只会触发服务器风控）。
pub(super) const RAMP_IMPROVE_FACTOR: f64 = 1.05;

/// 扩容崩塌判据：扩容后窗口吞吐 < 扩容前吞吐 × 此系数，说明服务器对新增
/// 连接施加了惩罚性限速（按连接均分带宽并压低单连接速率）。此时仅冻结是
/// 不够的——被惩罚的规模会一直跑到任务结束。处置：回滚到扩容前规模（多余
/// worker 完成当前段后自然退休，进行中的连接绝不取消），并把回滚后的规模
/// 记入域名连接上限缓存，同域名后续任务直接以该值起步。
/// 0.5 的余量足够宽：正常网络抖动极少让 2s 窗口吞吐腰斩，而惩罚型限速的
/// 跌幅通常是数量级级别（实测 59 MB/s -> 2 MB/s）。
pub(super) const RAMP_COLLAPSE_FACTOR: f64 = 0.5;

/// 冻结/到顶后的持续劣化收缩：以任务内观察到的峰值窗口吞吐为参照，连续
/// 此数量的评估窗口吞吐 < 峰值 × [`RAMP_COLLAPSE_FACTOR`] 时，把连接额度
/// 乘性减半（下限 1）。覆盖「起步规模就已触发服务器惩罚」的场景——此时
/// 从未发生过扩容评估，崩塌回滚判据不可达。收缩只在额度被用满
/// （alive >= allowed）时计数，下载尾声 worker 自然退休导致的吞吐下降
/// 不会误触发。
pub(super) const RAMP_SHRINK_STRIKES: u32 = 2;

/// 持续劣化收缩的验证窗口数：收缩后这么多个完整窗口内，窗口吞吐须有一次超过
/// 收缩时吞吐 × [`RAMP_IMPROVE_FACTOR`]，否则判定劣化来自链路噪声（代理抖动、
/// 共享带宽）而非服务器对连接数的惩罚——撤销收缩并在本任务内停用该机制。
pub(super) const RAMP_SHRINK_EVAL_WINDOWS: u32 = 2;

/// 峰值吞吐参照的每窗口衰减系数：约 70 个窗口（2 分钟出头）半衰。
/// 让持续劣化收缩的参照系跟随近期真实速度，而非被启动瞬间的突发窗口
/// （页缓存命中、链路 burst）永久钉死；对 2 窗口（4s）内完成的惩罚检测
/// 影响 < 2%。
pub(super) const RAMP_PEAK_DECAY: f64 = 0.99;

/// 扩容评估结论：扩容后的窗口吞吐相对扩容前的三档判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RampVerdict {
    /// 有净增益（> 扩容前 × [`RAMP_IMPROVE_FACTOR`]），可继续扩容。
    Improved,
    /// 无净增益，冻结在当前规模。
    Freeze,
    /// 崩塌（< 扩容前 × [`RAMP_COLLAPSE_FACTOR`]），回滚到扩容前规模。
    Collapse,
}

/// ramp 冻结状态：Active 允许正常倍增扩容；Soft 冷却后可 +1 试探；Hard 永久停扩。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FreezeState {
    /// 未冻结，可走正常倍增扩容路径。
    Active,
    /// 扩容无增益后的软冻结：冷却 `cooldown` 个完整 tick 后可发起有限次 +1 试探。
    Soft {
        ticks_waited: u32,
        cooldown: u32,
        attempts: u32,
    },
    /// 硬冻结：reject / conn_sensitive / Collapse / 试探预算耗尽——本任务不再扩容。
    Hard,
}

/// 三档判定本体。边界语义：吞吐前后同为 0（服务器停滞）落入 Freeze——
/// 绝不因"没有变差"而对停滞服务器继续打满并发；恰在崩塌线上（等于
/// 扩容前 × 崩塌系数）判 Freeze 而非 Collapse，回滚只留给明确的惩罚信号。
pub(super) fn ramp_verdict(pre_grow_bps: f64, current_bps: f64) -> RampVerdict {
    if current_bps > pre_grow_bps * RAMP_IMPROVE_FACTOR {
        RampVerdict::Improved
    } else if current_bps < pre_grow_bps * RAMP_COLLAPSE_FACTOR {
        RampVerdict::Collapse
    } else {
        RampVerdict::Freeze
    }
}

/// 峰值型持续劣化收缩判据：本窗口是否应计一次收缩 strike。
///
/// 仅在【非扩容评估期】（`!awaiting_eval`）、已冻结或额度到顶、额度 >1、存活数
/// 恰等于额度、且吞吐跌破峰值 × [`RAMP_COLLAPSE_FACTOR`] 时成立。尾部由调用点的
/// `!tail` 短路，不在此函数内判定。
pub(super) fn should_shrink(
    throughput: f64,
    peak: f64,
    allowed: usize,
    cap: usize,
    alive: usize,
    frozen: bool,
    awaiting_eval: bool,
) -> bool {
    !awaiting_eval
        && (frozen || allowed >= cap)
        && allowed > 1
        && alive == allowed
        && peak > 0.0
        && throughput < peak * RAMP_COLLAPSE_FACTOR
}

/// hint 解封天花板：在允许解封、无未过期负面 cap、且存在正面 hint 时，
/// 把 `base_cap` 抬到 `hint × 2`（已证实规模的下一档探索空间），并钳在
/// [`HINT_UNCAP_MAX`] 与 [`SEGMENT_HARD_CAP`] 内。
///
/// - `allow == false`（用户显式段数 / 非默认 auto_max）→ 原样返回 `base_cap`。
/// - 负面记录存在时绝不放宽（含 `cap == Some(1)` 的单连接域名）。
/// - ramp 的 IMPROVE / Collapse / reject 反馈闭环全额保留；本函数只抬天花板。
pub(super) fn hint_uncap_ceiling(
    allow: bool,
    negative_cap: Option<i32>,
    hint: Option<i32>,
    base_cap: usize,
) -> usize {
    if !allow || negative_cap.is_some() {
        return base_cap;
    }
    let Some(h) = hint else {
        return base_cap;
    };
    if h <= 0 {
        return base_cap;
    }
    let target = (h as usize)
        .saturating_mul(2)
        .min(HINT_UNCAP_MAX)
        .min(SEGMENT_HARD_CAP as usize);
    if target > base_cap { target } else { base_cap }
}

/// 任务内解封的线性度门槛：一次扩容让吞吐增幅 ≥ 连接增幅 × 该值，才认定瓶颈
/// 是单连接速率（与 Ghost Downloader 自动提速的 0.8 判据同口径）。
pub(super) const RAMP_UNCAP_LINEARITY: f64 = 0.8;

/// 任务内解封：额度刚升到天花板 `cap`，而这次 `pre_workers → workers` 的扩容
/// 带来接近线性的增益——按连接限速的 CDN / 远程代理链路上，再多的连接仍在兑现
/// 带宽，把天花板翻倍继续爬升（同 hint 解封钳在 [`HINT_UNCAP_MAX`]）。带宽已饱和
/// 时增益远低于线性，天花板不动。剩余字节不足以喂饱翻倍后的连接（每条至少
/// 2 × [`MIN_SPLIT_BYTES`]）时不解封。允许条件与 [`hint_uncap_ceiling`] 相同。
#[allow(clippy::too_many_arguments)]
pub(super) fn in_task_uncap_ceiling(
    allow: bool,
    negative_cap: Option<i32>,
    cap: usize,
    pre_workers: usize,
    workers: usize,
    pre_bps: f64,
    bps: f64,
    remaining: i64,
) -> usize {
    if !allow || negative_cap.is_some() || workers < cap || pre_workers == 0 {
        return cap;
    }
    if workers <= pre_workers || !(pre_bps > 0.0 && bps.is_finite()) {
        return cap;
    }
    let conn_gain = workers as f64 / pre_workers as f64 - 1.0;
    let rate_gain = bps / pre_bps - 1.0;
    if rate_gain < conn_gain * RAMP_UNCAP_LINEARITY {
        return cap;
    }
    let target = cap
        .saturating_mul(2)
        .min(HINT_UNCAP_MAX)
        .min(SEGMENT_HARD_CAP as usize);
    let fed = target as i64 * 2 * MIN_SPLIT_BYTES;
    if target > cap && remaining >= fed {
        target
    } else {
        cap
    }
}

/// 软冻结 +1 试探是否就绪（完整 tick 守卫，不含 awaiting 消费）。
/// 尾部 / 串行 / 连接敏感 / 拒绝 / 额度未用满 / 已到顶 / 任务试探预算耗尽
/// 任一成立即否——结构上保证 tail 短路试探。
#[allow(clippy::too_many_arguments)]
pub(super) fn soft_probe_ready(
    freeze: FreezeState,
    tail: bool,
    range_ok: bool,
    serial_mode: bool,
    conn_sensitive: bool,
    reject_strikes: u32,
    alive: usize,
    allowed: usize,
    worker_cap: usize,
    task_probes_used: u32,
) -> bool {
    let FreezeState::Soft {
        ticks_waited,
        cooldown,
        attempts,
    } = freeze
    else {
        return false;
    };
    ticks_waited >= cooldown
        && attempts < RAMP_SOFT_PROBE_MAX_ATTEMPTS
        && !tail
        && range_ok
        && !serial_mode
        && !conn_sensitive
        && reject_strikes == 0
        && alive >= allowed
        && allowed < worker_cap
        && task_probes_used < RAMP_SOFT_PROBE_TASK_BUDGET
}

/// 试探窗评估转移：返回 `(下一冻结态, 是否回滚到 pre_grow)`。
///
/// **红线**：本函数不含任何域名缓存写入分支——试探窗的 Freeze/Collapse
/// 均不记 `record_domain_conn_cap`；写缓存只存在于非试探 Collapse 臂。
pub(super) fn soft_probe_eval_transition(
    verdict: RampVerdict,
    attempts: u32,
    cooldown: u32,
) -> (FreezeState, bool) {
    match verdict {
        RampVerdict::Improved => (FreezeState::Active, false),
        RampVerdict::Freeze => {
            let next_attempts = attempts.saturating_add(1);
            if next_attempts >= RAMP_SOFT_PROBE_MAX_ATTEMPTS {
                (FreezeState::Hard, true)
            } else {
                (
                    FreezeState::Soft {
                        ticks_waited: 0,
                        cooldown: cooldown.saturating_mul(2),
                        attempts: next_attempts,
                    },
                    true,
                )
            }
        }
        // 试探窗崩塌 ≠ 真 Collapse：回滚 + Hard，绝不写域名缓存。
        RampVerdict::Collapse => (FreezeState::Hard, true),
    }
}

/// 正常扩容路径收到 Freeze 裁决后的下一状态。
/// 任务软试探预算已耗尽时直接 Hard，否则进入初始 Soft 冷却。
pub(super) fn freeze_verdict_next_state(task_probes_used: u32) -> FreezeState {
    if task_probes_used >= RAMP_SOFT_PROBE_TASK_BUDGET {
        FreezeState::Hard
    } else {
        FreezeState::Soft {
            ticks_waited: 0,
            cooldown: RAMP_SOFT_PROBE_COOLDOWN_TICKS,
            attempts: 0,
        }
    }
}

/// 限速器饱和判据：本窗口吞吐至少达到适用限速的该比例才算被限速器钳住。
/// 令牌耗尽的偶发等待（刚改限速、尾部微段）不足以说明样本受限速器支配。
pub(super) const LIMITER_SATURATION_FLOOR: f64 = 0.5;
