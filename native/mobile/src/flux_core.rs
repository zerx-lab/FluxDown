//! `FluxCore`：进程内唯一入口，拥有一个多线程 tokio runtime 与至多一个本机主机。
//!
//! 所有会话驱动、daemon、agent 都跑在这个 runtime 上；暴露给宿主语言的 async 方法只
//! `spawn` 到它并等待 `JoinHandle`，因此不依赖宿主侧 future 执行器的 tokio 上下文。

use std::sync::{Arc, OnceLock};

use fluxdown_agent::hosted::HostedDownloads;
use fluxdown_protocol::{
    DaemonBrowserDownloadCompleteParams, DaemonBrowserDownloadFailParams,
    DaemonBrowserDownloadProgressParams, DaemonBrowserDownloadStartParams, RpcErrorObject,
};
use tokio::runtime::{Builder, Handle, Runtime};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::driver::Timing;
use crate::error::FluxError;
use crate::host_update::{self, HostUpdateLink};
use crate::local::{LocalHost, LocalHostConfig};
use crate::remote::RemoteConnector;
use crate::session::{HostSession, open_session};
use crate::update::{AppUpdateConfig, AppUpdater};

#[derive(uniffi::Object)]
pub struct FluxCore {
    /// `Drop` 时转后台关闭：宿主语言可能在任意（含异步）上下文里释放对象，直接丢弃
    /// runtime 会 panic。
    runtime: Option<Runtime>,
    local: Arc<Mutex<Option<LocalHost>>>,
    updater: OnceLock<Arc<AppUpdater>>,
}

impl FluxCore {
    fn handle(&self) -> Result<&Handle, FluxError> {
        self.runtime
            .as_ref()
            .map(Runtime::handle)
            .ok_or(FluxError::Closed)
    }

    /// 对本机主机里由浏览器写盘的下载执行一次操作；本机主机没有运行时返回 `Closed`。
    async fn on_hosted<T, F, R>(&self, operation: F) -> Result<T, FluxError>
    where
        T: Send + 'static,
        F: FnOnce(HostedDownloads) -> R + Send + 'static,
        R: Future<Output = Result<T, RpcErrorObject>> + Send,
    {
        let local = Arc::clone(&self.local);
        on_runtime(self.handle()?, async move {
            // 归档可能很久，不能一直占着主机的锁。
            let hosted = local
                .lock()
                .await
                .as_ref()
                .map(LocalHost::hosted_downloads)
                .ok_or(FluxError::Closed)?;
            Ok(operation(hosted).await?)
        })
        .await
    }
}

impl Drop for FluxCore {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// 在 `FluxCore` 的 runtime 上执行并等待结果。
async fn on_runtime<T, F>(handle: &Handle, future: F) -> Result<T, FluxError>
where
    T: Send + 'static,
    F: Future<Output = Result<T, FluxError>> + Send + 'static,
{
    handle
        .spawn(future)
        .await
        .map_err(|error| FluxError::internal(format!("core task failed: {error}")))?
}

#[uniffi::export]
impl FluxCore {
    #[uniffi::constructor]
    pub fn new() -> Result<Arc<Self>, FluxError> {
        let workers = std::thread::available_parallelism()
            .map_or(2, std::num::NonZero::get)
            .clamp(2, 4);
        let mut builder = Builder::new_multi_thread();
        // Embedded hosts (including Gradle/JNA) don't inherit Cargo's RUST_MIN_STACK.
        // Match .cargo/config.toml for the unoptimized daemon actor's deep poll chain.
        #[cfg(debug_assertions)]
        builder.thread_stack_size(8 * 1024 * 1024);
        let runtime = builder
            .worker_threads(workers)
            .thread_name("fluxdown-core")
            .thread_stack_size(fluxdown_daemon::WORKER_STACK_SIZE)
            .enable_all()
            .build()
            .map_err(|error| FluxError::transport(format!("tokio runtime failed: {error}")))?;
        Ok(Arc::new(Self {
            runtime: Some(runtime),
            local: Arc::new(Mutex::new(None)),
            updater: OnceLock::new(),
        }))
    }

    /// 启动（仅一次）进程内 daemon + 嵌入式 agent，并返回连到它的会话。
    /// 已在运行时复用同一个本机主机（忽略 `config`）。
    pub async fn open_local(&self, config: LocalHostConfig) -> Result<Arc<HostSession>, FluxError> {
        let handle = self.handle()?.clone();
        let local = Arc::clone(&self.local);
        let runtime = handle.clone();
        on_runtime(&handle, async move {
            let mut guard = local.lock().await;
            if guard.is_none() {
                *guard = Some(LocalHost::start(&config).await?);
            }
            let Some(host) = guard.as_ref() else {
                return Err(FluxError::internal("local host missing after start"));
            };
            let (session, driver) = open_session(
                &runtime,
                host.connector(),
                host.session_token(),
                Timing::default(),
            )
            .await?;
            host.track_session(driver);
            Ok(session)
        })
        .await
    }

    /// 应用进入前台 / 退到后台时调用。后台期间本机主机暂停已配对设备的周期探测（下载、
    /// 会话与云连接不受影响），回到前台立即补一轮。本机主机未启动时无作用，启动后默认为前台。
    pub async fn set_foreground(&self, foreground: bool) -> Result<(), FluxError> {
        let handle = self.handle()?;
        let local = Arc::clone(&self.local);
        on_runtime(handle, async move {
            if let Some(host) = local.lock().await.as_ref() {
                host.set_host_visible(foreground);
            }
            Ok(())
        })
        .await
    }

