use std::sync::Arc;

use serde_json::json;

use super::{
    MAX_BATCH_ITEMS, NmhService, PipeMessage, SNIFF_REPLY_BUDGET, handle_stream, ping_stream,
    requires_updated_extension_for_browser_handoff, select_task_briefs, socket_path_under,
};
/// 与 `native/nmh/src/main.rs` 的 `unix_socket_lives_in_a_private_per_user_ipc_dir`
/// 使用同一组字面量：agent 与中继各自推导端点，必须算出同一路径。
#[test]
fn unix_socket_lives_in_a_private_per_user_ipc_dir() {
    let (home, expected) = if cfg!(target_os = "macos") {
        (
            "/Users/alice",
            "/Users/alice/Library/Application Support/fluxdown/ipc/fluxdown.sock",
        )
    } else {
        (
            "/home/alice",
            "/home/alice/.local/share/fluxdown/ipc/fluxdown.sock",
        )
    };
    assert_eq!(
        socket_path_under(std::path::Path::new(home)),
        std::path::PathBuf::from(expected)
    );
}

#[test]
fn blob_data_handoff_requires_handoff_version_2() {
    assert!(requires_updated_extension_for_browser_handoff(
        "blob:https://app.example/uuid-1",
        None
    ));
    assert!(requires_updated_extension_for_browser_handoff(
        "  DATA:text/csv;base64,YSxi",
        Some(1)
    ));
    assert!(!requires_updated_extension_for_browser_handoff(
        "blob:https://app.example/uuid-1",
        Some(2)
    ));
    assert!(!requires_updated_extension_for_browser_handoff(
        "data:application/pdf;base64,JVBERi0=",
        Some(3)
    ));
    // POST form handoff uses normal http(s) URLs and is unaffected by history replay.
    assert!(!requires_updated_extension_for_browser_handoff(
        "https://service.example/export",
        None
    ));
}

#[test]
fn task_panel_reports_live_download_speed() {
    let task = |id: &str| -> fluxdown_protocol::TaskDto {
        serde_json::from_value(json!({
            "taskId": id, "url": "https://example.com/a", "fileName": "a",
            "saveDir": "/tmp", "status": 1, "downloadedBytes": 1, "totalBytes": 2,
            "errorMessage": "", "createdAt": "1", "proxyUrl": "", "queueId": "main",
            "checksum": ""
        }))
        .expect("task")
    };
    let mut speeds = std::collections::HashMap::new();
    speeds.insert(
        "fast".to_owned(),
        fluxdown_api::service::LiveSpeed {
            download_bps: 4096,
            upload_bps: 1,
        },
    );
    let selected = select_task_briefs(vec![task("fast"), task("idle")], &speeds);
    assert_eq!(selected[0].speed, 4096);
    assert_eq!(selected[1].speed, 0);
}

#[test]
fn task_panel_reports_missing_file_only_when_flagged() {
    let task = |id: &str, file_missing: bool| -> fluxdown_protocol::TaskDto {
        serde_json::from_value(json!({
            "taskId": id, "url": "https://example.com/a", "fileName": "a",
            "saveDir": "/tmp", "status": 3, "downloadedBytes": 1, "totalBytes": 1,
            "errorMessage": "", "createdAt": "1", "proxyUrl": "", "queueId": "main",
            "checksum": "", "fileMissing": file_missing
        }))
        .expect("task")
    };
    let selected = select_task_briefs(
        vec![task("gone", true), task("present", false)],
        &std::collections::HashMap::new(),
    );
    let gone = serde_json::to_value(&selected[0]).expect("serialize");
    let present = serde_json::to_value(&selected[1]).expect("serialize");
    assert_eq!(gone["fileMissing"], json!(true));
    // false 时省略该键，旧扩展看到的载荷与此前一致。
    assert!(present.get("fileMissing").is_none());
}

#[tokio::test]
async fn ipc_ping_round_trips_through_frame_protocol() {
    let daemon = Arc::new(crate::daemon_client::DaemonClient::disconnected());
    let events = crate::event_hub::AgentEventHub::new(fluxdown_protocol::AgentSnapshot::default());
    let shell = crate::shell::ShellState::new(
        crate::shell::TrayAvailability::Unavailable(
            fluxdown_protocol::TrayUnavailableReason::NotBuilt,
        ),
        daemon.clone(),
        events.clone(),
    );
    let capture = Arc::new(crate::capture::CaptureService::new(
        daemon.clone(),
        events,
        shell,
    ));
    let service = NmhService::new(daemon, capture);
    let (client, server) = tokio::io::duplex(4096);
    let server_task = tokio::spawn(handle_stream(server, service));
    let reply = ping_stream(client).await.expect("pong");
    assert_eq!(reply, "pong");
    server_task
        .await
        .expect("join NMH stream handler")
        .expect("clean client EOF closes NMH stream");
}

#[test]
fn task_panel_keeps_active_and_ten_recent_completions() {
    let tasks = (0..15)
        .map(|index| {
            serde_json::from_value(json!({
                "taskId": format!("task-{index}"),
                "url": "https://example.com/a",
                "fileName": format!("{index}.bin"),
                "saveDir": "/tmp",
                "status": if index == 0 { 1 } else { 3 },
                "downloadedBytes": 1,
                "totalBytes": 1,
                "errorMessage": "",
                "createdAt": index.to_string(),
                "proxyUrl": "",
                "queueId": "main",
                "checksum": ""
            }))
            .expect("task")
        })
        .collect();
    let selected = select_task_briefs(tasks, &std::collections::HashMap::new());
    assert_eq!(selected.len(), 11);
    assert_eq!(selected[0].task_id, "task-0");
    assert_eq!(selected[1].task_id, "task-14");
}

#[test]
fn flattened_native_message_preserves_download_payload() {
    let message = serde_json::from_value::<PipeMessage>(json!({
        "action": "download",
        "msg_id": 7,
        "url": "https://example.com/a"
    }))
    .expect("native message");
    assert_eq!(message.msg_id, 7);
    assert_eq!(message.payload["url"], "https://example.com/a");
    assert_eq!(MAX_BATCH_ITEMS, 1000);
}

fn service_with(
    daemon: Arc<crate::daemon_client::DaemonClient>,
) -> (NmhService, Arc<crate::capture::CaptureService>) {
    service_with_snapshot(daemon, fluxdown_protocol::AgentSnapshot::default())
}

