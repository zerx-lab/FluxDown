//! 高负载自动限速游戏模式（agent 拥有状态机与系统负载采样，daemon 执行纯内存临时限速）。
//!
//! 仅在独立桌面宿主启用（`available = true`）；headless / 移动端不采样系统负载。
//! 空闲静默：当自动开关关闭、或没有活跃下载/做种传输且当前未处于自动限速时，完全挂起采样定时器，
//! 由 `PreferencesChanged` / `RuntimeStatsChanged` / `set_manual` 事件唤醒；全程零磁盘写入。

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use fluxdown_protocol::method;
use fluxdown_protocol::{
    AgentEvent, AgentPreferencesDto, DaemonEvent, DaemonRuntimeStatsDto,
    GAME_MODE_CPU_THRESHOLD_PREF, GAME_MODE_DEFAULT_CPU_THRESHOLD,
    GAME_MODE_DEFAULT_DOWNLOAD_LIMIT_BYTES, GAME_MODE_DEFAULT_UPLOAD_LIMIT_BYTES,
    GAME_MODE_DOWNLOAD_LIMIT_PREF, GAME_MODE_ENABLED_PREF, GAME_MODE_MAX_CPU_THRESHOLD,
    GAME_MODE_MAX_MEMORY_THRESHOLD, GAME_MODE_MEMORY_THRESHOLD_PREF, GAME_MODE_MIN_CPU_THRESHOLD,
    GAME_MODE_MIN_MEMORY_THRESHOLD, GAME_MODE_UPLOAD_LIMIT_PREF, GameModeReason, GameModeStatusDto,
    ServiceEvent, ThrottleOverrideParams,
};
use serde_json::Value;
use tokio::sync::Notify;
use tokio::sync::broadcast::error::RecvError;
use tokio_util::sync::CancellationToken;

use crate::daemon_client::DaemonClient;
use crate::event_hub::AgentEventHub;
use crate::platform::system_load::{SystemLoadSample, SystemLoadSampler};

/// 系统负载采样间隔（纯内存/procfs，不碰磁盘）。
const SAMPLE_INTERVAL: Duration = Duration::from_secs(2);
/// 连续超过进入阈值达到此时长后自动开启游戏模式。
const ENTER_DELAY: Duration = Duration::from_secs(10);
/// 连续低于退出阈值达到此时长后自动退出游戏模式（防止加载画面反复抖动）。
const EXIT_DELAY: Duration = Duration::from_secs(30);
/// CPU 退出迟滞带（退出阈值 = 进入阈值 - 15%，下限 10%）。
const CPU_HYSTERESIS: u8 = 15;
/// 内存退出迟滞带（退出阈值 = 进入阈值 - 10%，下限 10%）。
const MEMORY_HYSTERESIS: u8 = 10;
/// 判定系统曾挂起/休眠的墙钟跳变阈值。
const RESUME_GAP: Duration = Duration::from_secs(30);
const MONOTONIC_COUNTS_SLEEP: bool = cfg!(windows);

/// 从设备本地偏好解析的游戏模式配置。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GameModeConfig {
    pub enabled: bool,
    pub cpu_threshold: u8,
    pub memory_threshold: u8,
    pub download_limit_bytes: u64,
    pub upload_limit_bytes: u64,
}

impl Default for GameModeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            cpu_threshold: GAME_MODE_DEFAULT_CPU_THRESHOLD,
            memory_threshold: 0,
            download_limit_bytes: GAME_MODE_DEFAULT_DOWNLOAD_LIMIT_BYTES,
            upload_limit_bytes: GAME_MODE_DEFAULT_UPLOAD_LIMIT_BYTES,
        }
    }
}

