//! 站点代理规则在任务级出口决策（`task_http_context`）与 Auto 故障转移上的行为。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio_util::sync::CancellationToken;

use super::{
    BtConfig, Db, DownloadManager, DownloadManagerConfig, EngineEvent, EventSink, NewTaskSpec,
    ProxyConfig, TaskDone, TaskDonePhase,
};
use crate::download_manager::run_registry::ActiveRun;
use crate::downloader::outcome::WorkerOutcome;
use crate::model::MAIN_QUEUE_ID;
use crate::pac_route::PacRouting;
use crate::protocol_proxy::DownloadProtocol;

#[derive(Default)]
struct NullSink(Mutex<Vec<EngineEvent>>);

impl EventSink for NullSink {
    fn emit(&self, event: EngineEvent) {
        self.0.lock().expect("event sink lock").push(event);
    }
}

async fn fixture(config: &[(&str, &str)]) -> (Db, DownloadManager) {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("memory database");
    db.seed_builtin_queues().await.expect("builtin queues");
    let map: HashMap<String, String> = config
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    let mut manager = DownloadManager::new(
        db.clone(),
        DownloadManagerConfig {
            max_concurrent: 5,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: std::env::temp_dir().to_string_lossy().into_owned(),
            app_data_dir: String::new(),
            data_dir: std::env::temp_dir(),
            bt_config: BtConfig::default(),
            proxy_config: ProxyConfig::from_config_map(&map),
            user_agent: String::new(),
        },
        Arc::new(NullSink::default()),
        Arc::new(crate::NoopSelection),
    )
    .expect("download manager");
    manager.set_protocol_proxies(&map);
    (db, manager)
}

const RULE: &str = r#"[{"id":"a","match":"regex","pattern":"/dl/","action":"custom","proxy":"http://127.0.0.1:9"}]"#;

#[tokio::test]
async fn matching_rule_decides_the_task_egress_in_mode_none() {
    let (_db, manager) = fixture(&[("proxy_mode", "none"), ("proxy_rules", RULE)]).await;
    let egress = manager
        .task_http_context(
            ("https://a.test/dl/x", DownloadProtocol::Http, None),
            "",
            "",
            MAIN_QUEUE_ID,
            false,
            None,
        )
        .expect("task egress");
    assert_eq!(egress.route, "rule:custom");
    assert_eq!(egress.proxy.port, 9);
    assert_eq!(egress.proxy.host, "127.0.0.1");
    let router = egress.router.expect("router");
    assert_eq!(router.base_rule(), Some(0));
    assert_eq!(egress.pac, PacRouting::Off);
    assert!(egress.auto_ctx.is_none());
}

#[tokio::test]
async fn unmatched_url_in_auto_mode_keeps_the_auto_decision_and_has_no_base_rule() {
    let (_db, manager) = fixture(&[
        ("proxy_mode", "auto"),
        ("proxy_type", "http"),
        ("proxy_host", "127.0.0.1"),
        ("proxy_port", "9"),
        ("proxy_rules", RULE),
    ])
    .await;
    let egress = manager
        .task_http_context(
            ("https://b.test/x", DownloadProtocol::Http, None),
            "",
            "",
            MAIN_QUEUE_ID,
            false,
            None,
        )
        .expect("task egress");
    assert!(!crate::route::is_rule_label(egress.route));
    let router = egress.router.expect("router");
    assert_eq!(router.base_rule(), None);
    assert_eq!(egress.pac, PacRouting::Auto);
}

#[tokio::test]
async fn task_level_proxy_ignores_rules_entirely() {
    let (_db, manager) = fixture(&[("proxy_mode", "none"), ("proxy_rules", RULE)]).await;
    let egress = manager
        .task_http_context(
            ("https://a.test/dl/x", DownloadProtocol::Http, None),
            "direct://",
            "",
            MAIN_QUEUE_ID,
            false,
            None,
        )
        .expect("task egress");
    assert!(egress.router.is_none());
    assert_eq!(egress.route, crate::route::TASK_DIRECT);
}

/// 用不了的单次代理没有出口：既不退回全局出口，也不直连。
#[tokio::test]
async fn unusable_task_proxy_has_no_egress() {
    let (_db, manager) = fixture(&[("proxy_mode", "none")]).await;
    for bad in [
        "http://bad host:80",
        "socks5://:1080",
        "http://",
        "http://host:0",
    ] {
        let egress = manager.task_http_context(
            ("https://a.test/x", DownloadProtocol::Http, None),
            bad,
            "",
            MAIN_QUEUE_ID,
            false,
            None,
        );
        assert!(egress.is_err(), "{bad}");
    }
}

