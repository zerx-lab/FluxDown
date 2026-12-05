//! 内嵌 `fluxdown_engine` 的宿主（参照 `native/cli` 的 `add --local`）。
//!
//! 宿主不变式：
//! - **独占数据目录**：`Engine::new` 经 `Db::open_exclusive` 取写入者租约，每次启动前数据目录已清空重建。
//! - **排空通道**：`progress_rx` 交给 `progress_reporter`（不排空会背压卡死下载）；`done_rx` 由 actor 消费并
//!   转交 `on_task_done`；`retry_rx` / `missing_cleanup_rx` / `retention_purge_rx` / `file_hash_rx` 取出后丢弃
//!   内容（worker 关闭自动重试、不扫描文件、不算哈希，这些通道不会有有效消息）。`resolve_rx` /
//!   `plugin_retry_rx` 只在引擎 `plugins` feature 下存在，本 crate 不启用。
//! - **无交互**：`NoopSink` 丢弃事件，`NoopSelection` 让 BT 下全部文件；建任务一律 `unattended_selection = true`。
//!   引擎只用来跑 BT 来源：HTTP 来源由 [`crate::relay`] 自己取，HLS / DASH 分段清单在 `fetch::prepare` 与
//!   探测时就以 `source_unsupported` 拒绝，不会交给引擎（云端离线下载不支持分段合并）。
//! - 全部对引擎 `&mut` 的调用都在单一 actor 任务里串行执行；其它任务经命令通道与它交互，进度读 DB。
//! - 引擎自动重试关闭（`max_auto_retries = 0`）：失败由调度端按 `retryable` 决定是否重新派发。

use std::path::PathBuf;
use std::sync::Arc;

use fluxdown_engine::bt_config::{BtConfig, BtProxySource};
use fluxdown_engine::bt_guard::{BtGuardConfig, FilterAction, NewEntry, RuleMode};
use fluxdown_engine::db::Db;
use fluxdown_engine::download_manager::{NewTaskSpec, TaskDone, progress_reporter};
use fluxdown_engine::proxy_config::ProxyConfig;
use fluxdown_engine::{Engine, EngineConfig, EngineError, NoopSelection, NoopSink};
use tokio::sync::{mpsc, oneshot};

use crate::ssrf::Policy;