impl GameModeConfig {
    #[must_use]
    pub fn from_preferences(preferences: &AgentPreferencesDto) -> Self {
        let enabled = preferences
            .values
            .get(GAME_MODE_ENABLED_PREF)
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let cpu_threshold = parse_u8(preferences, GAME_MODE_CPU_THRESHOLD_PREF)
            .map(|v| v.clamp(GAME_MODE_MIN_CPU_THRESHOLD, GAME_MODE_MAX_CPU_THRESHOLD))
            .unwrap_or(GAME_MODE_DEFAULT_CPU_THRESHOLD);
        let memory_threshold = parse_u8(preferences, GAME_MODE_MEMORY_THRESHOLD_PREF)
            .map(|v| {
                if v == 0 {
                    0
                } else {
                    v.clamp(
                        GAME_MODE_MIN_MEMORY_THRESHOLD,
                        GAME_MODE_MAX_MEMORY_THRESHOLD,
                    )
                }
            })
            .unwrap_or(0);
        let download_limit_bytes = parse_u64(preferences, GAME_MODE_DOWNLOAD_LIMIT_PREF)
            .unwrap_or(GAME_MODE_DEFAULT_DOWNLOAD_LIMIT_BYTES);
        let upload_limit_bytes = parse_u64(preferences, GAME_MODE_UPLOAD_LIMIT_PREF)
            .unwrap_or(GAME_MODE_DEFAULT_UPLOAD_LIMIT_BYTES);
        Self {
            enabled,
            cpu_threshold,
            memory_threshold,
            download_limit_bytes,
            upload_limit_bytes,
        }
    }

    #[must_use]
    const fn cpu_exit_threshold(self) -> u8 {
        let low = self.cpu_threshold.saturating_sub(CPU_HYSTERESIS);
        if low < 10 { 10 } else { low }
    }

    #[must_use]
    const fn memory_exit_threshold(self) -> u8 {
        if self.memory_threshold == 0 {
            return 0;
        }
        let low = self.memory_threshold.saturating_sub(MEMORY_HYSTERESIS);
        if low < 10 { 10 } else { low }
    }
}

fn parse_u8(preferences: &AgentPreferencesDto, key: &str) -> Option<u8> {
    let value = preferences.values.get(key)?;
    if let Some(n) = value.as_u64() {
        return u8::try_from(n).ok();
    }
    if let Some(s) = value.as_str() {
        return s.trim().parse::<u8>().ok();
    }
    None
}

fn parse_u64(preferences: &AgentPreferencesDto, key: &str) -> Option<u64> {
    let value = preferences.values.get(key)?;
    if let Some(n) = value.as_u64() {
        return Some(n);
    }
    if let Some(s) = value.as_str() {
        return s.trim().parse::<u64>().ok();
    }
    None
}

/// 纯内存状态机（不依赖 OS 与 tokio，便于确定性测试）。
#[derive(Debug)]
struct GameModeEngine {
    available: bool,
    config: GameModeConfig,
    manual_override: Option<bool>,
    auto_reason: Option<GameModeReason>,
    high_since: Option<Instant>,
    low_since: Option<Instant>,
    last_sample: SystemLoadSample,
    has_transfer_activity: bool,
}

impl GameModeEngine {
    fn new(available: bool, config: GameModeConfig) -> Self {
        Self {
            available,
            config,
            manual_override: None,
            auto_reason: None,
            high_since: None,
            low_since: None,
            last_sample: SystemLoadSample::default(),
            has_transfer_activity: false,
        }
    }

    fn set_config(&mut self, config: GameModeConfig) {
        self.config = config;
        if !config.enabled {
            self.auto_reason = None;
            self.high_since = None;
            self.low_since = None;
            self.last_sample = SystemLoadSample::default();
        }
    }

    fn set_manual(&mut self, active: Option<bool>) {
        if !self.available {
            return;
        }
        self.manual_override = active;
        if active.is_some() {
            self.auto_reason = None;
            self.high_since = None;
            self.low_since = None;
        }
    }

    fn update_activity(&mut self, stats: &DaemonRuntimeStatsDto) {
        self.has_transfer_activity =
            stats.active_tasks > 0 || stats.total_download_bps > 0 || stats.total_upload_bps > 0;
        if !self.has_transfer_activity && self.auto_reason.is_none() {
            self.high_since = None;
            self.last_sample = SystemLoadSample::default();
        }
    }

