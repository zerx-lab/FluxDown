//! 共享会话、做种接回与监听。

use super::*;

/// 追加 tracker 并入磁力链接后，librqbit 解析出的 tracker = 原有 + 追加
/// （含需转义的查询串），已有的不重复。
#[test]
fn magnet_with_trackers_round_trips_through_librqbit_parser() {
    let magnet = "magnet:?xt=urn:btih:def7006974f228ca39c44c806a0fb839a0469c97\
                      &dn=ubuntu&tr=udp%3A%2F%2Fa.example%3A80%2Fannounce";
    let extra = vec![
        "udp://a.example:80/announce".to_string(),
        "https://b.example/announce?passkey=x&y=1".to_string(),
    ];
    let merged = crate::bt_downloader::session::magnet_with_trackers(magnet, &extra);
    let parsed = librqbit::Magnet::parse(&merged).expect("valid magnet");
    assert_eq!(
        parsed.trackers,
        [
            "udp://a.example:80/announce",
            "https://b.example/announce?passkey=x&y=1"
        ]
    );
    assert_eq!(parsed.name.as_deref(), Some("ubuntu"));
}

/// 默认范围只有一个端口，被占用时会话仍要能启动，实际端口从状态里看得到（#1491）。
#[test]
fn shared_bt_session_falls_back_to_a_system_port_when_the_range_is_unavailable()
-> Result<(), Box<dyn std::error::Error>> {
    let work = tempfile::tempdir()?;
    let work_string = work.path().to_string_lossy().into_owned();
    let occupied = std::net::TcpListener::bind(("0.0.0.0", 0))?;
    let port = occupied.local_addr()?.port();
    let config = super::super::BtConfig {
        enable_dht: false,
        enable_upnp: false,
        port_start: port,
        port_end: port,
        ..Default::default()
    };
    let session = crate::bt_downloader::session::SharedBtSession::new(
        &work_string,
        &work_string,
        0,
        0,
        &config,
        None,
        None,
    )?;
    let listen_addr = session.session.listen_addr().ok_or("listener address")?;
    assert_ne!(listen_addr.port(), port);
    let status = session.port_status();
    assert!(status.running);
    assert_eq!(status.listen_port, listen_addr.port());
    Ok(())
}

#[test]
fn shared_bt_session_uses_next_port_when_range_start_is_occupied()
-> Result<(), Box<dyn std::error::Error>> {
    let work = tempfile::tempdir()?;
    let work_string = work.path().to_string_lossy().into_owned();
    // 相邻端口探测后要先放开才能交给会话，其间可能被并行的测试占走：换一对再试。
    let mut last_error = None;
    for _ in 0..64 {
        let listener = std::net::TcpListener::bind(("[::]", 0))
            .or_else(|_| std::net::TcpListener::bind(("0.0.0.0", 0)))?;
        let port_start = listener.local_addr()?.port();
        // 双栈监听已占住 IPv4 时这里会失败，端口照样是占用的。
        let _ipv4 = std::net::TcpListener::bind(("0.0.0.0", port_start));
        let Some(port_end) = port_start.checked_add(1) else {
            continue;
        };
        if std::net::TcpListener::bind(("0.0.0.0", port_end)).is_err() {
            continue;
        }
        let config = super::super::BtConfig {
            enable_dht: false,
            enable_upnp: false,
            port_start,
            port_end,
            ..Default::default()
        };
        let session = match crate::bt_downloader::session::SharedBtSession::new(
            &work_string,
            &work_string,
            0,
            0,
            &config,
            None,
            None,
        ) {
            Ok(session) => session,
            Err(error) => {
                last_error = Some(error.to_string());
                continue;
            }
        };
        let listen_addr = session.session.listen_addr().ok_or("listener address")?;
        if listen_addr.port() != port_end {
            // 端口被并行的测试占走时会话改用系统分配的端口，换一对再试。
            last_error = Some(format!("listening on {listen_addr} instead of {port_end}"));
            continue;
        }
        let status = session.port_status();
        assert!(status.running);
        assert_eq!(status.listen_port, port_end);
        assert!(status.mappings.is_empty());
        return Ok(());
    }
    Err(format!("no free successor port was used: {last_error:?}").into())
}