#[tokio::test]
async fn protocol_fallback_respects_task_and_site_precedence() {
    let (_db, manager) = fixture(&[
        ("proxy_mode", "auto"),
        ("proxy_rules", RULE),
        ("proxy_protocol_http", "http://127.0.0.1:1080"),
        ("proxy_protocol_hls", "direct://"),
        ("proxy_protocol_ftp", "socks5://127.0.0.1:1081"),
    ])
    .await;
    for (url, task_proxy, port, pac) in [
        ("https://host.test/a.zip", "", 1080, PacRouting::Off),
        ("https://host.test/live.m3u8", "", 0, PacRouting::Off),
        ("ftp://host.test/a.zip", "", 1081, PacRouting::Off),
        ("https://host.test/a.mpd", "", 0, PacRouting::Auto),
        ("https://host.test/dl/a.zip", "", 9, PacRouting::Off),
        (
            "https://host.test/dl/a.zip",
            "direct://",
            0,
            PacRouting::Off,
        ),
    ] {
        let protocol = DownloadProtocol::for_http_family(url, false);
        let egress = manager
            .task_http_context(
                (url, protocol, None),
                task_proxy,
                "",
                MAIN_QUEUE_ID,
                false,
                None,
            )
            .expect("task egress");
        if pac == PacRouting::Off {
            assert_eq!(egress.proxy.port, port, "{url}");
            assert!(egress.auto_ctx.is_none(), "{url}");
        }
        assert_eq!(egress.pac, pac, "{url}");
    }
}

async fn failover_pending_after_transport_error(auto_route: &str, override_url: &str) -> bool {
    let (db, mut manager) = fixture(&[
        ("proxy_mode", "auto"),
        ("proxy_type", "http"),
        ("proxy_host", "127.0.0.1"),
        ("proxy_port", "9"),
        ("proxy_protocol_http", override_url),
    ])
    .await;
    let id = manager
        .create_task(NewTaskSpec {
            url: "https://failover.test/file.bin".into(),
            save_dir: std::env::temp_dir().to_string_lossy().into_owned(),
            file_name: "file.bin".into(),
            hint_file_size: 1,
            start_paused: true,
            ..Default::default()
        })
        .await
        .expect("task");
    db.update_task_status(&id, 4, "error sending request: connection refused")
        .await
        .expect("status");
    db.set_task_auto_route(&id, auto_route)
        .await
        .expect("route label");
    manager.runs.insert_active(
        id.clone(),
        ActiveRun {
            awaiting_decision: false,
            hls_discard: None,
            token: CancellationToken::new(),
            generation: 1,
            handle: None,
            is_bt: false,
            queue_id: MAIN_QUEUE_ID.into(),
            site_user_agent_rules: None,
            active_identity: None,
        },
    );
    manager
        .handle_task_done(TaskDone {
            task_id: id.clone(),
            generation: 1,
            phase: TaskDonePhase::Finished(WorkerOutcome::Committed(None)),
        })
        .await;
    manager.retry.failover(&id).is_some()
}

#[tokio::test]
async fn rule_routed_task_is_not_failed_over_by_auto() {
    assert!(
        !failover_pending_after_transport_error("rule:custom", "").await,
        "a rule-decided exit must not be retried through another path"
    );
    if crate::route_health::network_reachable() {
        assert!(
            failover_pending_after_transport_error("direct", "").await,
            "control: a plain Auto direct task is failed over to the proxy"
        );
        assert!(
            failover_pending_after_transport_error("", "").await,
            "legacy tasks without a recorded route can still use Auto failover"
        );
    }
}

#[tokio::test]
async fn protocol_override_never_fails_over_to_the_global_proxy() {
    assert!(!failover_pending_after_transport_error("", "direct://").await);
    assert!(
        !failover_pending_after_transport_error(crate::protocol_proxy::PROXY_ROUTE, "").await,
        "an in-flight fixed route is not an Auto route even after its setting is cleared"
    );
}

/// 只应答一种内容的 HTTP 端点，记录收到的请求头；既可当源站也可当 HTTP 代理。
async fn torrent_endpoint() -> (u16, Arc<Mutex<Vec<String>>>) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind endpoint");
    let port = listener.local_addr().expect("endpoint address").port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&requests);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                match stream.read_u8().await {
                    Ok(byte) => head.push(byte),
                    Err(_) => break,
                }
            }
            seen.lock()
                .expect("request log")
                .push(String::from_utf8_lossy(&head).into_owned());
            let reply = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nde";
            if stream.write_all(reply).await.is_err() {
                break;
            }
        }
    });
    (port, requests)
}