    fn reset_observations(&mut self) {
        self.high_since = None;
        self.low_since = None;
        self.last_sample = SystemLoadSample::default();
    }

    /// 是否需要运行周期采样（空闲静默门控）。
    fn should_poll(&self) -> bool {
        self.available
            && self.config.enabled
            && self.manual_override.is_none()
            && (self.has_transfer_activity || self.auto_reason.is_some())
    }

    fn observe_sample(&mut self, sample: SystemLoadSample, now: Instant) {
        if !self.available || !self.config.enabled || self.manual_override.is_some() {
            return;
        }
        self.last_sample = sample;

        let cpu_high = sample
            .cpu_percent
            .is_some_and(|cpu| cpu >= self.config.cpu_threshold);
        let mem_high = self.config.memory_threshold > 0
            && sample
                .memory_percent
                .is_some_and(|mem| mem >= self.config.memory_threshold);

        if self.auto_reason.is_none() {
            if cpu_high || mem_high {
                let start = *self.high_since.get_or_insert(now);
                if now.saturating_duration_since(start) >= ENTER_DELAY {
                    self.auto_reason = Some(if cpu_high {
                        GameModeReason::AutoCpu
                    } else {
                        GameModeReason::AutoMemory
                    });
                    self.high_since = None;
                    self.low_since = None;
                }
            } else {
                self.high_since = None;
            }
        } else {
            let cpu_low = sample
                .cpu_percent
                .is_none_or(|cpu| cpu <= self.config.cpu_exit_threshold());
            let mem_low = self.config.memory_threshold == 0
                || sample
                    .memory_percent
                    .is_none_or(|mem| mem <= self.config.memory_exit_threshold());
            if cpu_low && mem_low && !cpu_high && !mem_high {
                let start = *self.low_since.get_or_insert(now);
                if now.saturating_duration_since(start) >= EXIT_DELAY {
                    self.auto_reason = None;
                    self.low_since = None;
                    self.high_since = None;
                }
            } else {
                self.low_since = None;
                if cpu_high {
                    self.auto_reason = Some(GameModeReason::AutoCpu);
                } else if mem_high {
                    self.auto_reason = Some(GameModeReason::AutoMemory);
                }
            }
        }
    }

    fn status(&self) -> GameModeStatusDto {
        if !self.available {
            return GameModeStatusDto::default();
        }
        let reason = match self.manual_override {
            Some(true) => GameModeReason::Manual,
            Some(false) => GameModeReason::Inactive,
            None => self.auto_reason.unwrap_or(GameModeReason::Inactive),
        };
        let active = reason != GameModeReason::Inactive;
        GameModeStatusDto {
            available: true,
            active,
            reason,
            manual_override: self.manual_override,
            effective_download_limit_bytes: if active {
                self.config.download_limit_bytes
            } else {
                0
            },
            effective_upload_limit_bytes: if active {
                self.config.upload_limit_bytes
            } else {
                0
            },
            current_cpu_percent: self.last_sample.cpu_percent,
            current_memory_percent: self.last_sample.memory_percent,
        }
    }
    fn throttle_override(&self) -> ThrottleOverrideParams {
        let status = self.status();
        if !status.active {
            return ThrottleOverrideParams::default();
        }
        ThrottleOverrideParams {
            download_limit_bytes: (status.effective_download_limit_bytes > 0)
                .then_some(status.effective_download_limit_bytes),
            upload_limit_bytes: (status.effective_upload_limit_bytes > 0)
                .then_some(status.effective_upload_limit_bytes),
        }
    }
}

/// agent 游戏模式后台服务。
pub struct GameModeService {
    state: Mutex<GameModeEngine>,
    events: AgentEventHub,
    daemon: Option<Arc<DaemonClient>>,
    wake: Notify,
}