    /// Android diagnostic sink directory, or `None` before the sink is initialized.
    /// This does not acquire the host lock or perform IO.
    pub fn android_log_directory(&self, engine: bool) -> Option<String> {
        #[cfg(target_os = "android")]
        {
            let directory = if engine {
                fluxdown_daemon::active_android_log_dir()
            } else {
                fluxdown_agent::logging::active_android_log_dir()
            };
            directory.and_then(|path| path.to_str()).map(str::to_owned)
        }
        #[cfg(not(target_os = "android"))]
        {
            let _engine = engine;
            None
        }
    }

    /// `endpoint`：`http(s)://host:port` 或 `ws(s)://host:port`（规范化为 `ws(s)://…/rpc`）。
    /// 会完成连接、鉴权、握手与首个快照后才返回；密钥错误 / 主机不可达在此以错误返回。
    pub async fn open_remote(
        &self,
        endpoint: String,
        access_key: String,
    ) -> Result<Arc<HostSession>, FluxError> {
        let handle = self.handle()?.clone();
        let runtime = handle.clone();
        on_runtime(&handle, async move {
            let connector = Arc::new(RemoteConnector::new(&endpoint, &access_key)?);
            let (session, _driver) = open_session(
                &runtime,
                connector,
                CancellationToken::new(),
                Timing::default(),
            )
            .await?;
            Ok(session)
        })
        .await
    }

    /// 打开一条只能更新主机的连接，不要求协议版本相等。[`Self::open_remote`] 以
    /// `ProtocolIncompatible` 失败后，用它取得主机版本，并从这里更新较旧的主机。
    pub async fn open_host_update(
        &self,
        endpoint: String,
        access_key: String,
    ) -> Result<Arc<HostUpdateLink>, FluxError> {
        let handle = self.handle()?.clone();
        let runtime = handle.clone();
        on_runtime(&handle, async move {
            let connector = RemoteConnector::new(&endpoint, &access_key)?;
            host_update::open(&runtime, &connector).await
        })
        .await
    }

    /// App 自更新器（进程内唯一；首次调用的 `config` 生效）。与主机会话无关；本机主机运行时
    /// 更新下载走它的统一出口（全局代理）并带上它登录的会员凭据，否则按系统默认网络、不带凭据。
    pub fn app_updater(&self, config: AppUpdateConfig) -> Result<Arc<AppUpdater>, FluxError> {
        let handle = self.handle()?.clone();
        Ok(Arc::clone(self.updater.get_or_init(|| {
            // 主机启动 / 停止期间锁被占用：此刻视为没有本机出口与会员凭据。
            let local = Arc::clone(&self.local);
            let egress = fluxdown_agent::egress::Egress::dynamic(move || {
                local
                    .try_lock()
                    .ok()
                    .and_then(|host| host.as_ref().map(LocalHost::egress_source))
            });
            let local = Arc::clone(&self.local);
            let member = fluxdown_agent::update::MemberCredentials::dynamic(move || {
                local
                    .try_lock()
                    .ok()
                    .and_then(|host| host.as_ref().map(LocalHost::member_tokens))
            });
            Arc::new(AppUpdater::new(handle, config, egress, member))
        })))
    }

    /// 登记一个由内置浏览器写盘的下载（`blob:` / `data:`），返回任务 id。保存目录与分类按本机主机的
    /// 免打扰偏好决定。`url` 只供显示与识别来源；`total_bytes` 未知时为 0。
    pub async fn page_file_start(
        &self,
        url: String,
        file_name: String,
        referrer: String,
        total_bytes: i64,
    ) -> Result<String, FluxError> {
        let params = DaemonBrowserDownloadStartParams {
            url,
            file_name,
            referrer,
            total_bytes,
            ..Default::default()
        };
        self.on_hosted(|hosted| async move { hosted.start(params).await })
            .await
    }

    /// 报告已写入的字节数。返回 `false` 表示用户已取消或删除任务，应停止写盘。
    pub async fn page_file_progress(
        &self,
        task_id: String,
        downloaded_bytes: i64,
        total_bytes: i64,
    ) -> Result<bool, FluxError> {
        let params = DaemonBrowserDownloadProgressParams {
            task_id,
            downloaded_bytes,
            total_bytes,
            speed: None,
        };
        self.on_hosted(|hosted| async move { hosted.progress(params).await })
            .await
            .map(|cancelled| !cancelled)
    }

    /// 写盘完成：把 `source_path` 以 `file_name` 移进保存目录并完成任务。失败时任务已记为失败，
    /// 源文件由调用方清理。
    pub async fn page_file_complete(
        &self,
        task_id: String,
        source_path: String,
        file_name: String,
    ) -> Result<(), FluxError> {
        let params = DaemonBrowserDownloadCompleteParams {
            task_id,
            source_path,
            // 不给出时引擎用源文件的名字，那是外壳的临时文件名。
            file_name: Some(file_name),
        };
        self.on_hosted(|hosted| async move { hosted.complete(&params).await.map(|_| ()) })
            .await
    }

    /// 写盘中断，任务记为失败。
    pub async fn page_file_fail(&self, task_id: String, error: String) -> Result<(), FluxError> {
        let params = DaemonBrowserDownloadFailParams {
            task_id,
            error,
            cancelled: false,
        };
        self.on_hosted(|hosted| async move { hosted.fail(params).await })
            .await
    }

    /// 停止本机主机（若在运行）：先放开所有本机会话，再停 agent 与 daemon。
    pub async fn shutdown_local(&self) {
        let Ok(handle) = self.handle() else {
            return;
        };
        let local = Arc::clone(&self.local);
        let stopped = on_runtime(handle, async move {
            let host = local.lock().await.take();
            if let Some(host) = host {
                host.shutdown().await;
            }
            Ok(())
        })
        .await;
        if let Err(error) = stopped {
            tracing::warn!(%error, "shutting down the local host failed");
        }
    }
}