/// BT 全局上传限速（B/s）：节点出流量计费，且只为换取下载侧的 tit-for-tat，不做种。
pub const BT_UPLOAD_LIMIT_BPS: u64 = 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error("引擎初始化失败: {0}")]
    Engine(#[from] EngineError),
    #[error("BT 防吸血配置失败: {0}")]
    Guard(String),
    #[error("引擎线程已退出")]
    Closed,
    #[error("引擎拒绝了任务（来源无效或被禁用）")]
    Rejected,
    #[error("删除任务失败: {0}")]
    Delete(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

/// 引擎宿主的启动参数。
pub struct HostOptions {
    pub engine_dir: PathBuf,
    pub tasks_dir: PathBuf,
    pub max_concurrent: usize,
    /// 本机 SOCKS5 出口（`socks5h://127.0.0.1:port`），引擎的全部对外 HTTP / FTP / 种子 tracker 请求经它发出。
    pub proxy_url: String,
    pub policy: Arc<Policy>,
}

enum Command {
    Create {
        spec: Box<NewTaskSpec>,
        reply: oneshot::Sender<Result<String, HostError>>,
    },
    Remove {
        task_id: String,
        reply: oneshot::Sender<Result<(), HostError>>,
    },
    Pause {
        task_id: String,
        reply: oneshot::Sender<()>,
    },
    Resume {
        task_id: String,
        reply: oneshot::Sender<()>,
    },
    Shutdown {
        ack: oneshot::Sender<()>,
    },
}

/// 引擎宿主句柄（可克隆共享）。
pub struct EngineHost {
    commands: mpsc::Sender<Command>,
    db: Db,
    engine_dir: PathBuf,
    tasks_dir: PathBuf,
}

/// worker 用的 BT 会话配置：只为取数据，不做种、不做局域网发现、不开端口映射。
#[must_use]
pub fn worker_bt_config() -> BtConfig {
    BtConfig {
        enable_upnp: false,
        enable_lsd: false,
        // 种子里的 webseed 是用户可控的 HTTP 来源；为避免绕开连接期校验，worker 不启用。
        enable_webseed: false,
        // tracker（HTTP 经 CONNECT、UDP 经 UDP ASSOCIATE）、对端连接与 DHT 数据报全部经本机 SOCKS5
        // 出口，由它在连接期 / 发包期按 SSRF 拒绝清单校验目的地址；对端另有防吸血手动封禁层兜底。
        // 代价：出站 uTP 关闭（引擎在代理后改用 TCP），入站连接不受影响。
        proxy_enabled: true,
        proxy_source: BtProxySource::Manual,
        proxy_peers: true,
        ..BtConfig::default()
    }
}

/// 防吸血宿主配置：只用「手动封禁层」承载 SSRF 拒绝清单，其余规则 / 云名单 / 订阅 / 上报全部关闭。
#[must_use]
pub fn worker_guard_config() -> BtGuardConfig {
    BtGuardConfig {
        enabled: true,
        rule_excessive: RuleMode::Off,
        rule_rerequest: RuleMode::Off,
        rule_rewind: RuleMode::Off,
        rule_lag: RuleMode::Off,
        rule_fingerprint: RuleMode::Off,
        cloud_mode: RuleMode::Off,
        cloud_enabled: false,
        report_enabled: false,
        // 局域网 / 私网对端默认被防吸血豁免；SSRF 恰恰要拦它们。
        skip_lan: false,
        skip_private: false,
        filter_urls: String::new(),
        client_rules: Vec::new(),
        ..BtGuardConfig::default()
    }
}

impl EngineHost {
    /// 构造引擎并启动 actor。
    ///
    /// # Errors
    /// 引擎初始化失败，或 SSRF 拒绝清单无法装入防吸血层（后者必须失败，否则 BT 对端不受约束）。
    pub async fn start(options: HostOptions) -> Result<Arc<Self>, HostError> {
        tokio::fs::create_dir_all(&options.engine_dir).await?;
        tokio::fs::create_dir_all(&options.tasks_dir).await?;
        let engine_dir_text = options.engine_dir.to_string_lossy().into_owned();
        let config = EngineConfig {
            max_concurrent: options.max_concurrent,
            speed_limit_bps: 0,
            upload_limit_bps: BT_UPLOAD_LIMIT_BPS,
            default_save_dir: options.tasks_dir.to_string_lossy().into_owned(),
            app_data_dir: engine_dir_text,
            bt_config: worker_bt_config(),
            proxy_config: ProxyConfig::from_proxy_url(&options.proxy_url),
            user_agent: String::new(),
            data_dir_override: Some(options.engine_dir.clone()),
            database_url: None,
        };
        // 引擎默认对环回目标直连、不经代理；本出口负责连接期校验，环回目标也必须经过它。
        fluxdown_engine::proxy_config::force_loopback_through_proxy();
        let mut engine = Engine::new(config, Arc::new(NoopSink), Arc::new(NoopSelection)).await?;

        // 无人值守：不排程自动重试（失败由调度端按 `retryable` 重新派发）、不探测磁盘上的已完成文件、
        // 不做 CDN 众包上报与多节点聚合（它们依赖设备本地设置，节点不应带入）。
        engine.manager.set_max_auto_retries(0);
        engine.manager.set_cdn_crowd_enabled(false);
        engine.manager.set_cdn_multi_enabled(false);
        engine.manager.set_idle_file_scan(false);

        engine.manager.set_bt_guard_config(worker_guard_config());
        let guard = Arc::clone(engine.manager.bt_guard().guard());
        for cidr in options.policy.deny_list().cidrs() {
            guard
                .add_entry(NewEntry {
                    cidr: cidr.clone(),
                    action: FilterAction::Ban,
                    duration_secs: None,
                    reason: "ssrf deny list".to_owned(),
                })
                .map_err(|error| HostError::Guard(format!("{cidr}: {error}")))?;
        }

        let progress = engine
            .manager
            .take_progress_rx()
            .ok_or_else(|| HostError::Guard("progress 通道已被取走".to_owned()))?;
        tokio::spawn(progress_reporter(
            progress,
            engine.db.clone(),
            Arc::clone(&engine.activity_sink),
        ));
        spawn_drains(&mut engine);
        let done_rx = engine
            .manager
            .take_done_rx()
            .ok_or_else(|| HostError::Guard("done 通道已被取走".to_owned()))?;

        let (commands, command_rx) = mpsc::channel(64);
        let db = engine.db.clone();
        tokio::spawn(run_actor(engine, command_rx, done_rx));
        Ok(Arc::new(Self {
            commands,
            db,
            engine_dir: options.engine_dir,
            tasks_dir: options.tasks_dir,
        }))
    }

    #[must_use]
    pub fn db(&self) -> &Db {
        &self.db
    }

    #[must_use]
    pub fn engine_dir(&self) -> &std::path::Path {
        &self.engine_dir
    }

    /// 租约任务的独占落盘目录（以租约任务 ID 命名，与引擎任务 ID 无关）。
    #[must_use]
    pub fn task_dir(&self, lease_task_id: &str) -> PathBuf {
        self.tasks_dir.join(lease_task_id)
    }

    /// 建任务，返回引擎任务 ID。`spec.save_dir` 由调用方给（每个租约任务一个独占目录）。
    ///
    /// # Errors
    /// 引擎拒绝（来源被禁用 / 无效）或 actor 已退出。
    pub async fn create(&self, spec: NewTaskSpec) -> Result<String, HostError> {
        let (reply, rx) = oneshot::channel();
        self.commands
            .send(Command::Create {
                spec: Box::new(spec),
                reply,
            })
            .await
            .map_err(|_| HostError::Closed)?;
        rx.await.map_err(|_| HostError::Closed)?
    }

    /// 停止并删除任务（含已下载的数据与 BT 会话句柄）。
    ///
    /// # Errors
    /// 引擎清理失败（如 BT 数据正在搬移，稍后重试）或 actor 已退出。
    pub async fn remove(&self, task_id: &str) -> Result<(), HostError> {
        let (reply, rx) = oneshot::channel();
        self.commands
            .send(Command::Remove {
                task_id: task_id.to_owned(),
                reply,
            })
            .await
            .map_err(|_| HostError::Closed)?;
        rx.await.map_err(|_| HostError::Closed)?
    }

    /// 暂停任务（引擎停止写盘，已落盘的数据与 BT 会话保留）；返回时暂停请求已交给引擎。
    /// 用于账本暂时放不下 BT 任务的整盘占用时让引擎先停手，见 [`crate::fetch`]。
    ///
    /// # Errors
    /// actor 已退出。
    pub async fn pause(&self, task_id: &str) -> Result<(), HostError> {
        let (reply, rx) = oneshot::channel();
        self.commands
            .send(Command::Pause {
                task_id: task_id.to_owned(),
                reply,
            })
            .await
            .map_err(|_| HostError::Closed)?;
        rx.await.map_err(|_| HostError::Closed)
    }

    /// 恢复 [`Self::pause`] 暂停的任务。
    ///
    /// # Errors
    /// actor 已退出。
    pub async fn resume(&self, task_id: &str) -> Result<(), HostError> {
        let (reply, rx) = oneshot::channel();
        self.commands
            .send(Command::Resume {
                task_id: task_id.to_owned(),
                reply,
            })
            .await
            .map_err(|_| HostError::Closed)?;
        rx.await.map_err(|_| HostError::Closed)
    }

    /// 暂停全部任务并关闭引擎（进程退出前调用）。
    pub async fn shutdown(&self) {
        let (ack, rx) = oneshot::channel();
        if self.commands.send(Command::Shutdown { ack }).await.is_ok() && rx.await.is_err() {
            tracing::warn!("engine actor dropped before acknowledging shutdown");
        }
    }
}

/// 取出并排空不会有有效消息的引擎通道。
fn spawn_drains(engine: &mut Engine) {
    if let Some(mut rx) = engine.manager.take_retry_rx() {
        tokio::spawn(async move { while rx.recv().await.is_some() {} });
    }
    if let Some(mut rx) = engine.manager.take_missing_cleanup_rx() {
        tokio::spawn(async move { while rx.recv().await.is_some() {} });
    }
    if let Some(mut rx) = engine.manager.take_retention_purge_rx() {
        tokio::spawn(async move { while rx.recv().await.is_some() {} });
    }
    if let Some(mut rx) = engine.manager.take_file_hash_rx() {
        tokio::spawn(async move { while rx.recv().await.is_some() {} });
    }
}

async fn run_actor(
    mut engine: Engine,
    mut commands: mpsc::Receiver<Command>,
    mut done_rx: mpsc::Receiver<TaskDone>,
) {
    loop {
        tokio::select! {
            command = commands.recv() => match command {
                Some(Command::Create { spec, reply }) => {
                    let outcome = engine
                        .manager
                        .create_task(*spec)
                        .await
                        .ok_or(HostError::Rejected);
                    if reply.send(outcome).is_err() {
                        tracing::debug!("create_task caller went away");
                    }
                }
                Some(Command::Remove { task_id, reply }) => {
                    let outcome = engine
                        .manager
                        .delete_task(&task_id, true)
                        .await
                        .map_err(|error| HostError::Delete(error.to_string()));
                    if reply.send(outcome).is_err() {
                        tracing::debug!("remove_task caller went away");
                    }
                }
                Some(Command::Pause { task_id, reply }) => {
                    engine.manager.pause_task(&task_id).await;
                    if reply.send(()).is_err() {
                        tracing::debug!("pause_task caller went away");
                    }
                }
                Some(Command::Resume { task_id, reply }) => {
                    engine.manager.resume_task(&task_id).await;
                    if reply.send(()).is_err() {
                        tracing::debug!("resume_task caller went away");
                    }
                }
                Some(Command::Shutdown { ack }) => {
                    engine.manager.shutdown().await;
                    if ack.send(()).is_err() {
                        tracing::debug!("shutdown caller went away");
                    }
                    break;
                }
                None => {
                    engine.manager.shutdown().await;
                    break;
                }
            },
            done = done_rx.recv() => match done {
                // 无论阶段都必须转交 manager：它借此释放槽位并推进排队任务。
                Some(done) => engine.manager.on_task_done(&done).await,
                None => break,
            },
        }
    }
}