fn service_with_silent_download(
    daemon: Arc<crate::daemon_client::DaemonClient>,
) -> (NmhService, Arc<crate::capture::CaptureService>) {
    let mut snapshot = fluxdown_protocol::AgentSnapshot::default();
    snapshot
        .preferences
        .values
        .insert(crate::capture::SILENT_DOWNLOAD_PREF.to_owned(), json!(true));
    service_with_snapshot(daemon, snapshot)
}

fn service_with_snapshot(
    daemon: Arc<crate::daemon_client::DaemonClient>,
    snapshot: fluxdown_protocol::AgentSnapshot,
) -> (NmhService, Arc<crate::capture::CaptureService>) {
    let events = crate::event_hub::AgentEventHub::new(snapshot);
    let shell = crate::shell::ShellState::new(
        crate::shell::TrayAvailability::Unavailable(
            fluxdown_protocol::TrayUnavailableReason::NotBuilt,
        ),
        daemon.clone(),
        events.clone(),
    );
    let capture = Arc::new(crate::capture::CaptureService::new(
        daemon.clone(),
        events,
        shell,
    ));
    (NmhService::new(daemon, capture.clone()), capture)
}

/// 经长度帧协议发一问一答。
async fn exchange(
    stream: &mut tokio::io::DuplexStream,
    request: serde_json::Value,
) -> serde_json::Value {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let bytes = serde_json::to_vec(&request).expect("request json");
    let length = u32::try_from(bytes.len()).expect("frame length");
    stream
        .write_all(&length.to_le_bytes())
        .await
        .expect("write length");
    stream.write_all(&bytes).await.expect("write body");
    let mut length = [0_u8; 4];
    stream.read_exact(&mut length).await.expect("read length");
    let mut body = vec![0_u8; u32::from_le_bytes(length) as usize];
    stream.read_exact(&mut body).await.expect("read body");
    serde_json::from_slice(&body).expect("response json")
}

