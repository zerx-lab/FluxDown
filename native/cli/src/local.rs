//! B 模式：内嵌 [`fluxdown_engine::Engine`] 的一次性独立下载（`fluxdown add --local`）。
//!
//! 不连接运行中的 App/headless server，在本进程内构造引擎、创建任务、阻塞等待至
//! 终态后退出。与 A 模式共享同一数据目录/SQLite（安装模式），任务对 App/server 可见。
//!
//! 结构照 `native/engine/examples/headless_download.rs`：直接 `&mut Engine` 顺序调用，
//! 不搭 actor（一次性进程仅单一调用方）。HLS/BT 走 [`NoopSelection`]（HLS 取最高码率、
//! BT 下全部文件）；进度经 [`progress_reporter`] 排空并落 DB（不排空会因通道背压卡死）。

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use fluxdown_cli::client::ClientError;
use fluxdown_cli::exit::ExitCode;
use fluxdown_engine::bt_config::BtConfig;
use fluxdown_engine::db::{Db, DbError};
use fluxdown_engine::download_manager::{NewTaskSpec, progress_reporter};
use fluxdown_engine::events::EventSink;
use fluxdown_engine::proxy_config::ProxyConfig;
use fluxdown_engine::{Engine, EngineConfig, NoopSelection, NoopSink};

use crate::AddArgs;

