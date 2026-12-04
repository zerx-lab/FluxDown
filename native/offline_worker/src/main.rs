//! `fluxdown-offline-worker`：FluxCloud 离线下载节点进程（由 systemd 以 `Restart=always` 托管）。
//!
//! 用法：`fluxdown-offline-worker [--config <路径>] [--state-dir <目录>]`，缺省读
//! `/etc/fluxdown-offline-worker/config.json`、状态写 `/var/lib/fluxdown-offline-worker/`
//! （日志在其 `logs/` 下）。

use std::path::PathBuf;
use std::process::ExitCode;

use fluxdown_engine::logger;
use fluxdown_offline_worker::config::{
    DEFAULT_CONFIG_PATH, DEFAULT_STATE_DIR, StateDirs, WorkerConfig,
};
use fluxdown_offline_worker::worker::{self, Exit, WorkerOptions};
use tokio_util::sync::CancellationToken;

/// mimalloc 全局分配器：多线程 tokio 下吞吐与内存碎片均优于 musl/glibc 默认分配器。
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

struct Args {
    config: PathBuf,
    state_dir: PathBuf,
}

fn parse_args() -> Result<Option<Args>, String> {
    let mut config = PathBuf::from(DEFAULT_CONFIG_PATH);
    let mut state_dir = PathBuf::from(DEFAULT_STATE_DIR);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => {
                config = args.next().ok_or("--config 需要一个路径")?.into();
            }
            "--state-dir" => {
                state_dir = args.next().ok_or("--state-dir 需要一个目录")?.into();
            }
            "--version" | "-V" => {
                println!("{}", worker::CURRENT_VERSION);
                return Ok(None);
            }
            "--help" | "-h" => {
                println!(
                    "fluxdown-offline-worker [--config <路径>] [--state-dir <目录>] [--version]"
                );
                return Ok(None);
            }
            other => return Err(format!("未知参数: {other}")),
        }
    }
    Ok(Some(Args { config, state_dir }))
}

/// SIGTERM / SIGINT 触发取消（systemd stop 发 SIGTERM）。
fn watch_signals(shutdown: CancellationToken) -> std::io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    tokio::spawn(async move {
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
        shutdown.cancel();
    });
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(Some(args)) => args,
        Ok(None) => return ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::from(2);
        }
    };
    let config = match WorkerConfig::load(&args.config) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("fluxdown-offline-worker: {error}");
            return ExitCode::FAILURE;
        }
    };
    let dirs = StateDirs::new(args.state_dir);
    if let Err(error) = std::fs::create_dir_all(&dirs.root) {
        eprintln!("fluxdown-offline-worker: 创建状态目录失败: {error}");
        return ExitCode::FAILURE;
    }
    if let Err(error) = logger::init_with_dir(&dirs.root) {
        eprintln!("fluxdown-offline-worker: 日志初始化失败: {error}");
        return ExitCode::FAILURE;
    }
    let exe_path = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("fluxdown-offline-worker: 无法确定自身路径: {error}");
            return ExitCode::FAILURE;
        }
    };
    let shutdown = CancellationToken::new();
    if let Err(error) = watch_signals(shutdown.clone()) {
        eprintln!("fluxdown-offline-worker: 信号监听失败: {error}");
        return ExitCode::FAILURE;
    }
    match worker::run(WorkerOptions::new(config, dirs, exe_path, shutdown)).await {
        Ok(Exit::Shutdown | Exit::Parked) => ExitCode::SUCCESS,
        // 升级已装好：以 0 退出，systemd 的 `Restart=always` 会拉起新版本。
        Ok(Exit::Upgraded) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(%error, "worker stopped");
            eprintln!("fluxdown-offline-worker: {error}");
            ExitCode::FAILURE
        }
    }
}