#[tokio::test]
async fn nmh_distinguishes_unwritten_from_a_partially_delivered_batch() {
    use crate::daemon_client::DaemonClient;

    let request = || {
        json!({
            "action": "batch_download",
            "msg_id": 11,
            "items": [{"url":"https://example.test/first"}, {"url":"https://example.test/second"}],
        })
    };
    let (service, capture) = service_with_silent_download(Arc::new(DaemonClient::disconnected()));
    let (mut client, server) = tokio::io::duplex(4096);
    let server = tokio::spawn(handle_stream(server, service));
    let unwritten = exchange(&mut client, request()).await;
    assert_eq!(unwritten["message"], "app_not_reached");
    assert_eq!(unwritten["success"], false);
    assert!(unwritten["data"].get("deliveryStatus").is_none());
    assert!(unwritten["data"].get("unsafeToReplay").is_none());
    assert!(capture.list().await.is_empty());
    drop(client);
    server.await.unwrap().unwrap();

    let (daemon, mut calls) = DaemonClient::controlled_capture_calls();
    let (service, _) = service_with_silent_download(Arc::new(daemon));
    let (mut client, server) = tokio::io::duplex(4096);
    let server = tokio::spawn(handle_stream(server, service));
    let reply = tokio::spawn(async move { exchange(&mut client, request()).await });
    calls
        .recv()
        .await
        .unwrap()
        .send(Ok(json!({"taskId":"first"})))
        .unwrap();
    drop(calls.recv().await.unwrap());
    let partial = reply.await.unwrap();
    assert_eq!(partial["success"], false);
    assert_eq!(partial["data"]["taskIds"], json!(["first", null]));
    assert_eq!(partial["data"]["transactionIds"], json!([null, null]));
    assert_eq!(partial["data"]["uncertainCount"], 1);
    assert_eq!(partial["data"]["outcomeUnknown"], true);
    assert_eq!(partial["data"]["unsafeToReplay"], true);
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn rejected_silent_download_claims_receipt_only_with_visible_tray() {
    use crate::shell::{ShellState, TrayAvailability, shell_status};
    use fluxdown_protocol::{
        AgentPreferencesDto, AgentSnapshot,
        TrayUnavailableReason::{InitFailed, NoDisplay, NoHost, NotBuilt},
    };

    for (availability, close_to_tray, expect_quiet) in [
        (TrayAvailability::Available, true, cfg!(feature = "desktop")),
        (TrayAvailability::Available, false, false),
        (TrayAvailability::Unavailable(NoHost), true, false),
        (TrayAvailability::Unavailable(InitFailed), true, false),
        (TrayAvailability::Unavailable(NoDisplay), true, false),
        (TrayAvailability::Unavailable(NotBuilt), true, false),
    ] {
        let preferences = AgentPreferencesDto {
            revision: 1,
            values: [
                (crate::capture::SILENT_DOWNLOAD_PREF.to_owned(), json!(true)),
                ("close_to_tray".to_owned(), json!(close_to_tray)),
            ]
            .into(),
        };
        let events = crate::event_hub::AgentEventHub::new(AgentSnapshot {
            shell: shell_status(availability, &preferences),
            preferences,
            ..AgentSnapshot::default()
        });
        // A disconnected daemon deterministically rejects the silent intake.
        let daemon = Arc::new(crate::daemon_client::DaemonClient::disconnected());
        let shell = ShellState::new(availability, daemon.clone(), events.clone());
        let capture = Arc::new(crate::capture::CaptureService::new(
            daemon.clone(),
            events,
            shell,
        ));
        let (mut client, server) = tokio::io::duplex(4096);
        let server_task = tokio::spawn(handle_stream(server, NmhService::new(daemon, capture)));
        let reply = exchange(
            &mut client,
            json!({"action": "download", "msg_id": 7, "url": "https://example.com/a.zip"}),
        )
        .await;
        assert_eq!(reply["success"], false);
        assert_eq!(
            reply["data"]["quiet"].as_bool(),
            expect_quiet.then_some(true),
            "{availability:?}, close_to_tray={close_to_tray}"
        );
        drop(client);
        server_task
            .await
            .expect("join NMH handler")
            .expect("client closed");
    }
}

#[tokio::test]
async fn native_capture_receipt_separates_rejection_lost_reply_and_legacy_creation() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use fluxdown_protocol::{
        AgentSnapshot, ApplicationErrorCode, ErrorReason, RpcErrorData, RpcErrorObject, method,
    };

    use crate::capture::CaptureService;
    use crate::daemon_client::DaemonClient;

    let calls = Arc::new(AtomicUsize::new(0));
    let daemon = Arc::new(DaemonClient::answering({
        let calls = Arc::clone(&calls);
        move |method_name| {
            assert_eq!(method_name, method::DAEMON_TASK_CREATE);
            match calls.fetch_add(1, Ordering::Relaxed) {
                0 | 2 => Err(RpcErrorObject::application(
                    "reply lost",
                    RpcErrorData::new(ApplicationErrorCode::Unavailable, true)
                        .with_reason(ErrorReason::RpcReplyLost),
                )),
                1 | 3 => Ok(json!({"taskId": "known-task", "created": true})),
                4 => Err(RpcErrorObject::application(
                    "invalid URL",
                    RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false),
                )),
                5 | 6 => Ok(json!({"taskId": "existing-task"})),
                _ => panic!("unexpected create after batch stopped"),
            }
        }
    }));
    let mut snapshot = AgentSnapshot::default();
    snapshot
        .preferences
        .values
        .insert(crate::capture::SILENT_DOWNLOAD_PREF.to_owned(), json!(true));
    let events = crate::event_hub::AgentEventHub::new(snapshot);
    let shell = crate::shell::ShellState::new(
        crate::shell::TrayAvailability::Available,
        Arc::clone(&daemon),
        events.clone(),
    );
    let capture = Arc::new(CaptureService::new(
        Arc::clone(&daemon),
        events,
        Arc::clone(&shell),
    ));
    let (mut client, server) = tokio::io::duplex(4096);
    let handler = tokio::spawn(handle_stream(server, NmhService::new(daemon, capture)));
    let lost = exchange(
        &mut client,
        json!({"action": "download", "msg_id": 1, "url": "https://example.com/one"}),
    )
    .await;
    assert_eq!(lost["success"], false);
    assert_eq!(lost["data"]["outcomeUnknown"], true);
    assert_eq!(lost["data"]["rejected"], 0);
    assert_eq!(lost["data"]["unattempted"], 0);
    assert!(lost["data"].get("quiet").is_none());

    for (msg_id, unknown) in [(2, true), (3, false)] {
        let reply = exchange(
            &mut client,
            json!({
                "action": "batch_download", "msg_id": msg_id, "items": [
                    {"url": "https://example.com/known"},
                    {"url": "https://example.com/failing"},
                    {"url": "https://example.com/not-attempted"},
                ]
            }),
        )
        .await;
        assert_eq!(reply["success"], false);
        let receipt = &reply["data"];
        assert_eq!(receipt["taskIds"], json!(["known-task", null, null]));
        assert_eq!(receipt["createdCount"], 1);
        assert_eq!(receipt["rejected"], usize::from(!unknown));
        assert_eq!(receipt["unknown"], usize::from(unknown));
        assert_eq!(receipt["unattempted"], 1);
        assert_eq!(receipt["unsafeToReplay"], true);
        assert_eq!(receipt["outcomeUnknown"].as_bool(), unknown.then_some(true));
    }

    let legacy = exchange(
        &mut client,
        json!({
            "action": "batch_download", "msg_id": 4, "items": [
                {"url": "https://example.com/existing"},
                {"url": "https://example.com/existing"},
            ]
        }),
    )
    .await;
    assert_eq!(legacy["success"], true);
    assert_eq!(
        legacy["data"]["taskIds"],
        json!(["existing-task", "existing-task"])
    );
    assert_eq!(legacy["data"]["accepted"], 2);
    assert_eq!(legacy["data"]["createdCount"], 0);
    assert_eq!(legacy["data"]["creationUnknown"], 2);
    assert!(legacy["data"].get("quiet").is_none());
    assert_eq!(calls.load(Ordering::Relaxed), 7);
    if let Some(receipts) = shell.quiet_batches() {
        let batch = tokio::time::timeout(std::time::Duration::from_secs(2), receipts.next())
            .await
            .expect("confirmed outcomes appear in the tray");
        assert_eq!(
            batch.label(|key, count| crate::notification::english_text(key, Some(count))),
            "Added: 2 · Not added: 3",
        );
    }
    drop(client);
    handler
        .await
        .expect("join NMH handler")
        .expect("client closed");
}

/// 任务行太宽时 daemon 拒绝整页，浮窗列表改用更小的页，而不是报错。
#[tokio::test]
async fn task_list_retries_with_smaller_pages_when_rows_are_too_wide() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use fluxdown_protocol::{ApplicationErrorCode, RpcErrorData, RpcErrorObject, method};

    let calls = Arc::new(AtomicUsize::new(0));
    let daemon = Arc::new(crate::daemon_client::DaemonClient::answering({
        let calls = Arc::clone(&calls);
        move |name| {
            assert_eq!(name, method::DAEMON_TASK_LIST);
            if calls.fetch_add(1, Ordering::Relaxed) < 2 {
                return Err(RpcErrorObject::application(
                    "too large",
                    RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false),
                ));
            }
            Ok(json!([]))
        }
    }));
    let (service, _) = service_with_silent_download(daemon);
    let reply = serde_json::to_value(service.task_list(1).await).expect("reply");
    assert_eq!(reply["success"], true, "{reply}");
    assert_eq!(calls.load(Ordering::Relaxed), 3);
}