impl GameModeService {
    #[must_use]
    pub fn new(events: AgentEventHub, daemon: Option<Arc<DaemonClient>>, available: bool) -> Self {
        let initial_config = events.inspect(|s| GameModeConfig::from_preferences(&s.preferences));
        let mut engine = GameModeEngine::new(available, initial_config);
        events.inspect(|s| engine.update_activity(&s.daemon.runtime_stats));
        let initial_status = engine.status();
        if events.inspect(|s| s.game_mode) != initial_status {
            events.publish(AgentEvent::GameModeChanged(initial_status));
        }
        Self {
            state: Mutex::new(engine),
            events,
            daemon,
            wake: Notify::new(),
        }
    }

    /// 无 daemon / 不支持的宿主占位实例（headless / 移动端 / 单元测试）。
    #[must_use]
    pub fn disabled(events: AgentEventHub) -> Self {
        Self::new(events, None, false)
    }

    #[must_use]
    pub fn status(&self) -> GameModeStatusDto {
        self.lock().status()
    }

    /// 设置或清除手动覆盖（`Some(true)` 强制开启，`Some(false)` 暂停自动，`None` 恢复自动）。
    pub fn set_manual(&self, active: Option<bool>) -> GameModeStatusDto {
        let status = {
            let mut guard = self.lock();
            guard.set_manual(active);
            guard.status()
        };
        self.publish_status(status);
        self.wake.notify_one();
        status
    }

    /// 托盘一键切换：当前激活则关闭（手动禁用/恢复），当前未激活则强制开启。
    pub fn toggle_manual(&self) -> GameModeStatusDto {
        let next = {
            let guard = self.lock();
            if guard.status().active {
                if guard.config.enabled {
                    // 自动模式处于激活时，手动切换为暂停自动（免得 10s 后又自动弹回）。
                    Some(false)
                } else {
                    None
                }
            } else {
                Some(true)
            }
        };
        self.set_manual(next)
    }

    pub async fn run(self: Arc<Self>, cancel: CancellationToken) {
        let available = self.lock().available;
        if !available {
            cancel.cancelled().await;
            return;
        }

        let mut events = self.events.subscribe();
        let mut sampler = SystemLoadSampler::new();
        let mut applied_throttle = ThrottleOverrideParams::default();
        let mut last_wall = SystemTime::now();
        let mut last_mono = Instant::now();

        loop {
            let should_poll = self.lock().should_poll();
            if !should_poll {
                sampler.reset();
            }

            let mut need_replay_daemon = false;
            let mut do_sample = false;

            if should_poll {
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = self.wake.notified() => {}
                    _ = tokio::time::sleep(SAMPLE_INTERVAL) => {
                        do_sample = true;
                    }
                    recv = events.recv() => {
                        need_replay_daemon = self.handle_event_recv(recv, &mut sampler);
                    }
                }
            } else {
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = self.wake.notified() => {}
                    recv = events.recv() => {
                        need_replay_daemon = self.handle_event_recv(recv, &mut sampler);
                    }
                }
            }

            if do_sample {
                let now_wall = SystemTime::now();
                let now_mono = Instant::now();
                let resumed_from_sleep =
                    detect_system_resume(last_wall, now_wall, last_mono, now_mono);
                last_wall = now_wall;
                last_mono = now_mono;
                if resumed_from_sleep {
                    sampler.reset();
                    self.lock().reset_observations();
                } else {
                    let sample = sampler.sample();
                    let status = {
                        let mut guard = self.lock();
                        guard.observe_sample(sample, now_mono);
                        guard.status()
                    };
                    self.publish_status(status);
                }
            }