/// 在本进程内嵌引擎完成 `add --local` 下载：收集 URL → 解析数据目录/落盘目录 →
/// 构造 [`Engine`] → 排空进度通道 → 逐 URL `create_task` → 等待全部终态或 Ctrl-C →
/// 按终态 DB 状态映射 aria2 退出码。返回的 [`ClientError`] 携带退出码，由 `run()` 打印。
pub async fn run_add_local(args: AddArgs, json: bool, data_dir: &Path) -> Result<(), ClientError> {
    // `--pause` 建的是暂停任务，永远到不了终态；与「阻塞至完成」的
    // B 模式语义矛盾，显式拒绝而非静默挂死。
    if args.pause {
        return Err(ClientError::new(
            "--pause conflicts with --local (a paused task never finishes); \
             use --pause against a running App/server instead",
            ExitCode::BadRequest,
        ));
    }
    // 1) 收集 URL（复用 A 模式约定：命令行 URL + -i 文件；空列表 → BadRequest）。
    let mut urls = args.urls.clone();
    if let Some(f) = &args.input_file {
        match crate::read_url_file(f) {
            Ok(mut extra) => urls.append(&mut extra),
            Err(e) => return Err(ClientError::new(e, ExitCode::BadRequest)),
        }
    }
    if urls.is_empty() {
        return Err(ClientError::new(
            "no URLs given (pass URLs or -i <file>)",
            ExitCode::BadRequest,
        ));
    }

    // 2) 数据目录 + 写入者租约 + 落盘目录（优先级：-d > 共享库 default_save_dir 配置 > 当前工作目录）。
    //    必须先取得租约再打开库：Db::open 会在运行中的 App/daemon 的库上执行 schema 初始化。
    let (db, write_guard) = Db::open_exclusive(data_dir).await.map_err(|e| match e {
        DbError::WriterLeaseHeld(lock_path) => ClientError::new(
            format!(
                "data dir is in use by another FluxDown engine (lock: {lock_path}). \
                 Quit the running app / daemon / server first, or drop --local to talk to it over HTTP."
            ),
            ExitCode::BadRequest,
        ),
        other => ClientError::new(other.to_string(), ExitCode::Unknown),
    })?;
    let explicit_dir = args.dir.filter(|dir| !dir.trim().is_empty());
    let default_save_dir = resolve_default_save_dir(&db, explicit_dir.as_deref()).await?;
    let save_dir = explicit_dir.unwrap_or_else(|| default_save_dir.clone());

    // 3) 构造引擎（NoopSink/NoopSelection：无 UI 交互，HLS 取最高码率、BT 全下）。
    let sink: Arc<dyn EventSink> = Arc::new(NoopSink);
    let cfg = EngineConfig {
        max_concurrent: 4,
        speed_limit_bps: 0,
        upload_limit_bps: 0,
        default_save_dir,
        app_data_dir: data_dir.to_string_lossy().into_owned(),
        bt_config: BtConfig::default(),
        proxy_config: ProxyConfig::default(),
        user_agent: args.user_agent.clone().unwrap_or_default(),
        data_dir_override: Some(data_dir.to_path_buf()),
        database_url: None,
    };
    let mut engine = Engine::from_db(cfg, db, write_guard, sink.clone(), Arc::new(NoopSelection))
        .await
        .map_err(|e| ClientError::new(e.to_string(), ExitCode::Unknown))?;
    // This one-shot host exits after the first finished attempt and has no
    // task retry consumer. Do not schedule recovery that cannot run.
    engine.manager.set_max_auto_retries(0);

    // 排空进度通道：段协调器每 ~200ms 阻塞 send，通道满（容量 8192）会卡死下载。
    // 接入 progress_reporter，并把 downloaded_bytes 落 DB。
    if let Some(prx) = engine.manager.take_progress_rx() {
        tokio::spawn(progress_reporter(
            prx,
            engine.db.clone(),
            engine.activity_sink.clone(),
        ));
    }
    let mut done_rx = engine
        .manager
        .take_done_rx()
        .ok_or_else(|| ClientError::new("engine done channel unavailable", ExitCode::Unknown))?;

    // 4) 逐 URL 建任务；仅成功者（create_task 返 Some）进入等待集合。
    let multi = urls.len() > 1;
    let mut created_ids: Vec<String> = Vec::with_capacity(urls.len());
    let mut first_err: Option<ClientError> = None;
    for url in &urls {
        let id = engine
            .manager
            .create_task(NewTaskSpec {
                url: url.clone(),
                save_dir: save_dir.clone(),
                file_name: if multi {
                    String::new()
                } else {
                    args.out.clone().unwrap_or_default()
                },
                segments: args.segments.unwrap_or(0),
                cookies: args.cookies.clone().unwrap_or_default(),
                referrer: args.referrer.clone().unwrap_or_default(),
                proxy_url: args.proxy.clone().unwrap_or_default(),
                user_agent: args.user_agent.clone().unwrap_or_default(),
                queue_id: args.queue.clone().unwrap_or_default(),
                checksum: args.checksum.clone().unwrap_or_default(),
                http_user: args.http_user.clone().unwrap_or_default(),
                http_password: args.http_passwd.clone().unwrap_or_default(),
                save_site_auth: args.save_auth,
                ..Default::default()
            })
            .await;
        match id {
            Some(id) => created_ids.push(id),
            None => {
                eprintln!("fluxdown: failed to create task for {url}");
                if first_err.is_none() {
                    first_err = Some(ClientError::new(
                        format!("failed to create task for {url}"),
                        ExitCode::Unknown,
                    ));
                }
            }
        }
    }
    if created_ids.is_empty() {
        return Err(
            first_err.unwrap_or_else(|| ClientError::new("no task created", ExitCode::Unknown))
        );
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&created_ids).unwrap_or_default()
        );
    } else {
        for id in &created_ids {
            println!("added {id}");
        }
    }

    // 5) 等待全部终态或 Ctrl-C（无墙钟超时：跑到完成/中断，引擎内部超时处理卡顿）。
    let mut remaining: HashSet<String> = created_ids.iter().cloned().collect();
    while !remaining.is_empty() {
        tokio::select! {
            maybe_done = done_rx.recv() => {
                let Some(done) = maybe_done else { break };
                engine.manager.on_task_done(&done).await; // 内部 drain_queue 推进排队任务
                if matches!(done.phase, fluxdown_engine::download_manager::TaskDonePhase::Finished) {
                    remaining.remove(&done.task_id);
                }
            }
            signal = tokio::signal::ctrl_c() => {
                for id in &remaining {
                    engine.manager.pause_task(id).await; // pause 保留续传语义（非 cancel）
                }
                if let Err(error) = engine.db.wal_checkpoint().await {
                    eprintln!("fluxdown: checkpoint after interruption failed: {error}");
                }
                return Err(match signal {
                    Ok(()) => ClientError::new("interrupted; downloads unfinished", ExitCode::Unfinished),
                    Err(error) => ClientError::new(format!("failed to listen for interruption: {error}"), ExitCode::Unknown),
                });
            }
        }
    }

    // 6) 按终态 DB 状态映射退出码；取首个非成功（若创建阶段已有错误则沿用）。
    for id in &created_ids {
        let task = engine
            .db
            .load_task_by_id(id)
            .await
            .map_err(|e| ClientError::new(e.to_string(), ExitCode::Unknown))?;
        if let Some(t) = task
            && t.status == 4
            && first_err.is_none()
        {
            first_err = Some(ClientError::new(
                t.error_message.clone(),
                classify_error(&t.error_message),
            ));
        }
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Resolve the engine's default directory independently of the task's `-d` override.
/// Untracked files may be reused from this root, not from arbitrary destinations.
///
/// `db` 必须是已持有写入者租约的句柄，避免在别的引擎正在使用的库上执行 schema 初始化。
async fn resolve_default_save_dir(
    db: &Db,
    explicit_dir: Option<&str>,
) -> Result<String, ClientError> {
    let save_dir = db
        .get_config("default_save_dir")
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    if !save_dir.trim().is_empty() {
        return Ok(save_dir);
    }
    match std::env::current_dir() {
        Ok(dir) => Ok(dir.to_string_lossy().into_owned()),
        // An absolute destination can work without a default untracked-file reuse root.
        Err(_) if explicit_dir.is_some_and(|dir| Path::new(dir).is_absolute()) => Ok(String::new()),
        Err(e) => Err(ClientError::new(
            format!("cannot resolve current dir: {e}"),
            ExitCode::Unknown,
        )),
    }
}

/// status=4 的最佳努力退出码。引擎 `error_message` 是非稳定的人类可读串，故只识别
/// 最鲁棒的超时信号，其余归 [`ExitCode::Unknown`]（脚本靠非零判失败即可；细分待
/// 引擎暴露结构化错误枚举）。
fn classify_error(msg: &str) -> ExitCode {
    let m = msg.to_ascii_lowercase();
    if m.contains("timed out") || m.contains("timeout") {
        ExitCode::Timeout
    } else {
        ExitCode::Unknown
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use clap::Parser;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    use super::*;
    use crate::{Cli, Command};

    struct TestDir(PathBuf);

    impl Drop for TestDir {
        fn drop(&mut self) {
            if let Err(error) = std::fs::remove_dir_all(&self.0) {
                eprintln!("CLI test directory cleanup failed: {error}");
            }
        }
    }

    #[tokio::test]
    async fn local_add_uses_configured_reuse_root_with_custom_destination() {
        let root = TestDir(std::env::temp_dir().join(format!(
            "fluxdown-cli-reuse-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        )));
        let data_dir = root.0.join("data");
        let configured = root.0.join("configured");
        let destination = root.0.join("destination");
        for dir in [&data_dir, &configured, &destination] {
            std::fs::create_dir_all(dir).unwrap();
        }
        {
            let (db, _lease) = Db::open_exclusive(&data_dir).await.unwrap();
            db.set_config("default_save_dir", configured.to_str().unwrap())
                .await
                .unwrap();
        }
        let original = configured.join("original.bin");
        std::fs::write(&original, b"abc").unwrap();
        std::fs::write(destination.join("untracked-cached.bin"), b"abc").unwrap();
        std::fs::write(destination.join("untracked-fresh.bin"), b"a").unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let mut socket = BufReader::new(socket);
                let mut line = String::new();
                if socket.read_line(&mut line).await.unwrap() == 0 {
                    continue;
                }
                let head = line.starts_with("HEAD ");
                let body: &[u8] = if line.contains("/cached.bin ") {
                    b"abc"
                } else {
                    b"a"
                };
                loop {
                    line.clear();
                    if socket.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                if let Err(error) = socket.write_all(response.as_bytes()).await {
                    eprintln!("CLI fixture response headers could not be sent: {error}");
                    continue;
                }
                if !head && let Err(error) = socket.write_all(body).await {
                    eprintln!("CLI fixture response body could not be sent: {error}");
                }
            }
        });

        for (file, digest) in [
            (
                "cached.bin",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            (
                "fresh.bin",
                "ca978112ca1bbdcafac231b39a23dc4da786eff8147c4e72b9807785afee48bb",
            ),
        ] {
            let url = format!("http://{address}/{file}");
            let checksum = format!("sha256={digest}");
            let cli = Cli::try_parse_from([
                "fluxdown",
                "add",
                "--local",
                "-d",
                destination.to_str().unwrap(),
                "-o",
                file,
                "-s",
                "1",
                "--checksum",
                &checksum,
                &url,
            ])
            .unwrap();
            let Command::Add(args) = cli.command else {
                unreachable!();
            };
            tokio::time::timeout(
                Duration::from_secs(10),
                run_add_local(*args, false, &data_dir),
            )
            .await
            .unwrap()
            .unwrap();
        }
        server.abort();

        let (db, _lease) = Db::open_exclusive(&data_dir).await.unwrap();
        let tasks = db.load_all_tasks().await.unwrap();
        let reused = tasks
            .iter()
            .find(|task| task.url.ends_with("/cached.bin"))
            .unwrap();
        assert!(reused.duplicate_download);
        assert_eq!(
            Path::new(&reused.save_dir).join(&reused.file_name),
            original
        );
        assert!(!destination.join("cached.bin").exists());
        let fresh = tasks
            .iter()
            .find(|task| task.url.ends_with("/fresh.bin"))
            .unwrap();
        assert!(!fresh.duplicate_download);
        let path = Path::new(&fresh.save_dir).join(&fresh.file_name);
        assert_eq!(path, destination.join("fresh.bin"));
        assert_eq!(std::fs::read(path).unwrap(), b"a");
    }
}