#[tokio::test]
async fn download_reply_carries_transaction_ids_and_capture_status_follows_resolution() {
    let daemon = Arc::new(crate::daemon_client::DaemonClient::disconnected());
    let (service, capture) = service_with(daemon);
    let (mut client, server) = tokio::io::duplex(65536);
    let server_task = tokio::spawn(handle_stream(server, service));

    let reply = exchange(
        &mut client,
        json!({"action": "download", "msg_id": 2, "url": "https://example.com/a.zip"}),
    )
    .await;
    assert_eq!(reply["success"], true);
    assert_eq!(reply["message"], "download accepted");
    let ids = reply["data"]["transactionIds"].as_array().expect("ids");
    assert_eq!(ids.len(), 1);
    let id = ids[0].as_str().expect("id").to_owned();

    let status = exchange(
        &mut client,
        json!({"action": "capture_status", "msg_id": 3, "transactionIds": [id, "missing"]}),
    )
    .await;
    assert_eq!(status["data"]["statuses"][&id], "pending");
    assert_eq!(status["data"]["statuses"]["missing"], "unknown");

    capture
        .resolve(&id, false, false, false, false, None)
        .await
        .expect("reject");
    let status = exchange(
        &mut client,
        json!({"action": "capture_status", "msg_id": 4, "transactionIds": [id]}),
    )
    .await;
    assert_eq!(status["data"]["statuses"][&id], "rejected");

    let invalid = exchange(
        &mut client,
        json!({"action": "capture_status", "msg_id": 5, "transactionIds": []}),
    )
    .await;
    assert_eq!(invalid["success"], false);
    assert_eq!(invalid["message"], "invalid transaction count: 0");

    drop(client);
    server_task
        .await
        .expect("join")
        .expect("clean client EOF closes NMH stream");
}

#[tokio::test]
async fn download_reply_keeps_a_missing_daemon_receipt_uncertain() {
    use crate::daemon_client::DaemonClient;
    use fluxdown_protocol::{ApplicationErrorCode, RpcErrorData, RpcErrorObject};

    let daemon = DaemonClient::answering(|_| {
        Err(RpcErrorObject::application(
            "daemon cannot confirm creation",
            RpcErrorData::new(ApplicationErrorCode::Unavailable, true),
        ))
    });
    let (service, _) = service_with_silent_download(Arc::new(daemon));
    let (mut client, server) = tokio::io::duplex(4096);
    let server_task = tokio::spawn(handle_stream(server, service));
    let reply = exchange(
        &mut client,
        json!({"action": "download", "msg_id": 1, "url": "https://example.test/a.zip"}),
    )
    .await;
    assert_eq!(reply["success"], false);
    assert_eq!(reply["data"]["deliveryStatus"], "uncertain");
    assert_eq!(reply["data"]["outcomeUnknown"], true);
    assert_eq!(reply["data"]["unknown"], 1);
    assert_eq!(reply["data"]["rejected"], 0);
    drop(client);
    server_task.await.expect("join").expect("serve response");
}

/// daemon 慢调用占满时归档会被立即拒绝：重试到成功；一直不成则把任务记为失败。
#[tokio::test(start_paused = true)]
async fn a_busy_daemon_delays_the_archive_instead_of_stranding_the_task() {
    use fluxdown_protocol::{ApplicationErrorCode, RpcErrorData, RpcErrorObject, method};
    use std::sync::atomic::{AtomicU32, Ordering};

    for (busy_replies, archived) in [(2, true), (u32::MAX, false)] {
        let completes = Arc::new(AtomicU32::new(0));
        let fails = Arc::new(AtomicU32::new(0));
        let (seen, failed) = (completes.clone(), fails.clone());
        let daemon = crate::daemon_client::DaemonClient::answering(move |name| {
            if name == method::DAEMON_TASK_BROWSER_FAIL {
                failed.fetch_add(1, Ordering::Relaxed);
                return Ok(json!({}));
            }
            assert_eq!(name, method::DAEMON_TASK_BROWSER_COMPLETE);
            if seen.fetch_add(1, Ordering::Relaxed) < busy_replies {
                return Err(RpcErrorObject::application(
                    "too many concurrent long-running calls",
                    RpcErrorData::new(ApplicationErrorCode::Unavailable, true),
                ));
            }
            Ok(json!({
                "taskId": "t", "url": "blob:https://example.com/1", "fileName": "a.bin",
                "saveDir": "/tmp", "status": 3, "downloadedBytes": 1, "totalBytes": 1,
                "errorMessage": "", "createdAt": "1", "proxyUrl": "", "queueId": "main",
                "checksum": ""
            }))
        });
        let (service, _) = service_with(Arc::new(daemon));
        let (mut client, server) = tokio::io::duplex(4096);
        tokio::spawn(handle_stream(server, service));
        let reply = exchange(
            &mut client,
            json!({
                "action": "browser_download_complete",
                "msg_id": 1,
                "taskId": "t",
                "sourcePath": "/tmp/a.bin",
            }),
        )
        .await;
        assert_eq!(reply["success"], archived);
        assert_eq!(fails.load(Ordering::Relaxed), u32::from(!archived));
        let expected = if archived {
            3
        } else {
            crate::hosted::ARCHIVE_ATTEMPTS
        };
        assert_eq!(completes.load(Ordering::Relaxed), expected);
    }
}

#[tokio::test]
async fn capabilities_reports_protocol_and_plugin_support() {
    use fluxdown_protocol::{ApplicationErrorCode, RpcErrorData, RpcErrorObject};

    let supported = Arc::new(crate::daemon_client::DaemonClient::answering(|_| {
        Ok(json!([]))
    }));
    let (service, _) = service_with(supported);
    let (mut client, server) = tokio::io::duplex(65536);
    tokio::spawn(handle_stream(server, service));
    let reply = exchange(&mut client, json!({"action": "capabilities", "msg_id": 1})).await;
    assert_eq!(reply["data"]["protocol"], 2);
    assert_eq!(reply["data"]["pluginsSupported"], true);
    assert_eq!(reply["data"]["resolvers"], json!([]));
    assert!(
        reply["data"]["actions"]
            .as_array()
            .expect("actions")
            .contains(&json!("sniff_rules"))
    );

    let unsupported = Arc::new(crate::daemon_client::DaemonClient::answering(|_| {
        Err(RpcErrorObject::application(
            "daemon was built without plugin support",
            RpcErrorData::new(ApplicationErrorCode::Unsupported, false),
        ))
    }));
    let (service, _) = service_with(unsupported);
    let (mut client, server) = tokio::io::duplex(65536);
    tokio::spawn(handle_stream(server, service));
    let reply = exchange(&mut client, json!({"action": "capabilities", "msg_id": 1})).await;
    assert_eq!(reply["success"], true);
    assert_eq!(reply["data"]["pluginsSupported"], false);
    assert_eq!(reply["data"]["resolvers"], json!([]));
}