            let desired = self.lock().desired_throttle();
            if need_replay_daemon || desired != applied_throttle {
                if self.push_throttle(desired).await {
                    applied_throttle = desired;
                }
            }
        }

        if applied_throttle != ThrottleOverrideParams::default() {
            let _ = self.push_throttle(ThrottleOverrideParams::default()).await;
        }
    }

    fn handle_event_recv(
        &self,
        recv: Result<Arc<fluxdown_protocol::EventFrame>, RecvError>,
        sampler: &mut SystemLoadSampler,
    ) -> bool {
        match recv {
            Ok(frame) => match &frame.event {
                ServiceEvent::Agent(AgentEvent::PreferencesChanged(prefs)) => {
                    let config = GameModeConfig::from_preferences(prefs);
                    let status = {
                        let mut guard = self.lock();
                        guard.set_config(config);
                        guard.status()
                    };
                    self.publish_status(status);
                    false
                }
                ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::RuntimeStatsChanged(
                    stats,
                ))) => {
                    let status = {
                        let mut guard = self.lock();
                        guard.update_activity(stats);
                        guard.status()
                    };
                    self.publish_status(status);
                    false
                }
                ServiceEvent::Agent(AgentEvent::DaemonConnectionChanged(connected)) => {
                    if *connected {
                        true
                    } else {
                        sampler.reset();
                        self.lock().reset_observations();
                        false
                    }
                }
                ServiceEvent::Agent(AgentEvent::DaemonSnapshotReplaced(snapshot)) => {
                    let status = {
                        let mut guard = self.lock();
                        guard.update_activity(&snapshot.runtime_stats);
                        guard.status()
                    };
                    self.publish_status(status);
                    true
                }
                _ => false,
            },
            Err(RecvError::Lagged(skipped)) => {
                tracing::debug!(skipped, "game mode watcher lagged; resyncing from snapshot");
                let status = {
                    let mut guard = self.lock();
                    self.events.inspect(|snapshot| {
                        guard.set_config(GameModeConfig::from_preferences(&snapshot.preferences));
                        guard.update_activity(&snapshot.daemon.runtime_stats);
                    });
                    guard.status()
                };
                self.publish_status(status);
                true
            }
            Err(RecvError::Closed) => false,
        }
    }

    async fn push_throttle(&self, params: ThrottleOverrideParams) -> bool {
        let Some(daemon) = &self.daemon else {
            return true;
        };
        let payload = match serde_json::to_value(params) {
            Ok(v) => v,
            Err(error) => {
                tracing::warn!(%error, "failed to serialize throttle override params");
                return false;
            }
        };
        match daemon
            .call::<Value, Value>(method::DAEMON_THROTTLE_SET, Some(payload))
            .await
        {
            Ok(_) => true,
            Err(error) => {
                tracing::debug!(code = ?error.code, "daemon.throttle.set failed (will retry on reconnect)");
                false
            }
        }
    }

    fn publish_status(&self, status: GameModeStatusDto) {
        if self.events.inspect(|snapshot| snapshot.game_mode) != status {
            self.events.publish(AgentEvent::GameModeChanged(status));
        }
    }

    fn lock(&self) -> MutexGuard<'_, GameModeEngine> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn detect_system_resume(
    last_wall: SystemTime,
    now_wall: SystemTime,
    last_mono: Instant,
    now_mono: Instant,
) -> bool {
    let mono_elapsed = now_mono.saturating_duration_since(last_mono);
    if MONOTONIC_COUNTS_SLEEP {
        return mono_elapsed >= RESUME_GAP;
    }
    let wall_elapsed = now_wall.duration_since(last_wall).unwrap_or(Duration::ZERO);
    wall_elapsed.saturating_sub(mono_elapsed) >= RESUME_GAP
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use fluxdown_protocol::{DaemonRuntimeStatsDto, GameModeReason, ThrottleOverrideParams};

    use super::{ENTER_DELAY, EXIT_DELAY, GameModeConfig, GameModeEngine};
    use crate::platform::system_load::SystemLoadSample;

    fn active_stats() -> DaemonRuntimeStatsDto {
        DaemonRuntimeStatsDto {
            active_tasks: 1,
            total_download_bps: 1_000_000,
            ..Default::default()
        }
    }

    #[test]
    fn hysteresis_prevents_oscillation_and_exits_after_cooldown() {
        let cfg = GameModeConfig {
            enabled: true,
            cpu_threshold: 70,
            memory_threshold: 0,
            download_limit_bytes: 2_000_000,
            upload_limit_bytes: 200_000,
        };
        let mut engine = GameModeEngine::new(true, cfg);
        engine.update_activity(&active_stats());
        assert!(engine.should_poll());

        let t0 = Instant::now();
        // 首次高负载开始计时，尚未满 10s
        engine.observe_sample(
            SystemLoadSample {
                cpu_percent: Some(75),
                memory_percent: Some(40),
            },
            t0,
        );
        assert!(!engine.status().active);

        // 8s 时仍未进入
        engine.observe_sample(
            SystemLoadSample {
                cpu_percent: Some(80),
                memory_percent: Some(40),
            },
            t0 + Duration::from_secs(8),
        );
        assert!(!engine.status().active);

        // 满 10s 进入 AutoCpu
        engine.observe_sample(
            SystemLoadSample {
                cpu_percent: Some(82),
                memory_percent: Some(40),
            },
            t0 + ENTER_DELAY,
        );
        let status = engine.status();
        assert!(status.active);
        assert_eq!(status.reason, GameModeReason::AutoCpu);
        assert_eq!(
            engine.desired_throttle(),
            ThrottleOverrideParams {
                download_limit_bytes: Some(2_000_000),
                upload_limit_bytes: Some(200_000),
            }
        );

        // 跌到 60%（高于退出阈值 70-15=55%）不应开始退出计时
        let t1 = t0 + ENTER_DELAY + Duration::from_secs(2);
        engine.observe_sample(
            SystemLoadSample {
                cpu_percent: Some(60),
                memory_percent: Some(40),
            },
            t1,
        );
        assert!(engine.status().active);

        // 跌到 50%（≤ 55%）开始退出计时，20s 时仍保持激活
        let t2 = t1 + Duration::from_secs(2);
        engine.observe_sample(
            SystemLoadSample {
                cpu_percent: Some(50),
                memory_percent: Some(40),
            },
            t2,
        );
        engine.observe_sample(
            SystemLoadSample {
                cpu_percent: Some(45),
                memory_percent: Some(40),
            },
            t2 + Duration::from_secs(20),
        );
        assert!(engine.status().active);

        // 满 30s 退出回 Inactive
        engine.observe_sample(
            SystemLoadSample {
                cpu_percent: Some(40),
                memory_percent: Some(40),
            },
            t2 + EXIT_DELAY,
        );
        assert!(!engine.status().active);
        assert_eq!(engine.desired_throttle(), ThrottleOverrideParams::default());
    }

    #[test]
    fn manual_override_supersedes_auto_and_idle_gating_stops_polling() {
        let cfg = GameModeConfig {
            enabled: true,
            cpu_threshold: 70,
            memory_threshold: 85,
            download_limit_bytes: 1_500_000,
            upload_limit_bytes: 0,
        };
        let mut engine = GameModeEngine::new(true, cfg);
        // 无活跃传输时不应轮询（空闲静默）
        assert!(!engine.should_poll());

        // 手动强制开启不受活跃状态限制，也不需要轮询
        engine.set_manual(Some(true));
        assert!(!engine.should_poll());
        assert!(engine.status().active);
        assert_eq!(engine.status().reason, GameModeReason::Manual);
        assert_eq!(
            engine.desired_throttle(),
            ThrottleOverrideParams {
                download_limit_bytes: Some(1_500_000),
                upload_limit_bytes: None,
            }
        );

        // 恢复自动 + 有传输活动 → 开启轮询，内存超标可独立触发 AutoMemory
        engine.set_manual(None);
        engine.update_activity(&active_stats());
        assert!(engine.should_poll());
        let t0 = Instant::now();
        engine.observe_sample(
            SystemLoadSample {
                cpu_percent: Some(30),
                memory_percent: Some(90),
            },
            t0,
        );
        engine.observe_sample(
            SystemLoadSample {
                cpu_percent: Some(30),
                memory_percent: Some(90),
            },
            t0 + ENTER_DELAY,
        );
        assert!(engine.status().active);
        assert_eq!(engine.status().reason, GameModeReason::AutoMemory);
    }
}