async fn fetch_torrent_url(
    manager: &DownloadManager,
    url: &str,
    proxy_url: &str,
) -> Result<Vec<u8>, String> {
    manager
        .torrent_url_fetch_future(crate::download_manager::TorrentUrlFetch {
            url: url.to_owned(),
            cookies: "session=1".to_owned(),
            proxy_url: proxy_url.to_owned(),
            ..Default::default()
        })
        .await
        .await
}

/// `.torrent` 链接的取种请求与普通 HTTP 任务同序选出口：单次代理 > 站点规则 > HTTP 协议代理 >
/// 全局设置。协议代理是固定出口，Auto 模式下也不改道。
#[tokio::test]
async fn torrent_url_fetch_uses_the_http_protocol_proxy() {
    let (origin, direct) = torrent_endpoint().await;
    let (relay, relayed) = torrent_endpoint().await;
    let url = format!("http://127.0.0.1:{origin}/dl/a.torrent");
    // 环回地址总是绕过代理，所以经代理的用例换成解析不了的域名：没走代理就必然失败。
    let remote = "http://torrent.invalid/dl/a.torrent";
    let relay_port = relay.to_string();
    let relay = format!("http://127.0.0.1:{relay_port}");
    let dead = "http://127.0.0.1:9";
    let rule = format!(
        r#"[{{"id":"a","match":"regex","pattern":"/dl/","action":"custom","proxy":"{relay}"}}]"#
    );
    let count = |log: &Arc<Mutex<Vec<String>>>| log.lock().expect("request log").len();

    let (_db, manager) = fixture(&[("proxy_mode", "none"), ("proxy_protocol_http", &relay)]).await;
    assert_eq!(
        fetch_torrent_url(&manager, remote, "").await,
        Ok(b"de".to_vec())
    );
    assert_eq!((count(&direct), count(&relayed)), (0, 1), "protocol proxy");
    let head = relayed.lock().expect("request log")[0].clone();
    assert!(head.starts_with(&format!("GET {remote} ")), "{head}");
    assert!(head.contains("session=1"), "{head}");

    // Auto 的候选代理可用，仍不改道。
    let (_db, manager) = fixture(&[
        ("proxy_mode", "auto"),
        ("proxy_type", "http"),
        ("proxy_host", "127.0.0.1"),
        ("proxy_port", &relay_port),
        ("proxy_protocol_http", dead),
    ])
    .await;
    let error = fetch_torrent_url(&manager, remote, "")
        .await
        .expect_err("the proxy is unreachable");
    assert!(error.contains(" → "), "names the root cause: {error}");
    assert_eq!((count(&direct), count(&relayed)), (0, 1), "no failover");

    let (_db, manager) = fixture(&[("proxy_mode", "none"), ("proxy_protocol_http", "bad")]).await;
    assert!(fetch_torrent_url(&manager, &url, "").await.is_err());
    assert_eq!((count(&direct), count(&relayed)), (0, 1), "fails closed");
    // 单次代理优先，无效的协议代理设置不参与。
    assert!(fetch_torrent_url(&manager, remote, &relay).await.is_ok());
    assert_eq!((count(&direct), count(&relayed)), (0, 2), "task proxy");

    let (_db, manager) = fixture(&[
        ("proxy_mode", "none"),
        ("proxy_protocol_http", dead),
        ("proxy_rules", &rule),
    ])
    .await;
    assert!(fetch_torrent_url(&manager, remote, "").await.is_ok());
    assert_eq!((count(&direct), count(&relayed)), (0, 3), "site rule");
}

/// 没指定队列的取种请求归入内置主队列，用它的 User-Agent。
#[tokio::test]
async fn torrent_url_fetch_without_a_queue_uses_the_main_queue_user_agent() {
    let (origin, direct) = torrent_endpoint().await;
    let (_db, mut manager) = fixture(&[("proxy_mode", "none")]).await;
    manager.load_queues().await;
    manager
        .queue
        .settings
        .get_mut(MAIN_QUEUE_ID)
        .expect("main queue")
        .default_user_agent = "queue-agent".to_owned();
    let url = format!("http://127.0.0.1:{origin}/a.torrent");
    assert!(fetch_torrent_url(&manager, &url, "").await.is_ok());
    let head = direct.lock().expect("request log")[0].to_ascii_lowercase();
    assert!(head.contains("user-agent: queue-agent"), "{head}");
}