#[tokio::test]
async fn capabilities_reports_plugin_rules_sequence_and_epoch() {
    let daemon = Arc::new(crate::daemon_client::DaemonClient::answering(|method| {
        if method == fluxdown_protocol::method::DAEMON_PLUGIN_SNIFF_RULES {
            Ok(json!({"sequence": 7, "epoch": "e1", "pack": {"rules": []}}))
        } else {
            Ok(json!([]))
        }
    }));
    let (service, _) = service_with(daemon);
    let (mut client, server) = tokio::io::duplex(65536);
    tokio::spawn(handle_stream(server, service));
    let reply = exchange(&mut client, json!({"action": "capabilities", "msg_id": 1})).await;
    assert_eq!(reply["data"]["pluginRulesSequence"], 7);
    assert_eq!(reply["data"]["pluginRulesEpoch"], "e1");
}

#[tokio::test]
async fn capabilities_reports_page_scripts_sequence_and_epoch() {
    use fluxdown_protocol::{ApplicationErrorCode, RpcErrorData, RpcErrorObject};

    let daemon = Arc::new(crate::daemon_client::DaemonClient::answering(|method| {
        if method == fluxdown_protocol::method::DAEMON_PLUGIN_PAGE_SCRIPTS {
            Ok(json!({"sequence": 5, "epoch": "p1", "scripts": []}))
        } else {
            Ok(json!([]))
        }
    }));
    let (service, _) = service_with(daemon);
    let (mut client, server) = tokio::io::duplex(65536);
    tokio::spawn(handle_stream(server, service));
    let reply = exchange(&mut client, json!({"action": "capabilities", "msg_id": 1})).await;
    assert_eq!(reply["data"]["pageScriptsSequence"], 5);
    assert_eq!(reply["data"]["pageScriptsEpoch"], "p1");
    let actions = reply["data"]["actions"].as_array().expect("actions");
    for action in [
        "page_scripts",
        "page_script_source",
        "plugin_invoke",
        "resolve_preview",
    ] {
        assert!(actions.contains(&json!(action)), "{action}");
    }

    // daemon 不支持该方法：两字段均为 null，capabilities 仍成功。
    let unsupported = Arc::new(crate::daemon_client::DaemonClient::answering(|method| {
        if method == fluxdown_protocol::method::DAEMON_PLUGIN_PAGE_SCRIPTS {
            Err(RpcErrorObject::application(
                "unsupported",
                RpcErrorData::new(ApplicationErrorCode::Unsupported, false),
            ))
        } else {
            Ok(json!([]))
        }
    }));
    let (service, _) = service_with(unsupported);
    let (mut client, server) = tokio::io::duplex(65536);
    tokio::spawn(handle_stream(server, service));
    let reply = exchange(&mut client, json!({"action": "capabilities", "msg_id": 1})).await;
    assert_eq!(reply["success"], true);
    assert!(reply["data"]["pageScriptsSequence"].is_null());
    assert!(reply["data"]["pageScriptsEpoch"].is_null());

    // epoch 为空：视为不可用。
    let empty = Arc::new(crate::daemon_client::DaemonClient::answering(|method| {
        if method == fluxdown_protocol::method::DAEMON_PLUGIN_PAGE_SCRIPTS {
            Ok(json!({"sequence": 0, "epoch": "", "scripts": []}))
        } else {
            Ok(json!([]))
        }
    }));
    let (service, _) = service_with(empty);
    let (mut client, server) = tokio::io::duplex(65536);
    tokio::spawn(handle_stream(server, service));
    let reply = exchange(&mut client, json!({"action": "capabilities", "msg_id": 1})).await;
    assert!(reply["data"]["pageScriptsSequence"].is_null());
    assert!(reply["data"]["pageScriptsEpoch"].is_null());
}

#[tokio::test]
async fn resolve_preview_forwards_browser_context_and_never_submits_a_capture() {
    let (daemon, calls) = crate::daemon_client::DaemonClient::recording();
    let (service, _) = service_with(Arc::new(daemon));
    let (mut client, server) = tokio::io::duplex(65536);
    tokio::spawn(handle_stream(server, service));
    let url = "https://www.youtube.com/watch?v=abcdefghijk&fluxdown_quality=preview";
    let rejected = exchange(
        &mut client,
        json!({"action":"resolve_preview", "msg_id":1, "url":"file:///tmp/a"}),
    )
    .await;
    assert_eq!(rejected["success"], false);
    let reply = exchange(
        &mut client,
        json!({
            "action":"resolve_preview", "msg_id":2, "url":url,
            "cookies":"LOGIN_INFO=login; SAPISID=secret",
            "referrer":url, "userAgent":"Browser/1",
            "extraHeaders":{"X-Test":"value"}, "taskId":"unexpected"
        }),
    )
    .await;
    assert_eq!(reply["success"], true);
    let calls = calls.lock().await;
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].0,
        fluxdown_protocol::method::DAEMON_GROUP_RESOLVE_PREVIEW
    );
    assert_eq!(
        calls[0].1,
        Some(json!({
            "url":url,
            "cookies":"LOGIN_INFO=login; SAPISID=secret",
            "referrer":url,
            "userAgent":"Browser/1",
            "extraHeaders":{"X-Test":"value"}
        }))
    );
}

#[tokio::test]
async fn resolve_preview_rejects_oversized_manifests() {
    let daemon = crate::daemon_client::DaemonClient::answering(|_| {
        Ok(json!({"name":"x".repeat(SNIFF_REPLY_BUDGET)}))
    });
    let (service, _) = service_with(Arc::new(daemon));
    let (mut client, server) = tokio::io::duplex(65536);
    tokio::spawn(handle_stream(server, service));
    let reply = exchange(
        &mut client,
        json!({
            "action":"resolve_preview", "msg_id":1, "url":"https://example.org/video"
        }),
    )
    .await;
    assert_eq!(reply["success"], false);
    assert_eq!(reply["message"], "preview too large");
}