/// 生产构造路径：策略对象经 `SharedBtSession::new` 装进 librqbit 会话——被封禁的地址在握手前
/// 就被拒绝（计入拦截数）、受限队列速率在挂接时下发、会话关停后宿主的会话任务随之结束。
#[test]
fn session_with_the_guard_policy_refuses_banned_peers_and_stops_with_the_session() {
    use crate::bt_guard::{BtGuard, BtGuardConfig, BtGuardHost, FilterAction, NewEntry};
    use std::io::Read as _;
    use std::sync::Arc;
    use std::time::Duration;

    let runtime = tokio::runtime::Runtime::new().expect("test runtime");
    let guard = Arc::new(BtGuard::new(BtGuardConfig {
        skip_lan: false,
        throttle_kib: 48,
        ..BtGuardConfig::default()
    }));
    let host = runtime.block_on(async {
        let db = crate::db::Db::connect("sqlite::memory:")
            .await
            .expect("memory db");
        BtGuardHost::new(
            Arc::clone(&guard),
            db,
            Arc::new(crate::NoopSink),
            crate::proxy_config::ProxyConfig::default(),
        )
    });
    guard
        .add_entry(NewEntry {
            cidr: "127.0.0.1/32".to_owned(),
            action: FilterAction::Ban,
            duration_secs: None,
            reason: String::new(),
        })
        .expect("ban entry");

    let port = std::net::TcpListener::bind(("127.0.0.1", 0))
        .expect("probe port")
        .local_addr()
        .expect("probe addr")
        .port();
    let work = unique_test_dir("guard_policy_session");
    std::fs::create_dir_all(&work).expect("test directory");
    let work_string = work.to_string_lossy().into_owned();
    let config = super::super::BtConfig {
        enable_dht: false,
        enable_upnp: false,
        port_start: port,
        port_end: port,
        ..Default::default()
    };
    let session = Arc::new(
        crate::bt_downloader::session::SharedBtSession::new(
            &work_string,
            &work_string,
            0,
            0,
            &config,
            None,
            Some(host.policy()),
        )
        .expect("BT session with a policy"),
    );
    let bound = session
        .session()
        .listen_addr()
        .expect("listener address")
        .port();
    runtime.block_on(async { host.attach(&session.session(), session.closing_token()) });
    assert!(host.session_active());
    assert_eq!(
        session
            .session()
            .throttled_upload_bps()
            .map(std::num::NonZeroU32::get),
        Some(48 * 1024)
    );

    // 被封禁的回环地址：连接被接受后立即丢弃（读到 EOF / 复位），不会进入握手。
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", bound)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    let mut buf = [0u8; 1];
    assert!(matches!(stream.read(&mut buf), Ok(0) | Err(_)));
    assert_eq!(guard.stats().blocked_connections, 1);

    session.shutdown();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while host.session_active() {
        assert!(
            std::time::Instant::now() < deadline,
            "the guard session task must stop with the session"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    runtime.block_on(host.shutdown());
    drop(session);
    drop(runtime);
    std::fs::remove_dir_all(work).expect("remove test directory");
}

// -------------------------------------------------------------------------
// clear_stale_session_state — session.json removed, .bitv/.torrent kept
// (BUG-BT-RESUME-FROM-ZERO regression).
// -------------------------------------------------------------------------

#[test]
fn clear_stale_session_state_keeps_fastresume_files() {
    let dir = std::env::temp_dir().join(format!(
        "fluxdown_bt_session_test_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let session_json = dir.join("session.json");
    let session_tmp = dir.join("session.json.tmp");
    let bitv = dir.join("d5146f69f1bb6b9d95c8270769ebca7f82c2936a.bitv");
    let torrent = dir.join("d5146f69f1bb6b9d95c8270769ebca7f82c2936a.torrent");
    std::fs::write(&session_json, b"{\"torrents\":{}}")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(&session_tmp, b"{}")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(&bitv, [0xFFu8; 16]).expect("write bitfield fixture");
    std::fs::write(&torrent, b"d8:announce0:e")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

    crate::bt_downloader::session::clear_stale_session_state(&dir);

    // session.json (+ .tmp) must be gone so librqbit does not restore
    // stale torrents; fastresume bitfields and torrent caches must stay.
    assert!(!session_json.exists(), "session.json must be removed");
    assert!(!session_tmp.exists(), "session.json.tmp must be removed");
    assert!(bitv.exists(), ".bitv fastresume bitfield must be preserved");
    assert!(
        torrent.exists(),
        ".torrent metadata cache must be preserved"
    );

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

/// I2P 设置 → 会话选项：关闭时不建；SAM 地址按主机 + 端口解析，混合模式透传；解析不出
/// 地址时关闭 I2P 而不是让会话建不起来。
#[test]
fn i2p_settings_map_to_session_options() {
    let mut config = crate::bt_config::BtConfig::default();
    assert!(
        super::super::i2p_options(&config).is_none(),
        "off by default"
    );
    config.i2p_enabled = true;
    config.i2p_sam_host = " 127.0.0.1 ".to_owned();
    config.i2p_sam_port = 7657;
    config.i2p_mixed = true;
    let options = super::super::i2p_options(&config).expect("enabled");
    assert_eq!(options.sam_addr, "127.0.0.1:7657".parse().expect("addr"));
    assert!(options.mixed_mode);
}
