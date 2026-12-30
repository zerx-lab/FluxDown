//! `fluxdownd` 常驻下载核心进程。
// 发布构建为 GUI 子系统：由 agent 在后台拉起，任何路径下都不弹控制台窗口。
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use tokio_util::sync::CancellationToken;

#[cfg(windows)]
#[path = "../../portable_process.rs"]
mod portable_process;

/// mimalloc 全局分配器：多线程 tokio 下吞吐与内存碎片均优于 musl/glibc 默认分配器。
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// 主 runtime 的 worker 上限。下载数据面是 IO 等待为主（TLS 解密、分段写盘在 worker / 阻塞池
/// 之间流转），4 个 worker 已远超千兆 / 万兆链路需要；默认按核数开时每个 worker 的分配器线程
/// 堆在空闲时也常驻（10 核机实测 20 → 13 线程省约 3MB）。BT 与插件各有专用 runtime，不受此限。
const MAX_WORKER_THREADS: usize = 4;

/// 停机完成后等阻塞线程的上限。默认会一直等：跨盘复制或卡住的网络盘会让已放开数据目录的
/// 旧进程留在后台，与新进程同时读写。
const BLOCKING_STOP_BUDGET: std::time::Duration = std::time::Duration::from_secs(3);

fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    #[cfg(windows)]
    if !portable_process::admit()? {
        return Ok(());
    }
    let workers = std::thread::available_parallelism()
        .map_or(2, std::num::NonZeroUsize::get)
        .clamp(2, MAX_WORKER_THREADS);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .thread_stack_size(fluxdown_engine::WORKER_STACK_SIZE)
        .enable_all()
        .build()?;
    let result = runtime.block_on(run());
    runtime.shutdown_timeout(BLOCKING_STOP_BUDGET);
    result
}

async fn run() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    #[cfg(target_os = "linux")]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("subscription-folder")) {
        let args = std::env::args_os()
            .skip(2)
            .map(|arg| arg.into_string().map_err(|_| "expected UTF-8 paths"))
            .collect::<Result<Vec<_>, _>>()?;
        println!(
            "{}",
            fluxdown_daemon::runtime::subscription_folder_command(&args).await?
        );
        return Ok(());
    }
    let cancel = CancellationToken::new();
    let signal_cancel = cancel.clone();
    tokio::spawn(async move {
        shutdown_signal().await;
        signal_cancel.cancel();
    });
    let result = fluxdown_daemon::runtime::run(cancel).await;
    if let Err(error) = &result {
        let mut chain = error.to_string();
        let mut source = error.source();
        while let Some(cause) = source {
            chain.push_str(": ");
            chain.push_str(&cause.to_string());
            source = cause.source();
        }
        tracing::error!(error = %chain, "fluxdownd exited with error");
    }
    result
}

#[cfg(unix)]
async fn shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};

    let Ok(mut terminate) = signal(SignalKind::terminate()) else {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
        return;
    };
    tokio::select! {
        result = tokio::signal::ctrl_c() => {
            if result.is_err() {
                terminate.recv().await;
            }
        }
        _ = terminate.recv() => {}
    }
}

/// 没有控制台时 Ctrl-C 处理器可能注册失败：失败即永不触发，而不是立刻退出。
/// 正常关停走 agent 的 `system.shutdown`。
#[cfg(not(unix))]
async fn shutdown_signal() {
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending::<()>().await;
    }
}