#[tokio::test]
async fn page_script_actions_forward_daemon_data() {
    let index = json!({"sequence": 3, "epoch": "e", "scripts": [{"id": "a"}]});
    let expected = index.clone();
    let daemon = Arc::new(crate::daemon_client::DaemonClient::answering(
        move |method| match method {
            fluxdown_protocol::method::DAEMON_PLUGIN_PAGE_SCRIPTS => Ok(expected.clone()),
            fluxdown_protocol::method::DAEMON_PLUGIN_PAGE_SCRIPT_SOURCE => {
                Ok(json!({"identity": "a@b", "id": "a", "sha256": "h", "code": "x"}))
            }
            fluxdown_protocol::method::DAEMON_PLUGIN_PAGE_INVOKE => Ok(json!({
                "value": {"n": 1}, "createdTaskIds": [], "resumedTaskIds": [],
            })),
            _ => Ok(json!([])),
        },
    ));
    let (service, _) = service_with(daemon);
    let (mut client, server) = tokio::io::duplex(65536);
    tokio::spawn(handle_stream(server, service));

    let reply = exchange(&mut client, json!({"action": "page_scripts", "msg_id": 1})).await;
    assert_eq!(reply["success"], true);
    assert_eq!(reply["data"], index);

    let reply = exchange(
        &mut client,
        json!({"action": "page_script_source", "msg_id": 2, "identity": "a@b", "id": "a"}),
    )
    .await;
    assert_eq!(reply["success"], true);
    assert_eq!(reply["data"]["code"], "x");

    let reply = exchange(
        &mut client,
        json!({"action": "page_script_source", "msg_id": 3, "identity": "a@b"}),
    )
    .await;
    assert_eq!(reply["success"], false);

    let reply = exchange(
        &mut client,
        json!({
            "action": "plugin_invoke", "msg_id": 4, "identity": "a@b",
            "name": "run", "args": {"q": 1}, "pageUrl": "https://example.com/",
        }),
    )
    .await;
    assert_eq!(reply["success"], true);
    assert_eq!(reply["data"], json!({"value": {"n": 1}}));

    let reply = exchange(
        &mut client,
        json!({"action": "plugin_invoke", "msg_id": 5, "identity": "a@b", "name": "run"}),
    )
    .await;
    assert_eq!(reply["success"], false);
}

#[tokio::test]
async fn page_script_source_over_budget_and_daemon_errors_fail() {
    use fluxdown_protocol::{ApplicationErrorCode, RpcErrorData, RpcErrorObject};

    let daemon = Arc::new(crate::daemon_client::DaemonClient::answering(
        |method| match method {
            fluxdown_protocol::method::DAEMON_PLUGIN_PAGE_SCRIPT_SOURCE => Ok(json!({
                "identity": "a@b", "id": "a", "sha256": "h",
                "code": "x".repeat(SNIFF_REPLY_BUDGET + 1),
            })),
            fluxdown_protocol::method::DAEMON_PLUGIN_PAGE_INVOKE => {
                Err(RpcErrorObject::application(
                    "rpc not exposed to page: run",
                    RpcErrorData::new(ApplicationErrorCode::Unsupported, false),
                ))
            }
            _ => Ok(json!([])),
        },
    ));
    let (service, _) = service_with(daemon);
    let (mut client, server) = tokio::io::duplex(65536);
    tokio::spawn(handle_stream(server, service));

    let reply = exchange(
        &mut client,
        json!({"action": "page_script_source", "msg_id": 1, "identity": "a@b", "id": "a"}),
    )
    .await;
    assert_eq!(reply["success"], false);
    assert_eq!(reply["message"], "page script too large");

    let reply = exchange(
        &mut client,
        json!({
            "action": "plugin_invoke", "msg_id": 2, "identity": "a@b",
            "name": "run", "pageUrl": "https://example.com/",
        }),
    )
    .await;
    assert_eq!(reply["success"], false);
    assert_eq!(reply["message"], "rpc not exposed to page: run");
}

#[tokio::test]
async fn plugin_only_sniff_rules_skips_remote_docs_and_resets_on_epoch_change() {
    let daemon = Arc::new(crate::daemon_client::DaemonClient::answering(|method| {
        if method == fluxdown_protocol::method::DAEMON_PLUGIN_SNIFF_RULES {
            Ok(json!({"sequence": 2, "epoch": "e2", "pack": {"packId": "plugin"}}))
        } else {
            Ok(json!([]))
        }
    }));
    // 指向永远连不上的数据目录：plugin_only 若触碰远程文档存储会留下可观察的错误。
    let dir = std::env::temp_dir().join(format!("fluxdown-nmh-sniff-{}", uuid::Uuid::new_v4()));
    let (service, _) = service_with(daemon);
    let service = service.with_sniff_rules(Arc::new(crate::sniff_rules::SniffRuleStore::new(
        dir.clone(),
        crate::egress::Egress::system_default(),
        Arc::new(|| "http://127.0.0.1:1".to_owned()),
    )));
    let (mut client, server) = tokio::io::duplex(65536);
    tokio::spawn(handle_stream(server, service));

    let same_epoch = exchange(
        &mut client,
        json!({
            "action": "sniff_rules", "msg_id": 1, "pluginOnly": true,
            "have": {"plugin": 2, "pluginEpoch": "e2"},
        }),
    )
    .await;
    assert_eq!(same_epoch["success"], true);
    assert!(same_epoch["data"]["plugin"].is_null());
    assert_eq!(same_epoch["data"]["pluginSequence"], 2);
    assert_eq!(same_epoch["data"]["pluginEpoch"], "e2");
    assert!(same_epoch["data"]["status"].is_null());
    assert_eq!(same_epoch["data"]["deferred"], json!([]));

    // 序号没有更新，但 epoch 变了（数据库重置）：必须重发 plugin 包。
    let reset = exchange(
        &mut client,
        json!({
            "action": "sniff_rules", "msg_id": 2, "pluginOnly": true,
            "have": {"plugin": 9, "pluginEpoch": "old"},
        }),
    )
    .await;
    assert_eq!(reset["data"]["plugin"], json!({"packId": "plugin"}));
    assert_eq!(reset["data"]["pluginEpoch"], "e2");
    assert!(
        !dir.exists(),
        "plugin-only must not touch the remote doc store"
    );
}

#[test]
fn plugin_pack_is_returned_only_when_newer_than_have_or_epoch_changed() {
    use super::select_plugin_pack;
    use serde_json::Value;

    let dto = |sequence, pack| fluxdown_protocol::PluginSniffRulesDto {
        sequence,
        epoch: "e1".to_owned(),
        pack,
    };
    let pack = json!({"packId": "plugin"});
    assert_eq!(
        select_plugin_pack(Some(dto(3, Some(pack.clone()))), None, Some("e1")),
        pack
    );
    assert_eq!(
        select_plugin_pack(Some(dto(3, Some(pack.clone()))), Some(2), Some("e1")),
        pack
    );
    assert_eq!(
        select_plugin_pack(Some(dto(3, Some(pack.clone()))), Some(3), Some("e1")),
        Value::Null
    );
    // epoch 不同：即使序号更小 / 相等也重发。
    assert_eq!(
        select_plugin_pack(Some(dto(1, Some(pack.clone()))), Some(9), Some("old")),
        pack
    );
    assert_eq!(
        select_plugin_pack(Some(dto(3, Some(pack.clone()))), Some(3), None),
        pack
    );
    assert_eq!(
        select_plugin_pack(Some(dto(0, None)), None, Some("e1")),
        Value::Null
    );
    assert_eq!(select_plugin_pack(None, Some(1), Some("e1")), Value::Null);
}

#[test]
fn oversized_reply_defers_later_documents_but_always_keeps_the_first() {
    use super::{SNIFF_REPLY_BUDGET, defer_oversized_docs};
    use serde_json::Value;

    let big = |fill: usize| Value::String("x".repeat(fill));
    let mut data = json!({
        "revocations": {"sequence": 1},
        "official": big(SNIFF_REPLY_BUDGET / 2),
        "community": big(SNIFF_REPLY_BUDGET / 2),
        "plugin": {"packId": "plugin"},
    });
    let deferred = defer_oversized_docs(&mut data);
    assert_eq!(deferred, ["community"]);
    assert!(data["community"].is_null());
    assert!(!data["official"].is_null());
    assert!(!data["revocations"].is_null());
    // 后面体积小、仍装得下的文档照常发送，不被前面的超限连坐。
    assert!(!data["plugin"].is_null());

    // 第一份文档本身超预算也要保留，否则永远没有进展。
    let mut oversized = json!({"revocations": null, "official": big(SNIFF_REPLY_BUDGET + 1)});
    assert!(defer_oversized_docs(&mut oversized).is_empty());
    assert!(!oversized["official"].is_null());

    let mut small = json!({"official": {"sequence": 1}, "community": null});
    assert!(defer_oversized_docs(&mut small).is_empty());
}

/// 本地起一个 FluxCloud 替身，返回它的服务地址。
async fn mock_cloud(app: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock cloud");
    let address = listener.local_addr().expect("mock cloud address");
    tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, app).await {
            tracing::warn!(error = %error, "mock cloud stopped");
        }
    });
    format!("http://{address}")
}

/// 指向 `base_url` 的 NMH 服务；`signed_in` 为真时带一份未过期的登录会话。
async fn sniff_share_service(
    base_url: String,
    signed_in: bool,
) -> (NmhService, std::path::PathBuf) {
    use crate::state::{AgentState, CloudCredentials, StateStore};

    let dir = std::env::temp_dir().join(format!("fluxdown-nmh-share-{}", uuid::Uuid::new_v4()));
    let store = Arc::new(StateStore::open(dir.clone()).await.expect("state store"));
    let session = serde_json::from_value(json!({
        "user": { "id": "u1", "email": "user@example.com" },
        "device": { "id": "row1", "deviceId": "device1" }
    }))
    .expect("session dto");
    let state = Arc::new(tokio::sync::Mutex::new(AgentState {
        device_id: "device1".to_owned(),
        credentials: signed_in.then(|| CloudCredentials {
            access_token: "access".to_owned(),
            refresh_token: "refresh".to_owned(),
            expires_at_unix: i64::MAX,
            session: Some(session),
            issuer: String::new(),
        }),
        ..AgentState::default()
    }));
    let cloud = crate::cloud::CloudApi::new(
        crate::cloud::CloudClient::new(base_url, state, store).expect("cloud client"),
    );
    let daemon = Arc::new(crate::daemon_client::DaemonClient::answering(|_| {
        Ok(json!([]))
    }));
    let (service, _) = service_with(daemon);
    (service.with_cloud(cloud), dir)
}

async fn ask(service: NmhService, request: serde_json::Value) -> serde_json::Value {
    let (mut client, server) = tokio::io::duplex(65536);
    tokio::spawn(handle_stream(server, service));
    exchange(&mut client, request).await
}

async fn remove_test_dir(dir: &std::path::Path) {
    if let Err(error) = tokio::fs::remove_dir_all(dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(path = %dir.display(), %error, "nmh share test cleanup failed");
    }
}

#[tokio::test]
async fn capabilities_lists_the_sniff_share_actions() {
    let (service, _) = service_with(Arc::new(crate::daemon_client::DaemonClient::answering(
        |_| Ok(json!([])),
    )));
    let reply = ask(service, json!({"action": "capabilities", "msg_id": 1})).await;
    let actions = reply["data"]["actions"].as_array().expect("actions");
    for action in [
        "sniff_rule_share",
        "sniff_rule_shares",
        "sniff_rule_withdraw",
    ] {
        assert!(actions.contains(&json!(action)), "{action}");
    }
}

#[tokio::test]
async fn sniff_share_actions_report_not_signed_in_without_touching_the_network() {
    // 端口 1 不会有人监听：若发了请求，应答码会是 cloud_unreachable 而不是 not_signed_in。
    let (service, dir) = sniff_share_service("http://127.0.0.1:1".to_owned(), false).await;

    let shares = ask(
        service.clone(),
        json!({"action": "sniff_rule_shares", "msg_id": 1}),
    )
    .await;
    assert_eq!(shares["success"], true);
    assert_eq!(shares["data"], json!({"signedIn": false, "shares": []}));

    let share = ask(
        service.clone(),
        json!({"action": "sniff_rule_share", "msg_id": 2, "title": "t", "rules": []}),
    )
    .await;
    assert_eq!(share["success"], false);
    assert_eq!(share["data"]["code"], "not_signed_in");

    let withdraw = ask(
        service,
        json!({"action": "sniff_rule_withdraw", "msg_id": 3, "id": "abcdefghij012345"}),
    )
    .await;
    assert_eq!(withdraw["success"], false);
    assert_eq!(withdraw["data"]["code"], "not_signed_in");
    remove_test_dir(&dir).await;
}

#[tokio::test]
async fn sniff_share_forwards_the_body_and_passes_check_issues_through() {
    use axum::Json;
    use axum::http::StatusCode;
    use axum::routing::{get, post};

    let received = Arc::new(tokio::sync::Mutex::new(Vec::<serde_json::Value>::new()));
    let app = axum::Router::new()
        .route(
            "/api/v1/sniff-rules/shares",
            post({
                let received = Arc::clone(&received);
                move |Json(body): Json<serde_json::Value>| {
                    let received = Arc::clone(&received);
                    async move {
                        received.lock().await.push(body);
                        (
                            StatusCode::BAD_REQUEST,
                            Json(json!({
                                "code": "sniff_rule_check_failed",
                                "message": "规则检查未通过",
                                "issues": [{"code": "sample_no_effect", "message": "样例没有效果"}],
                            })),
                        )
                    }
                }
            }),
        )
        .route(
            "/api/v1/sniff-rules/shares/mine",
            get(|| async { Json(json!({"shares": [{"id": "abcdefghij012345"}]})) }),
        )
        .route(
            "/api/v1/sniff-rules/shares/{id}/withdraw",
            post(|| async {
                Json(json!({"share": {"id": "abcdefghij012345", "status": "withdrawn"}}))
            }),
        );
    let (service, dir) = sniff_share_service(mock_cloud(app).await, true).await;

    let share = ask(
        service.clone(),
        json!({
            "action": "sniff_rule_share", "msg_id": 1,
            "title": "t", "rules": [{"id": "local.a"}], "samples": [],
        }),
    )
    .await;
    assert_eq!(share["success"], false);
    assert_eq!(share["message"], "规则检查未通过");
    assert_eq!(share["data"]["code"], "sniff_rule_check_failed");
    assert_eq!(
        share["data"]["issues"],
        json!([{"code": "sample_no_effect", "message": "样例没有效果"}])
    );
    assert_eq!(
        received.lock().await.as_slice(),
        [json!({"title": "t", "rules": [{"id": "local.a"}], "samples": []})],
        "the share body is forwarded untouched"
    );

    let shares = ask(
        service.clone(),
        json!({"action": "sniff_rule_shares", "msg_id": 2}),
    )
    .await;
    assert_eq!(shares["success"], true);
    assert_eq!(shares["data"]["signedIn"], true);
    assert_eq!(shares["data"]["shares"][0]["id"], "abcdefghij012345");

    let withdrawn = ask(
        service.clone(),
        json!({"action": "sniff_rule_withdraw", "msg_id": 3, "id": "abcdefghij012345"}),
    )
    .await;
    assert_eq!(withdrawn["success"], true);
    assert_eq!(withdrawn["data"]["share"]["status"], "withdrawn");

    // id 形状不对：不会拼进请求路径，也不会发请求。
    let malformed = ask(
        service.clone(),
        json!({"action": "sniff_rule_withdraw", "msg_id": 4, "id": "../../me"}),
    )
    .await;
    assert_eq!(malformed["success"], false);
    assert_eq!(malformed["data"]["code"], "sniff_rule_invalid");
    // 缺少 id：同样是请求结构问题，走契约失败形状。
    let missing = ask(
        service,
        json!({"action": "sniff_rule_withdraw", "msg_id": 5}),
    )
    .await;
    assert_eq!(missing["success"], false);
    assert_eq!(missing["data"]["code"], "sniff_rule_invalid");
    remove_test_dir(&dir).await;
}

#[tokio::test]
async fn sniff_share_maps_unreachable_cloud_and_rejected_sessions() {
    use axum::Json;
    use axum::http::StatusCode;
    use axum::routing::post;

    let (unreachable, dir_a) = sniff_share_service("http://127.0.0.1:1".to_owned(), true).await;
    let reply = ask(
        unreachable,
        json!({"action": "sniff_rule_share", "msg_id": 1, "title": "t", "rules": []}),
    )
    .await;
    assert_eq!(reply["success"], false);
    assert_eq!(reply["data"]["code"], "cloud_unreachable");
    assert!(reply["data"]["issues"].is_null());

    let rejected = || async {
        (
            StatusCode::UNAUTHORIZED,
            Json(json!({"code": "unauthorized", "message": "登录已失效"})),
        )
    };
    let app = axum::Router::new()
        .route("/api/v1/sniff-rules/shares", post(rejected))
        .route("/api/v1/auth/refresh", post(rejected));
    let (expired, dir_b) = sniff_share_service(mock_cloud(app).await, true).await;
    let reply = ask(
        expired,
        json!({"action": "sniff_rule_share", "msg_id": 2, "title": "t", "rules": []}),
    )
    .await;
    assert_eq!(reply["success"], false);
    assert_eq!(reply["data"]["code"], "session_expired");
    remove_test_dir(&dir_a).await;
    remove_test_dir(&dir_b).await;
}

#[test]
fn cloud_error_codes_map_to_stable_nmh_codes() {
    let error =
        |status: Option<u16>, code: Option<&str>, unreachable: bool| crate::cloud::CloudError {
            status,
            code: code.map(str::to_owned),
            message: "m".to_owned(),
            retryable: false,
            unreachable,
            issues: None,
        };
    let code_of = |error: &crate::cloud::CloudError| {
        let response = super::sniff_cloud_failure(1, error);
        response.data.expect("failure data")["code"].clone()
    };
    assert_eq!(code_of(&error(None, None, true)), "cloud_unreachable");
    assert_eq!(code_of(&error(Some(401), None, false)), "session_expired");
    assert_eq!(
        code_of(&error(Some(401), Some("unauthorized"), false)),
        "session_expired"
    );
    assert_eq!(
        code_of(&error(Some(403), Some("account_disabled"), false)),
        "account_disabled"
    );
    assert_eq!(
        code_of(&error(Some(429), Some("rate_limited"), false)),
        "rate_limited"
    );
    assert_eq!(code_of(&error(Some(429), None, false)), "rate_limited");
    assert_eq!(
        code_of(&error(Some(409), Some("sniff_rule_unchanged"), false)),
        "sniff_rule_unchanged"
    );
    assert_eq!(
        code_of(&error(
            Some(503),
            Some("sniff_rules_checker_unavailable"),
            false
        )),
        "sniff_rules_checker_unavailable"
    );
    assert_eq!(
        code_of(&error(Some(500), Some("internal"), false)),
        "cloud_error"
    );
}
