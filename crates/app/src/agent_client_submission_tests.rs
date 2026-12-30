use std::{path::PathBuf, sync::Arc, time::Duration};

use fluxdown_protocol::{
    ApplicationErrorCode, RpcErrorData, capture_link::SystemOpenTarget, method,
};
use futures_util::{SinkExt, StreamExt};
use tokio::{net::TcpStream, sync::mpsc};
use tokio_tungstenite::{WebSocketStream, tungstenite::Message};

use super::{
    AgentClient, AgentClientConfig, Bootstrap, ClientCommand, PreferenceWrites, ServiceBootstrap,
    Socket, SubmissionTransport, run_connected,
};
use crate::downloads_port::AgentDownloadsPort;
use fluxdown_ui_downloads::{
    CancelToken, CapturedTask, DownloadsCommand, DownloadsPort, DownloadsResult,
    NewDownloadSubmission, SubmissionHooks, run_submission,
};
use serde_json::{Value, json};

pub(super) type Peer = WebSocketStream<TcpStream>;

pub(super) async fn connected_pair() -> (Socket, Peer) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind peer");
    let url = format!("ws://{}/", listener.local_addr().expect("peer address"));
    let (client, peer) = tokio::join!(
        async {
            let stream = TcpStream::connect(listener.local_addr().expect("peer address"))
                .await
                .expect("connect peer");
            tokio_tungstenite::client_async(url, crate::agent_ipc::AgentStream::Tcp(stream))
                .await
                .expect("connect websocket")
        },
        async {
            let (stream, _) = listener.accept().await.expect("accept client");
            tokio_tungstenite::accept_async(stream)
                .await
                .expect("accept websocket")
        }
    );
    (client.0, peer)
}

async fn request(peer: &mut Peer, method_name: &str) -> Value {
    let message = peer
        .next()
        .await
        .expect("request frame")
        .expect("valid frame");
    let Message::Text(text) = message else {
        panic!("expected text request")
    };
    let request: Value = serde_json::from_str(&text).expect("JSON request");
    assert_eq!(request["method"], method_name);
    request
}

async fn reply(peer: &mut Peer, request: &Value, result: Value) {
    peer.send(Message::Text(
        json!({
            "jsonrpc": "2.0", "id": request["id"], "result": result,
        })
        .to_string()
        .into(),
    ))
    .await
    .expect("reply");
}

async fn assert_no_request(peer: &mut Peer) {
    assert!(
        tokio::time::timeout(Duration::from_millis(30), peer.next())
            .await
            .is_err(),
        "a paused import must not send another request"
    );
}

#[test]
fn rpc_import_pause_failure_disconnect_and_resume_preserve_unsent_order() {
    let runtime = Arc::new(tokio::runtime::Runtime::new().expect("runtime"));
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(10), async {
            let (commands, mut command_rx) = mpsc::channel(64);
            let (events, _event_rx) = mpsc::channel(1024);
            let client = Arc::new(AgentClient {
                commands,
                runtime: runtime.clone(),
                bootstrap: Arc::new(ServiceBootstrap::new()),
                config: AgentClientConfig {
                    rpc_url: None,
                    bearer_path: PathBuf::new(),
                },
                submissions: Arc::new(crate::downloads_port::SubmissionGate::default()),
            });
            let port = Arc::new(AgentDownloadsPort::new(client.clone()));
            let mut interruptions = client.submissions.interruption.subscribe();
            let (socket, mut peer) = connected_pair().await;
            client.submissions.set_ready(true);
            let first_events = events.clone();
            let mut transport = SubmissionTransport::new(client.submissions.clone());
            let first_connection = tokio::spawn(async move {
                let result = run_connected(
                    socket,
                    &mut command_rx,
                    &first_events,
                    Bootstrap::at("test", 0),
                    PreferenceWrites::new(0),
                    &mut transport,
                )
                .await;
                assert!(result.is_err(), "peer deliberately disconnects");
                (command_rx, transport)
            });
            // A full gateway lane rejects before admission. Report that failure to the
            // caller, but allow the next create through without a manual resume.
            let rejected = tokio::spawn(port.execute(create_command("lane-full")));
            let queued = request(&mut peer, method::DAEMON_TASK_CREATE).await;
            let data = RpcErrorData::new(ApplicationErrorCode::Unavailable, true)
                .with_reason(fluxdown_protocol::ErrorReason::RpcRequestNotSubmitted);
            peer.send(Message::Text(
                json!({
                    "jsonrpc": "2.0", "id": queued["id"],
                    "error": fluxdown_protocol::RpcErrorObject::application("queue full", data.clone()),
                })
                .to_string()
                .into(),
            ))
            .await
            .expect("queue rejection");
            assert_eq!(rejected.await.expect("rejected create").err(), Some(data));
            assert!(interruptions.borrow().is_none());
            assert!(!client.submissions.subscribe().borrow().suspended());
            // Non-idempotent creates: an uncertain one is never retried and suspends the rest.
            let submit_port = port.clone();
            let submission = tokio::spawn(async move {
                let mut created = Vec::new();
                let mut failed = false;
                for name in ["one", "uncertain", "three"] {
                    match submit_port.execute(create_command(name)).await {
                        Ok(result) => created.extend(result.created_task_ids()),
                        Err(_) => failed = true,
                    }
                }
                (created, failed)
            });
            let first = request(&mut peer, method::DAEMON_TASK_CREATE).await;
            assert_eq!(
                first["params"]["request"]["url"],
                "https://example.test/one"
            );
            // Pause closes admission before the in-flight create has acknowledged.
            let pause = tokio::spawn(port.execute(DownloadsCommand::PauseAll));
            reply(&mut peer, &first, json!({"taskId": "one"})).await;
            let pause_request = request(&mut peer, method::DAEMON_TASK_PAUSE_ALL).await;
            peer.send(Message::Text(
                json!({
                    "jsonrpc": "2.0", "id": pause_request["id"],
                    "error": { "code": -32603, "message": "injected pause failure" },
                })
                .to_string()
                .into(),
            ))
            .await
            .expect("pause failure reply");
            assert!(pause.await.expect("pause task").is_err());
            assert_no_request(&mut peer).await;
            // A failed pause leaves the gate closed; successful ResumeAll reopens it.
            let resume = tokio::spawn(port.execute(DownloadsCommand::ResumeAll));
            let resume_request = request(&mut peer, method::DAEMON_TASK_RESUME_ALL).await;
            reply(&mut peer, &resume_request, json!({"ok": true})).await;
            assert!(resume.await.expect("resume task").is_ok());
            let uncertain = request(&mut peer, method::DAEMON_TASK_CREATE).await;
            assert_eq!(
                uncertain["params"]["request"]["url"],
                "https://example.test/uncertain"
            );
            // The server may have committed this request. Drop its response.
            drop(peer);
            interruptions
                .changed()
                .await
                .expect("interruption notification");
            assert_eq!(
                interruptions
                    .borrow_and_update()
                    .as_ref()
                    .and_then(|notice| notice.url.as_deref()),
                Some("https://example.test/uncertain")
            );
            client.submissions.set_ready(false);
            let (mut command_rx, mut transport) = first_connection.await.expect("first connection");
            let (socket, mut peer) = connected_pair().await;
            let second_connection = tokio::spawn(async move {
                run_connected(
                    socket,
                    &mut command_rx,
                    &events,
                    Bootstrap::at("test-reconnected", 0),
                    PreferenceWrites::new(0),
                    &mut transport,
                )
                .await
            });
            client.submissions.set_ready(true);
            assert_no_request(&mut peer).await;
            let resume = tokio::spawn(port.execute(DownloadsCommand::ResumeAll));
            let resume_request = request(&mut peer, method::DAEMON_TASK_RESUME_ALL).await;
            reply(&mut peer, &resume_request, json!({"ok": true})).await;
            assert!(resume.await.expect("resume after reconnect").is_ok());
            let last = request(&mut peer, method::DAEMON_TASK_CREATE).await;
            assert_eq!(
                last["params"]["request"]["url"],
                "https://example.test/three"
            );
            reply(&mut peer, &last, json!({"taskId": "three"})).await;
            let (created, failed) = submission.await.expect("submission completes");
            assert!(failed);
            assert_eq!(created, ["one", "three"]);
            second_connection.abort();
            match second_connection.await {
                Err(error) => assert!(error.is_cancelled()),
                Ok(_) => panic!("connection should be cancelled"),
            }
        })
        .await
        .expect("import test deadline");
    });
}

pub(super) fn test_client(
    runtime: &Arc<tokio::runtime::Runtime>,
) -> (Arc<AgentClient>, mpsc::Receiver<ClientCommand>) {
    let (commands, receiver) = mpsc::channel(64);
    (
        Arc::new(AgentClient {
            commands,
            runtime: runtime.clone(),
            bootstrap: Arc::new(ServiceBootstrap::new()),
            config: AgentClientConfig {
                rpc_url: None,
                bearer_path: PathBuf::new(),
            },
            submissions: Arc::new(crate::downloads_port::SubmissionGate::default()),
        }),
        receiver,
    )
}

#[test]
fn windows_open_and_reveal_use_committed_paths_before_projection_catches_up() {
    use fluxdown_protocol::shell_open::{OPEN_TASK_ARG, REVEAL_TASK_ARG};

    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    runtime.block_on(async {
        let (client, mut commands) = test_client(&runtime);
        for (reveal, flag) in [(false, OPEN_TASK_ARG), (true, REVEAL_TASK_ARG)] {
            let lookup = crate::downloads_port::shell_task_args(&client, "t".into(), reveal);
            let respond = async {
                let command = commands.recv().await.unwrap();
                assert_eq!(command.method, method::DAEMON_TASK_GET);
                let params = command.params.unwrap();
                assert_eq!(params["taskId"], "t");
                let (dir, name) = if params["persisted"] == true {
                    (r"C:\moved", "new.mp4")
                } else {
                    (r"C:\old", "old.mp4")
                };
                command
                    .ack
                    .send(super::CaptureReply::Rpc(Ok(json!({
                        "taskId": "t", "url": "https://example.test/movie",
                        "fileName": name, "saveDir": dir, "status": 3,
                        "downloadedBytes": 1, "totalBytes": 1, "createdAt": "1"
                    }))))
                    .unwrap();
            };
            let (args, ()) = tokio::join!(lookup, respond);
            assert_eq!(args.unwrap(), [flag, r"C:\moved", "new.mp4"]);
        }
    });
}

#[test]
fn edit_rpc_distinguishes_pre_dispatch_rejection_from_lost_reply() {
    use fluxdown_protocol::{
        ApplicationErrorCode, EditTaskParams, RequestId, RpcErrorData, RpcErrorObject, RpcResponse,
    };

    let runtime = Arc::new(tokio::runtime::Runtime::new().expect("runtime"));
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (client, mut command_rx) = test_client(&runtime);
            let port = AgentDownloadsPort::new(client.clone());
            let (events, _event_rx) = mpsc::channel(16);
            let (socket, mut peer) = connected_pair().await;
            let mut transport = SubmissionTransport::new(client.submissions.clone());
            let connection = tokio::spawn(async move {
                run_connected(
                    socket,
                    &mut command_rx,
                    &events,
                    Bootstrap::at("edit", 0),
                    PreferenceWrites::new(0),
                    &mut transport,
                )
                .await
            });
            let edit = || {
                DownloadsCommand::EditTask(Box::new(EditTaskParams {
                    task_id: "completed".into(),
                    expected_revision: "revision".into(),
                    save_dir: Some("/destination".into()),
                    ..EditTaskParams::default()
                }))
            };

            let rejected = tokio::spawn(port.execute(edit()));
            let sent = request(&mut peer, method::DAEMON_TASK_EDIT).await;
            let response = RpcResponse::failure(
                RequestId::Integer(sent["id"].as_i64().expect("request id")),
                RpcErrorObject::application("daemon unavailable", RpcErrorData::not_dispatched()),
            );
            peer.send(Message::Text(
                serde_json::to_string(&response)
                    .expect("encode reply")
                    .into(),
            ))
            .await
            .expect("send rejection");
            assert_eq!(
                rejected
                    .await
                    .expect("caller")
                    .err()
                    .expect("rejected edit"),
                RpcErrorData::not_dispatched()
            );

            let lost = tokio::spawn(port.execute(edit()));
            request(&mut peer, method::DAEMON_TASK_EDIT).await;
            drop(peer);
            let lost = lost.await.expect("caller").err().expect("lost reply");
            assert_eq!(
                lost,
                RpcErrorData::new(ApplicationErrorCode::Unavailable, true)
                    .with_reason(fluxdown_protocol::ErrorReason::RpcReplyLost)
            );
            assert!(connection.await.expect("connection task").is_err());
            assert_eq!(
                port.execute(edit())
                    .await
                    .err()
                    .expect("closed command queue"),
                RpcErrorData::not_dispatched()
            );
        })
        .await
        .expect("edit RPC test deadline");
    });
}

fn create_command(name: &str) -> DownloadsCommand {
    DownloadsCommand::Create(Box::new(fluxdown_protocol::DaemonCreateTaskParams {
        request: serde_json::from_value(json!({"url": format!("https://example.test/{name}")}))
            .expect("create request"),
        torrent_blob_id: None,
        unattended: false,
        fresh_download: false,
        hint_file_size: None,
        hls_hint: false,
        name_hint: None,
        name_is_hint: false,
        browser_source: None,
        category_route: None,
    }))
}

fn capture_request(name: &str) -> fluxdown_protocol::CreateTaskRequest {
    fluxdown_protocol::CreateTaskRequest {
        url: format!("https://example.test/{name}"),
        ..Default::default()
    }
}

fn confirm_capture(name: &str, route_target: Option<&str>) -> DownloadsCommand {
    DownloadsCommand::CaptureResolve(
        Box::new(fluxdown_protocol::CaptureResolveParams {
            transaction_id: name.to_owned(),
            accepted: true,
            file_name_explicit: false,
            failed: false,
            disable_category_route: true,
            route_target: route_target.map(str::to_owned),
            request: Some(capture_request(name)),
        }),
        None,
    )
}

fn capture_submission(name: &str) -> NewDownloadSubmission {
    NewDownloadSubmission::Tasks {
        common: Box::default(),
        items: Vec::new(),
        captures: vec![CapturedTask {
            transaction_id: name.to_owned(),
            file_name_explicit: false,
            request: capture_request(name),
            disable_intake_category_route: false,
        }],
        category_route: None,
        last_category_mode: "auto".to_owned(),
        offered_save_dir: String::new(),
        subfolder_base: None,
    }
}

#[test]
fn recording_is_gated_and_requires_a_task_receipt_without_falling_back_to_create() {
    let runtime = Arc::new(tokio::runtime::Runtime::new().expect("runtime"));
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (client, mut command_rx) = test_client(&runtime);
            let port = AgentDownloadsPort::new(client.clone());
            let (events, _events_rx) = mpsc::channel(64);
            let (socket, mut peer) = connected_pair().await;
            client.submissions.set_ready(true);
            let mut transport = SubmissionTransport::new(client.submissions.clone());
            let connection = tokio::spawn(async move {
                run_connected(
                    socket,
                    &mut command_rx,
                    &events,
                    Bootstrap::at("agent", 0),
                    PreferenceWrites::new(0),
                    &mut transport,
                )
                .await
            });
            let pause = tokio::spawn(port.execute(DownloadsCommand::PauseAll));
            let sent = request(&mut peer, method::DAEMON_TASK_PAUSE_ALL).await;
            reply(&mut peer, &sent, json!({"ok":true})).await;
            assert!(pause.await.unwrap().is_ok());

            let DownloadsCommand::Create(params) = create_command("live") else {
                panic!("expected single request")
            };
            let mut recording = port.execute(DownloadsCommand::RecordFlv(params));
            assert!(futures_util::poll!(&mut recording).is_pending());
            assert_no_request(&mut peer).await;
            let resume = tokio::spawn(port.execute(DownloadsCommand::ResumeAll));
            let sent = request(&mut peer, method::DAEMON_TASK_RESUME_ALL).await;
            reply(&mut peer, &sent, json!({"ok":true})).await;
            assert!(resume.await.unwrap().is_ok());
            let sent = request(&mut peer, method::DAEMON_TASK_RECORD_FLV).await;
            assert_eq!(
                sent["params"]["request"]["url"],
                "https://example.test/live"
            );
            peer.send(Message::Text(
                json!({
                    "jsonrpc": "2.0", "id": sent["id"],
                    "error": { "code": -32601, "message": "Method not found" }
                })
                .to_string()
                .into(),
            ))
            .await
            .expect("reject method");
            let Err(error) = recording.await else {
                panic!("old host must reject recording")
            };
            assert_eq!(error.code, ApplicationErrorCode::NotFound);
            assert_eq!(error.field.as_deref(), Some(method::DAEMON_TASK_RECORD_FLV));
            assert_no_request(&mut peer).await;

            let DownloadsCommand::Create(params) = create_command("live-via-gateway") else {
                panic!("expected single request")
            };
            let recording = tokio::spawn(port.execute(DownloadsCommand::RecordFlv(params)));
            let sent = request(&mut peer, method::DAEMON_TASK_RECORD_FLV).await;
            let rejection = fluxdown_protocol::RpcErrorObject::application(
                "agent RPC failed",
                RpcErrorData::new(ApplicationErrorCode::Unsupported, false),
            );
            peer.send(Message::Text(
                json!({"jsonrpc":"2.0", "id":sent["id"], "error": rejection})
                    .to_string()
                    .into(),
            ))
            .await
            .expect("relay daemon refusal");
            let Err(error) = recording.await.expect("recording caller") else {
                panic!("unsupported daemon must reject recording")
            };
            assert_eq!(error.code, ApplicationErrorCode::Unsupported);
            assert_eq!(error.field.as_deref(), Some(method::DAEMON_TASK_RECORD_FLV));
            assert_no_request(&mut peer).await;

            for receipt in [
                Value::Null,
                json!({}),
                json!({"ok": true}),
                json!({"taskId": 42}),
                json!({"taskId": " \t "}),
            ] {
                let DownloadsCommand::Create(params) = create_command("unconfirmed") else {
                    panic!("expected single request")
                };
                let recording = tokio::spawn(port.execute(DownloadsCommand::RecordFlv(params)));
                let sent = request(&mut peer, method::DAEMON_TASK_RECORD_FLV).await;
                reply(&mut peer, &sent, receipt).await;
                let Err(error) = recording.await.expect("recording caller") else {
                    panic!("missing recording task ID must not confirm creation")
                };
                assert_eq!(
                    error.reason,
                    Some(fluxdown_protocol::ErrorReason::RpcReplyLost)
                );
                assert!(!error.retryable);
                assert_no_request(&mut peer).await;

                // An uncertain submission pauses the gate until the user resumes.
                let resume = tokio::spawn(port.execute(DownloadsCommand::ResumeAll));
                let sent = request(&mut peer, method::DAEMON_TASK_RESUME_ALL).await;
                reply(&mut peer, &sent, json!({"ok": true})).await;
                assert!(resume.await.expect("resume caller").is_ok());
            }

            let DownloadsCommand::Create(params) = create_command("confirmed") else {
                panic!("expected single request")
            };
            let recording = tokio::spawn(port.execute(DownloadsCommand::RecordFlv(params)));
            let sent = request(&mut peer, method::DAEMON_TASK_RECORD_FLV).await;
            let confirmed = json!({"taskId": "recorded", "created": true});
            reply(&mut peer, &sent, confirmed).await;
            let Ok(DownloadsResult::Value(receipt)) = recording.await.expect("recording caller")
            else {
                panic!("valid recording receipt must confirm creation")
            };
            assert_eq!(receipt["taskId"], "recorded");
            assert_no_request(&mut peer).await;
            drop(peer);
            assert!(connection.await.unwrap().is_err());
        })
        .await
        .expect("recording gate deadline");
    });
}

#[test]
fn structured_uncertain_capture_receipt_pauses_only_local_creation() {
    let runtime = Arc::new(tokio::runtime::Runtime::new().expect("runtime"));
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (client, mut command_rx) = test_client(&runtime);
            let port = AgentDownloadsPort::new(client.clone());
            let (events, _event_rx) = mpsc::channel(1024);
            let (socket, mut peer) = connected_pair().await;
            client.submissions.set_ready(true);
            let mut transport = SubmissionTransport::new(client.submissions.clone());
            let connection = tokio::spawn(async move {
                run_connected(
                    socket,
                    &mut command_rx,
                    &events,
                    Bootstrap::at("agent", 0),
                    PreferenceWrites::new(0),
                    &mut transport,
                )
                .await
            });
            let uncertain = json!({"accepted": true, "deliveryStatus": "uncertain"});
            let routed = tokio::spawn(port.execute(confirm_capture("routed", Some("link:peer"))));
            let sent = request(&mut peer, method::AGENT_CAPTURE_RESOLVE).await;
            reply(&mut peer, &sent, uncertain.clone()).await;
            assert!(matches!(
                routed.await.unwrap(),
                Ok(DownloadsResult::Value(_))
            ));
            assert!(client.submissions.interruption.borrow().is_none());

            let local = tokio::spawn(port.execute(confirm_capture("local", None)));
            let sent = request(&mut peer, method::AGENT_CAPTURE_RESOLVE).await;
            let mut next = port.execute(create_command("queued"));
            assert!(futures_util::poll!(&mut next).is_pending());
            let barrier = tokio::spawn(client.call::<Value, Value>(method::SYSTEM_SNAPSHOT, None));
            let observed = request(&mut peer, method::SYSTEM_SNAPSHOT).await;
            reply(&mut peer, &observed, json!({})).await;
            barrier.await.unwrap().unwrap();

            reply(&mut peer, &sent, uncertain).await;
            assert!(matches!(
                local.await.unwrap(),
                Ok(DownloadsResult::Value(_))
            ));
            assert_eq!(
                client
                    .submissions
                    .interruption
                    .borrow()
                    .as_ref()
                    .and_then(|notice| notice.url.as_deref()),
                Some("https://example.test/local")
            );
            let resume = tokio::spawn(port.execute(DownloadsCommand::ResumeAll));
            let sent = request(&mut peer, method::DAEMON_TASK_RESUME_ALL).await;
            reply(&mut peer, &sent, json!({"ok": true})).await;
            assert!(resume.await.unwrap().is_ok());
            let sent = request(&mut peer, method::DAEMON_TASK_CREATE).await;
            assert_eq!(
                sent["params"]["request"]["url"],
                "https://example.test/queued"
            );
            reply(&mut peer, &sent, json!({"taskId": "queued"})).await;
            assert_eq!(next.await.unwrap().created_task_ids(), ["queued"]);
            drop(peer);
            assert!(connection.await.unwrap().is_err());
        })
        .await
        .expect("capture receipt gate deadline");
    });
}

#[test]
fn cancel_dismisses_only_captures_that_have_not_crossed_the_send_boundary() {
    let runtime = Arc::new(tokio::runtime::Runtime::new().expect("runtime"));
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (client, mut command_rx) = test_client(&runtime);
            let port = Arc::new(AgentDownloadsPort::new(client.clone()));
            let (events, _event_rx) = mpsc::channel(1024);
            let (socket, mut peer) = connected_pair().await;
            let mut transport = SubmissionTransport::new(client.submissions.clone());
            let connection = tokio::spawn(async move {
                run_connected(
                    socket,
                    &mut command_rx,
                    &events,
                    Bootstrap::at("agent", 0),
                    PreferenceWrites::new(0),
                    &mut transport,
                )
                .await
            });

            let cancel = CancelToken::default();
            let submit_port = port.clone();
            let mut unsent = Box::pin(run_submission(
                capture_submission("still-queued"),
                move |command| submit_port.execute(command),
                SubmissionHooks::new(|_| std::future::ready(())).with_cancel(cancel.clone()),
            ));
            assert!(futures_util::poll!(&mut unsent).is_pending());
            let unsent = tokio::spawn(unsent);
            // FIFO marker: the gated confirmation is already in the transport queue.
            let barrier = tokio::spawn(client.call::<Value, Value>(method::SYSTEM_SNAPSHOT, None));
            let observed = request(&mut peer, method::SYSTEM_SNAPSHOT).await;
            reply(&mut peer, &observed, json!({})).await;
            barrier.await.unwrap().unwrap();

            cancel.cancel();
            for _ in 0..2 {
                let preference = request(&mut peer, method::AGENT_PREFERENCES_PATCH).await;
                reply(&mut peer, &preference, json!({"ok": true})).await;
            }
            let dismiss = request(&mut peer, method::AGENT_CAPTURE_RESOLVE).await;
            assert_eq!(dismiss["params"]["transactionId"], "still-queued");
            assert_eq!(dismiss["params"]["accepted"], false);
            reply(&mut peer, &dismiss, json!({"accepted": false})).await;
            let report = unsent.await.unwrap();
            assert!(report.cancelled() && !report.failed());

            client.submissions.set_ready(true);
            let cancel = CancelToken::default();
            let submit_port = port.clone();
            let mut sent = Box::pin(run_submission(
                capture_submission("already-sent"),
                move |command| submit_port.execute(command),
                SubmissionHooks::new(|_| std::future::ready(())).with_cancel(cancel.clone()),
            ));
            assert!(futures_util::poll!(&mut sent).is_pending());
            let sent = tokio::spawn(sent);
            let confirm = request(&mut peer, method::AGENT_CAPTURE_RESOLVE).await;
            assert_eq!(confirm["params"]["transactionId"], "already-sent");
            assert_eq!(confirm["params"]["accepted"], true);

            cancel.cancel();
            for _ in 0..2 {
                let preference = request(&mut peer, method::AGENT_PREFERENCES_PATCH).await;
                reply(&mut peer, &preference, json!({"ok": true})).await;
            }
            let report = sent.await.unwrap();
            assert!(report.cancelled() && report.failed());

            // Since the transport sent confirmation, the later receipt must still be
            // handled and no second resolve (accept or dismiss) may be sent.
            reply(&mut peer, &confirm, json!({"accepted": true})).await;
            let next = tokio::spawn(port.execute(create_command("after-cancel")));
            let sent = request(&mut peer, method::DAEMON_TASK_CREATE).await;
            reply(&mut peer, &sent, json!({"taskId": "after-cancel"})).await;
            assert!(next.await.unwrap().is_ok());
            drop(peer);
            assert!(connection.await.unwrap().is_err());
        })
        .await
        .expect("capture cancellation boundary deadline");
    });
}

#[test]
fn reconnect_reoffers_pending_captures_after_routed_reply_loss_and_local_refresh_rejection() {
    use fluxdown_protocol::{CLOSE_REASON_CAPABILITIES_CHANGED, ErrorReason};
    use tokio_tungstenite::tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};

    let runtime = Arc::new(tokio::runtime::Runtime::new().expect("runtime"));
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (client, mut command_rx) = test_client(&runtime);
            let port = AgentDownloadsPort::new(client.clone());
            let (events, _event_rx) = mpsc::channel(1024);
            client.submissions.set_ready(true);
            let (socket, mut peer) = connected_pair().await;
            let mut transport = SubmissionTransport::new(client.submissions.clone());
            let first_events = events.clone();
            let first_connection = tokio::spawn(async move {
                let result = run_connected(
                    socket,
                    &mut command_rx,
                    &first_events,
                    Bootstrap::at("agent", 0),
                    PreferenceWrites::new(0),
                    &mut transport,
                )
                .await;
                assert!(result.is_err());
                (command_rx, transport)
            });

            let pause = tokio::spawn(port.execute(DownloadsCommand::PauseAll));
            let paused = request(&mut peer, method::DAEMON_TASK_PAUSE_ALL).await;
            reply(&mut peer, &paused, json!({"ok": true})).await;
            assert!(pause.await.expect("pause command").is_ok());

            let route = |id: &str| port.execute(confirm_capture(id, Some("link:other-device")));
            let mut local = port.execute(create_command("local-while-route-in-flight"));
            assert!(futures_util::poll!(&mut local).is_pending());
            let mut lost = vec![route("retained"), route("consumed")];
            for confirmation in &mut lost {
                assert!(futures_util::poll!(confirmation).is_pending());
            }

            // Both routed confirmations pass while the local create remains paused.
            for id in ["retained", "consumed"] {
                let sent = request(&mut peer, method::AGENT_CAPTURE_RESOLVE).await;
                assert_eq!(sent["params"]["transactionId"], id);
                assert_eq!(sent["params"]["routeTarget"], "link:other-device");
            }
            let resume = tokio::spawn(port.execute(DownloadsCommand::ResumeAll));
            let resumed = request(&mut peer, method::DAEMON_TASK_RESUME_ALL).await;
            reply(&mut peer, &resumed, json!({"ok": true})).await;
            assert!(resume.await.expect("resume command").is_ok());
            let sent = request(&mut peer, method::DAEMON_TASK_CREATE).await;
            reply(&mut peer, &sent, json!({"taskId": "local"})).await;
            assert_eq!(
                local.await.expect("local create").created_task_ids(),
                ["local"]
            );

            let rejected = tokio::spawn(port.execute(confirm_capture("refresh", None)));
            let sent = request(&mut peer, method::AGENT_CAPTURE_RESOLVE).await;
            assert_eq!(sent["params"]["transactionId"], "refresh");
            let refresh = RpcErrorData::new(ApplicationErrorCode::Unavailable, true)
                .with_reason(ErrorReason::RpcCapabilitiesRefreshing)
                .confirm_dispatch_rejection();
            peer.send(Message::Text(
                json!({
                    "jsonrpc": "2.0", "id": sent["id"],
                    "error": {"code": -32000, "message": "refresh", "data": refresh},
                })
                .to_string()
                .into(),
            ))
            .await
            .expect("refresh rejection");
            let Err(error) = rejected.await.expect("confirmation response") else {
                panic!("refresh rejected the local confirmation");
            };
            assert_eq!(error, refresh);
            assert!(!client.submissions.subscribe().borrow().suspended());

            // Lose both routed receipts without assuming whether either capture committed.
            peer.close(Some(CloseFrame {
                code: CloseCode::Away,
                reason: CLOSE_REASON_CAPABILITIES_CHANGED.into(),
            }))
            .await
            .expect("close for refresh");
            for confirmation in lost {
                let Err(error) = confirmation.await else {
                    panic!("a lost receipt cannot acknowledge delivery");
                };
                assert_eq!(
                    error.code,
                    fluxdown_protocol::ApplicationErrorCode::Unavailable
                );
            }
            assert!(!client.submissions.subscribe().borrow().suspended());
            assert!(client.submissions.interruption.borrow().is_none());

            let (mut command_rx, mut transport) = first_connection.await.expect("disconnect");
            let snapshot = fluxdown_protocol::AgentSnapshot {
                pending_captures: serde_json::from_value(json!([
                    {
                        "transactionId": "retained",
                        "url": "https://example.test/retained",
                        "createdAtUnixMs": 0,
                    },
                    {
                        "transactionId": "refresh",
                        "url": "https://example.test/refresh",
                        "createdAtUnixMs": 0,
                    },
                    {
                        "transactionId": "other",
                        "url": "https://example.test/other",
                        "createdAtUnixMs": 0,
                    },
                ]))
                .expect("reconnect snapshot captures"),
                ..Default::default()
            };
            let mut reoffers = transport.reconcile_capture_receipts(&snapshot);
            reoffers.sort_unstable();
            assert_eq!(reoffers, ["refresh", "retained"]);

            let (socket, mut peer) = connected_pair().await;
            let reconnect = tokio::spawn(async move {
                run_connected(
                    socket,
                    &mut command_rx,
                    &events,
                    Bootstrap::at("agent", 0),
                    PreferenceWrites::new(0),
                    &mut transport,
                )
                .await
            });
            // No confirmation is replayed, and local work needs no additional resume.
            let next = tokio::spawn(port.execute(create_command("local-after-reconnect")));
            let sent = request(&mut peer, method::DAEMON_TASK_CREATE).await;
            assert_eq!(
                sent["params"]["request"]["url"],
                "https://example.test/local-after-reconnect"
            );
            reply(&mut peer, &sent, json!({"taskId": "next"})).await;
            assert_eq!(
                next.await
                    .expect("next create")
                    .expect("local create")
                    .created_task_ids(),
                ["next"]
            );
            drop(peer);
            assert!(reconnect.await.expect("reconnected transport").is_err());
        })
        .await
        .expect("routed capture test deadline");
    });
}

async fn reject(peer: &mut Peer, request: &Value) {
    peer.send(Message::Text(
        json!({
            "jsonrpc": "2.0", "id": request["id"],
            "error": { "code": -32603, "message": "injected control failure" },
        })
        .to_string()
        .into(),
    ))
    .await
    .expect("failure reply");
}

#[test]
fn definite_non_dispatch_does_not_suspend_downloads_after_reconnect() {
    use fluxdown_protocol::{
        ApplicationErrorCode, ErrorReason, RpcErrorData, RpcErrorObject, RpcResponse,
    };

    let runtime = Arc::new(tokio::runtime::Runtime::new().expect("runtime"));
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(3), async {
            let (client, mut commands) = test_client(&runtime);
            let port = AgentDownloadsPort::new(client.clone());
            let (events, _event_rx) = mpsc::channel(8);
            let mut transport = SubmissionTransport::new(client.submissions.clone());
            client.submissions.set_ready(true);

            let (socket, mut peer) = connected_pair().await;
            let first = tokio::spawn(port.execute(create_command("not-submitted")));
            let rejection = RpcErrorData::new(ApplicationErrorCode::Unavailable, true)
                .with_reason(ErrorReason::RpcCapabilitiesRefreshing);
            let (_, session) = tokio::join!(
                async {
                    let first = request(&mut peer, method::DAEMON_TASK_CREATE).await;
                    let response = RpcResponse::failure(
                        serde_json::from_value(first["id"].clone()).expect("request ID"),
                        RpcErrorObject::application("not dispatched", rejection.clone()),
                    );
                    peer.send(Message::Text(
                        serde_json::to_string(&response)
                            .expect("rejection JSON")
                            .into(),
                    ))
                    .await
                    .expect("rejection reply");
                    peer.close(None).await.expect("refresh close");
                },
                run_connected(
                    socket,
                    &mut commands,
                    &events,
                    Bootstrap::at("old", 0),
                    PreferenceWrites::new(0),
                    &mut transport,
                ),
            );
            assert!(session.is_err(), "peer closed for refresh");
            assert!(matches!(first.await.expect("first create"), Err(error) if error == rejection));
            assert!(client.submissions.interruption.borrow().is_none());

            let (socket, mut peer) = connected_pair().await;
            let next = tokio::spawn(port.execute(create_command("next")));
            let (_, _) = tokio::join!(
                async {
                    let sent = request(&mut peer, method::DAEMON_TASK_CREATE).await;
                    assert_eq!(
                        sent["params"]["request"]["url"],
                        "https://example.test/next"
                    );
                    reply(&mut peer, &sent, json!({"taskId": "next"})).await;
                    let result = next.await.expect("next create").expect("create succeeded");
                    assert_eq!(result.created_task_ids(), ["next"]);
                    peer.close(None).await.expect("close reconnected socket");
                },
                run_connected(
                    socket,
                    &mut commands,
                    &events,
                    Bootstrap::at("new", 0),
                    PreferenceWrites::new(0),
                    &mut transport,
                ),
            );
        })
        .await
        .expect("a fresh create should run without ResumeAll");
    });
}

#[test]
fn dispatch_distinguishes_refresh_rejection_from_uncorrelated_receipt() {
    use fluxdown_protocol::{
        ApplicationErrorCode, ErrorReason, RpcErrorData, RpcErrorObject, RpcResponse,
    };

    let runtime = Arc::new(tokio::runtime::Runtime::new().expect("runtime"));
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(3), async {
            for confirmed in [true, false] {
                let (client, mut commands) = test_client(&runtime);
                let (events, _event_rx) = mpsc::channel(8);
                let mut transport = SubmissionTransport::new(client.submissions.clone());
                let (socket, mut peer) = connected_pair().await;
                let dispatch =
                    tokio::spawn(client.call::<Value, Value>(method::AGENT_LINK_DISPATCH, None));
                let rejection = RpcErrorData::new(ApplicationErrorCode::Unavailable, true)
                    .with_reason(ErrorReason::RpcCapabilitiesRefreshing)
                    .confirm_dispatch_rejection();
                let (_, session) = tokio::join!(
                    async {
                        let sent = request(&mut peer, method::AGENT_LINK_DISPATCH).await;
                        let text = if confirmed {
                            let response = RpcResponse::failure(
                                serde_json::from_value(sent["id"].clone()).expect("request ID"),
                                RpcErrorObject::application("not submitted", rejection.clone()),
                            );
                            serde_json::to_string(&response).expect("refresh rejection JSON")
                        } else {
                            json!({
                                "jsonrpc": "2.0", "id": null,
                                "error": {"code": -32602, "message": "invalid params"},
                            })
                            .to_string()
                        };
                        peer.send(Message::Text(text.into())).await.expect("reply");
                        if confirmed {
                            peer.close(None).await.expect("refresh close");
                        }
                    },
                    run_connected(
                        socket,
                        &mut commands,
                        &events,
                        Bootstrap::at("test", 0),
                        PreferenceWrites::new(0),
                        &mut transport,
                    ),
                );
                assert!(session.is_err(), "connection refreshes");
                let error = dispatch
                    .await
                    .expect("dispatch response")
                    .expect_err("dispatch should fail");
                if confirmed {
                    assert_eq!(error, rejection);
                } else {
                    assert_eq!(error, RpcErrorData::dispatch_delivery_uncertain());
                }
            }
        })
        .await
        .expect("the connection must settle both dispatches");
    });
}

#[test]
fn torrent_import_resync_reports_lost_reply_for_event_gaps_and_bad_responses() {
    use fluxdown_protocol::{AgentEvent, ErrorReason, EventFrame, ServiceEvent};

    let runtime = Arc::new(tokio::runtime::Runtime::new().expect("runtime"));
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(3), async {
            let gap = EventFrame {
                epoch: "test".to_owned(),
                sequence: 3,
                previous: None,
                event: ServiceEvent::Agent(AgentEvent::DaemonConnectionChanged(true)),
            };
            let gap = json!({
                "jsonrpc": "2.0", "method": method::SERVICE_EVENT, "params": gap,
            })
            .to_string();
            for invalid in [gap, r#"{"jsonrpc":"2.0","id":10}"#.to_owned()] {
                let (client, mut commands) = test_client(&runtime);
                let port = AgentDownloadsPort::new(client.clone());
                let (events, _event_rx) = mpsc::channel(8);
                let mut transport = SubmissionTransport::new(client.submissions.clone());
                client.submissions.set_ready(true);
                let (socket, mut peer) = connected_pair().await;
                let import = tokio::spawn(port.execute(DownloadsCommand::CreateFromTorrent {
                    task_id: "completed-torrent".to_owned(),
                }));
                let (_, session) = tokio::join!(
                    async {
                        let sent =
                            request(&mut peer, method::DAEMON_TASK_CREATE_FROM_TORRENT).await;
                        assert_eq!(sent["params"]["taskId"], "completed-torrent");
                        peer.send(Message::Text(invalid.into()))
                            .await
                            .expect("resync frame");
                    },
                    run_connected(
                        socket,
                        &mut commands,
                        &events,
                        Bootstrap {
                            create_from_torrent: true,
                            ..Bootstrap::at("test", 0)
                        },
                        PreferenceWrites::new(0),
                        &mut transport,
                    ),
                );
                assert!(session.is_err(), "bad frame must resync");
                let Err(error) = import.await.expect("import response") else {
                    panic!("torrent import did not receive a success reply");
                };
                assert_eq!(error.reason, Some(ErrorReason::RpcReplyLost));
                assert!(!error.retryable);
            }
        })
        .await
        .expect("both resyncs settle pending requests");
    });
}

#[tokio::test]
async fn torrent_import_admitted_before_page_refresh_receives_its_reply() {
    use fluxdown_protocol::{
        AgentEvent, ApplicationErrorCode, CLOSE_REASON_CAPABILITIES_CHANGED, DaemonEvent,
        ErrorReason, EventFrame, RequestId, RpcErrorData, RpcErrorObject, RpcResponse,
        ServiceEvent,
    };
    use tokio::sync::oneshot;
    use tokio_tungstenite::tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};

    tokio::time::timeout(Duration::from_secs(3), async {
        let (socket, mut peer) = connected_pair().await;
        let (commands, mut command_rx) = mpsc::channel(8);
        let (events, mut event_rx) = mpsc::channel(8);
        let gate = Arc::new(crate::downloads_port::SubmissionGate::default());
        gate.set_ready(true);
        let mut transport = SubmissionTransport::new(gate);
        let (unsent_ack, mut unsent_response) = oneshot::channel();
        let (next_import_ack, mut next_import_response) = oneshot::channel();
        let (session, ()) =
            tokio::join!(
                run_connected(
                    socket,
                    &mut command_rx,
                    &events,
                    Bootstrap {
                        create_from_torrent: true,
                        acknowledge_ui_ready: true,
                        ..Bootstrap::at("test", 0)
                    },
                    PreferenceWrites::new(0),
                    &mut transport,
                ),
                async {
                    let ready = request(&mut peer, method::SYSTEM_PING).await;
                    assert_eq!(ready["params"], json!({"uiReady": true}));
                    reply(&mut peer, &ready, json!({"ok": true, "taskWindowIds": []})).await;

                    let (ack, response) = oneshot::channel();
                    commands
                        .send(ClientCommand::new(
                            method::DAEMON_TASK_CREATE_FROM_TORRENT.to_owned(),
                            Some(json!({"taskId": "completed-torrent"})),
                            ack,
                        ))
                        .await
                        .expect("submit torrent import");
                    let import = request(&mut peer, method::DAEMON_TASK_CREATE_FROM_TORRENT).await;

                    let notification =
                        |sequence, event| {
                            let frame = EventFrame {
                                epoch: "test".to_owned(),
                                sequence,
                                previous: None,
                                event: ServiceEvent::Agent(event),
                            };
                            Message::Text(json!({
                        "jsonrpc": "2.0", "method": method::SERVICE_EVENT, "params": frame,
                    }).to_string().into())
                        };
                    peer.send(notification(
                        1,
                        AgentEvent::Daemon(DaemonEvent::TablesReloading {
                            tasks: Some(1),
                            queue: None,
                        }),
                    ))
                    .await
                    .expect("start paging during the admitted import");
                    let page = request(&mut peer, method::SYSTEM_TASK_PAGE).await;
                    let rejection = RpcResponse::failure(
                        RequestId::Integer(page["id"].as_i64().expect("page request id")),
                        RpcErrorObject::application(
                            "refresh",
                            RpcErrorData::new(ApplicationErrorCode::Unavailable, true)
                                .with_reason(ErrorReason::RpcCapabilitiesRefreshing),
                        ),
                    );
                    peer.send(Message::Text(
                        serde_json::to_string(&rejection)
                            .expect("page rejection")
                            .into(),
                    ))
                    .await
                    .expect("reject paging while import is still admitted");
                    peer.send(notification(
                        2,
                        AgentEvent::CaptureTasksStarted(vec!["launch".to_owned()]),
                    ))
                    .await
                    .expect("establish that the client has read past the rejection");
                    assert!(matches!(
                        event_rx.recv().await,
                        Some(super::AgentClientEvent::UiReady(launches)) if launches.is_empty()
                    ));
                    assert!(matches!(
                        event_rx.recv().await,
                        Some(super::AgentClientEvent::Event(_))
                    ));
                    assert!(matches!(event_rx.recv().await,
                        Some(super::AgentClientEvent::CaptureLaunches(launches))
                            if matches!(launches.as_slice(), [fluxdown_protocol::TaskWindowLaunch::Started(id)] if id == "launch")
                    ));

                    commands
                        .send(ClientCommand::new(
                            method::DAEMON_TASK_CREATE_FROM_TORRENT.to_owned(),
                            Some(json!({"taskId": "another-completed-torrent"})),
                            next_import_ack,
                        ))
                        .await
                        .expect("queue another torrent import during refresh");
                    commands
                        .send(ClientCommand::new(
                            method::SYSTEM_PING.to_owned(),
                            None,
                            unsent_ack,
                        ))
                        .await
                        .expect("queue work during refresh");
                    reply(&mut peer, &import, json!({"taskId": "imported"})).await;
                    assert_eq!(
                        response
                            .await
                            .expect("response channel")
                            .into_rpc_result()
                            .expect("admitted import succeeded"),
                        json!({"taskId": "imported"}),
                    );
                    peer.close(Some(CloseFrame {
                        code: CloseCode::Away,
                        reason: CLOSE_REASON_CAPABILITIES_CHANGED.into(),
                    }))
                    .await
                    .expect("finish capability drain");
                },
            );
        assert!(session.is_err(), "the close still requires a reconnect");
        assert!(matches!(
            unsent_response.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert!(matches!(
            next_import_response.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));

        let (socket, mut peer) = connected_pair().await;
        let (session, ()) = tokio::join!(
            run_connected(
                socket,
                &mut command_rx,
                &events,
                Bootstrap::at("without-torrent-import", 0),
                PreferenceWrites::new(0),
                &mut transport,
            ),
            async {
                let ping = request(&mut peer, method::SYSTEM_PING).await;
                reply(&mut peer, &ping, json!({"ok": true})).await;
                let error = next_import_response
                    .await
                    .expect("queued import response")
                    .into_rpc_result()
                    .expect_err("new connection does not support artifact import");
                assert_eq!(error.code, ApplicationErrorCode::Unsupported);
                assert_eq!(
                    unsent_response
                        .await
                        .expect("queued ping response")
                        .into_rpc_result()
                        .expect("ping succeeded after reconnect"),
                    json!({"ok": true}),
                );
                peer.close(None).await.expect("close second connection");
            },
        );
        assert!(session.is_err());
    })
    .await
    .expect("drain delivered the admitted import reply");
}

#[test]
fn queued_unsent_create_survives_disconnect_and_pause_overtakes_it() {
    let runtime = Arc::new(tokio::runtime::Runtime::new().expect("runtime"));
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(10), async {
            let (client, mut command_rx) = test_client(&runtime);
            let port = AgentDownloadsPort::new(client.clone());
            let (events, _event_rx) = mpsc::channel(1024);
            client.submissions.set_ready(true);
            // Poll through AgentClient::call into mpsc, but do not send it.
            let mut first = port.execute(create_command("queued-before-disconnect"));
            assert!(futures_util::poll!(&mut first).is_pending());
            client.submissions.set_ready(false);
            let mut barrier = client.call::<Value, Value>(method::SYSTEM_SNAPSHOT, None);
            assert!(futures_util::poll!(&mut barrier).is_pending());
            let (socket, mut peer) = connected_pair().await;
            let mut transport = SubmissionTransport::new(client.submissions.clone());
            let first_events = events.clone();
            let connection = tokio::spawn(async move {
                let result = run_connected(
                    socket,
                    &mut command_rx,
                    &first_events,
                    Bootstrap::at("first", 0),
                    PreferenceWrites::new(0),
                    &mut transport,
                )
                .await;
                assert!(result.is_err());
                (command_rx, transport)
            });
            // This normal RPC is after create in mpsc and proves the transport
            // has deferred create rather than sending it while disconnected.
            request(&mut peer, method::SYSTEM_SNAPSHOT).await;
            drop(peer);
            let (mut command_rx, mut transport) = connection.await.expect("disconnected transport");
            assert_eq!(transport.unsent.len(), 1);
            assert!(barrier.await.is_err());
            assert!(futures_util::poll!(&mut first).is_pending());
            assert!(client.submissions.interruption.borrow().is_none());

            let pause = tokio::spawn(port.execute(DownloadsCommand::PauseAll));
            let (socket, mut peer) = connected_pair().await;
            let connection = tokio::spawn(async move {
                run_connected(
                    socket,
                    &mut command_rx,
                    &events,
                    Bootstrap::at("reconnected", 0),
                    PreferenceWrites::new(0),
                    &mut transport,
                )
                .await
            });
            client.submissions.set_ready(true);
            let pause_request = request(&mut peer, method::DAEMON_TASK_PAUSE_ALL).await;
            reply(&mut peer, &pause_request, json!({"ok": true})).await;
            assert!(pause.await.expect("pause").is_ok());
            let mut second = port.execute(create_command("new-while-paused"));
            assert!(futures_util::poll!(&mut second).is_pending());
            assert_no_request(&mut peer).await;

            let resume = tokio::spawn(port.execute(DownloadsCommand::ResumeAll));
            let resume_request = request(&mut peer, method::DAEMON_TASK_RESUME_ALL).await;
            reply(&mut peer, &resume_request, json!({"ok": true})).await;
            assert!(resume.await.expect("resume").is_ok());
            let first_request = request(&mut peer, method::DAEMON_TASK_CREATE).await;
            assert_eq!(
                first_request["params"]["request"]["url"],
                "https://example.test/queued-before-disconnect"
            );
            reply(&mut peer, &first_request, json!({"taskId": "first"})).await;
            assert!(first.await.is_ok());
            let second_request = request(&mut peer, method::DAEMON_TASK_CREATE).await;
            assert_eq!(
                second_request["params"]["request"]["url"],
                "https://example.test/new-while-paused"
            );
            reply(&mut peer, &second_request, json!({"taskId": "second"})).await;
            assert!(second.await.is_ok());
            assert_no_request(&mut peer).await;
            connection.abort();
            match connection.await {
                Err(error) => assert!(error.is_cancelled()),
                Ok(_) => panic!("connection should be cancelled"),
            }
        })
        .await
        .expect("unsent create test deadline");
    });
}

#[test]
fn failed_resume_preserves_running_or_paused_import_state() {
    let runtime = Arc::new(tokio::runtime::Runtime::new().expect("runtime"));
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(10), async {
            let (client, mut command_rx) = test_client(&runtime);
            let port = AgentDownloadsPort::new(client.clone());
            let (events, _event_rx) = mpsc::channel(1024);
            let (socket, mut peer) = connected_pair().await;
            let mut transport = SubmissionTransport::new(client.submissions.clone());
            client.submissions.set_ready(true);
            let connection = tokio::spawn(async move {
                run_connected(
                    socket,
                    &mut command_rx,
                    &events,
                    Bootstrap::at("test", 0),
                    PreferenceWrites::new(0),
                    &mut transport,
                )
                .await
            });
            // A resume while already running must not manufacture a persistent
            // pause when the RPC fails, even with a create waiting behind it.
            let resume = tokio::spawn(port.execute(DownloadsCommand::ResumeAll));
            let mut first = port.execute(create_command("running"));
            assert!(futures_util::poll!(&mut first).is_pending());
            let resume_request = request(&mut peer, method::DAEMON_TASK_RESUME_ALL).await;
            reject(&mut peer, &resume_request).await;
            assert!(resume.await.expect("failed resume").is_err());
            let create = request(&mut peer, method::DAEMON_TASK_CREATE).await;
            reply(&mut peer, &create, json!({"taskId": "running"})).await;
            assert!(first.await.is_ok());

            let pause = tokio::spawn(port.execute(DownloadsCommand::PauseAll));
            let pause_request = request(&mut peer, method::DAEMON_TASK_PAUSE_ALL).await;
            reply(&mut peer, &pause_request, json!({"ok": true})).await;
            assert!(pause.await.expect("pause").is_ok());
            let resume = tokio::spawn(port.execute(DownloadsCommand::ResumeAll));
            let mut second = port.execute(create_command("paused"));
            assert!(futures_util::poll!(&mut second).is_pending());
            let resume_request = request(&mut peer, method::DAEMON_TASK_RESUME_ALL).await;
            reject(&mut peer, &resume_request).await;
            assert!(resume.await.expect("failed paused resume").is_err());
            assert_no_request(&mut peer).await;
            let resume = tokio::spawn(port.execute(DownloadsCommand::ResumeAll));
            let resume_request = request(&mut peer, method::DAEMON_TASK_RESUME_ALL).await;
            reply(&mut peer, &resume_request, json!({"ok": true})).await;
            assert!(resume.await.expect("successful resume").is_ok());
            let create = request(&mut peer, method::DAEMON_TASK_CREATE).await;
            assert_eq!(
                create["params"]["request"]["url"],
                "https://example.test/paused"
            );
            reply(&mut peer, &create, json!({"taskId": "paused"})).await;
            assert!(second.await.is_ok());
            connection.abort();
            match connection.await {
                Err(error) => assert!(error.is_cancelled()),
                Ok(_) => panic!("connection should be cancelled"),
            }
        })
        .await
        .expect("resume failure test deadline");
    });
}

#[test]
fn overlapping_resume_success_then_failure_keeps_successful_resume() {
    let runtime = Arc::new(tokio::runtime::Runtime::new().expect("runtime"));
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(10), async {
            let (client, mut command_rx) = test_client(&runtime);
            let port = AgentDownloadsPort::new(client.clone());
            let (events, _event_rx) = mpsc::channel(1024);
            let (socket, mut peer) = connected_pair().await;
            let mut transport = SubmissionTransport::new(client.submissions.clone());
            client.submissions.set_ready(true);
            let connection = tokio::spawn(async move {
                run_connected(
                    socket,
                    &mut command_rx,
                    &events,
                    Bootstrap::at("test", 0),
                    PreferenceWrites::new(0),
                    &mut transport,
                )
                .await
            });
            let pause = tokio::spawn(port.execute(DownloadsCommand::PauseAll));
            let pause_request = request(&mut peer, method::DAEMON_TASK_PAUSE_ALL).await;
            reply(&mut peer, &pause_request, json!({"ok": true})).await;
            assert!(pause.await.expect("pause").is_ok());
            let mut create = port.execute(create_command("after-overlapping-resumes"));
            assert!(futures_util::poll!(&mut create).is_pending());

            let first = tokio::spawn(port.execute(DownloadsCommand::ResumeAll));
            let first_request = request(&mut peer, method::DAEMON_TASK_RESUME_ALL).await;
            // The second call is registered before the first reply. It blocks
            // admission, but must not invalidate the first successful resume.
            let second = tokio::spawn(port.execute(DownloadsCommand::ResumeAll));
            reply(&mut peer, &first_request, json!({"ok": true})).await;
            assert!(first.await.expect("first resume").is_ok());
            let second_request = request(&mut peer, method::DAEMON_TASK_RESUME_ALL).await;
            assert_no_request(&mut peer).await;
            reject(&mut peer, &second_request).await;
            assert!(second.await.expect("second resume fails").is_err());
            let created = request(&mut peer, method::DAEMON_TASK_CREATE).await;
            assert_eq!(
                created["params"]["request"]["url"],
                "https://example.test/after-overlapping-resumes"
            );
            reply(&mut peer, &created, json!({"taskId": "created"})).await;
            assert!(create.await.is_ok());
            connection.abort();
            match connection.await {
                Err(error) => assert!(error.is_cancelled()),
                Ok(_) => panic!("connection should be cancelled"),
            }
        })
        .await
        .expect("overlapping resume test deadline");
    });
}

fn many_params(count: usize, batch_id: &str) -> Box<fluxdown_protocol::DaemonCreateTasksParams> {
    Box::new(fluxdown_protocol::DaemonCreateTasksParams {
        batch_id: batch_id.to_owned(),
        category_route: None,
        common: serde_json::from_value(json!({"url": ""})).expect("common request"),
        items: (0..count)
            .map(|index| fluxdown_protocol::CreateTaskItem {
                url: format!("https://example.test/{index}"),
                ..Default::default()
            })
            .collect(),
    })
}

fn many_reply(count: usize) -> Value {
    json!({
        "results": (0..count)
            .map(|index| json!({"taskId": format!("t{index}")}))
            .collect::<Vec<_>>(),
    })
}

#[test]
fn create_many_resends_same_batch_after_disconnect_without_pausing_the_gate() {
    let runtime = Arc::new(tokio::runtime::Runtime::new().expect("runtime"));
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(10), async {
            let (client, mut command_rx) = test_client(&runtime);
            let port = Arc::new(AgentDownloadsPort::new(client.clone()));
            let (events, _event_rx) = mpsc::channel(1024);
            client.submissions.set_ready(true);
            let (socket, mut peer) = connected_pair().await;
            let mut transport = SubmissionTransport::new(client.submissions.clone());
            let first_events = events.clone();
            let first_connection = tokio::spawn(async move {
                let result = run_connected(
                    socket,
                    &mut command_rx,
                    &first_events,
                    Bootstrap::at("first", 0),
                    PreferenceWrites::new(0),
                    &mut transport,
                )
                .await;
                assert!(result.is_err(), "peer deliberately disconnects");
                (command_rx, transport)
            });
            let submit_port = port.clone();
            let submission = tokio::spawn(run_submission(
                NewDownloadSubmission::Tasks {
                    common: Box::new(
                        serde_json::from_value(json!({"url": ""})).expect("common request"),
                    ),
                    items: (0..257)
                        .map(|index| fluxdown_protocol::CreateTaskItem {
                            url: format!("https://example.test/{index}"),
                            ..Default::default()
                        })
                        .collect(),
                    captures: Vec::new(),
                    category_route: None,
                    last_category_mode: "auto".to_owned(),
                    offered_save_dir: String::new(),
                    subfolder_base: None,
                },
                move |command| submit_port.execute(command),
                SubmissionHooks::new(|_| tokio::time::sleep(Duration::from_millis(1))),
            ));
            let first = request(&mut peer, method::DAEMON_TASK_CREATE_MANY).await;
            let batch_id = first["params"]["batchId"].clone();
            assert_eq!(first["params"]["items"].as_array().map(Vec::len), Some(256));
            // The server may have committed this chunk; the answer never arrives.
            drop(peer);
            let (mut command_rx, mut transport) = first_connection.await.expect("first connection");
            client.submissions.set_ready(false);
            // Idempotent chunks are resent by the caller: no pause, no interruption notice.
            assert!(client.submissions.interruption.borrow().is_none());
            let (socket, mut peer) = connected_pair().await;
            let second_connection = tokio::spawn(async move {
                run_connected(
                    socket,
                    &mut command_rx,
                    &events,
                    Bootstrap::at("second", 0),
                    PreferenceWrites::new(0),
                    &mut transport,
                )
                .await
            });
            client.submissions.set_ready(true);
            let resend = request(&mut peer, method::DAEMON_TASK_CREATE_MANY).await;
            assert_eq!(resend["params"]["batchId"], batch_id);
            assert_eq!(
                resend["params"]["items"].as_array().map(Vec::len),
                Some(256)
            );
            reply(&mut peer, &resend, many_reply(256)).await;
            let last = request(&mut peer, method::DAEMON_TASK_CREATE_MANY).await;
            assert_ne!(last["params"]["batchId"], batch_id);
            assert_eq!(last["params"]["items"].as_array().map(Vec::len), Some(1));
            reply(&mut peer, &last, many_reply(1)).await;
            // 上次目录、目录历史、分类模式记忆三条本机偏好。
            for _ in 0..3 {
                let preference = request(&mut peer, method::AGENT_PREFERENCES_PATCH).await;
                reply(&mut peer, &preference, json!({"ok": true})).await;
            }
            let report = submission.await.expect("submission completes");
            assert!(!report.failed() && !report.cancelled());
            assert_eq!(report.created_task_ids().len(), 257);
            assert!(client.submissions.interruption.borrow().is_none());
            second_connection.abort();
            match second_connection.await {
                Err(error) => assert!(error.is_cancelled()),
                Ok(_) => panic!("connection should be cancelled"),
            }
        })
        .await
        .expect("createMany resend test deadline");
    });
}

#[test]
fn cancelled_unsent_create_many_is_skipped_by_the_transport() {
    let runtime = Arc::new(tokio::runtime::Runtime::new().expect("runtime"));
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(10), async {
            let (client, mut command_rx) = test_client(&runtime);
            let port = AgentDownloadsPort::new(client.clone());
            let (events, _event_rx) = mpsc::channel(1024);
            // Queued while the gate is closed, then abandoned by the caller.
            let mut cancelled = port.execute(DownloadsCommand::CreateMany(many_params(3, "gone")));
            assert!(futures_util::poll!(&mut cancelled).is_pending());
            drop(cancelled);
            let (socket, mut peer) = connected_pair().await;
            let mut transport = SubmissionTransport::new(client.submissions.clone());
            let connection = tokio::spawn(async move {
                run_connected(
                    socket,
                    &mut command_rx,
                    &events,
                    Bootstrap::at("cancelled", 0),
                    PreferenceWrites::new(0),
                    &mut transport,
                )
                .await
            });
            let mut kept = port.execute(DownloadsCommand::CreateMany(many_params(2, "kept")));
            assert!(futures_util::poll!(&mut kept).is_pending());
            client.submissions.set_ready(true);
            // The abandoned chunk is dropped unsent; the next request on the wire is the live one.
            let live = request(&mut peer, method::DAEMON_TASK_CREATE_MANY).await;
            assert_eq!(live["params"]["batchId"], "kept");
            reply(&mut peer, &live, many_reply(2)).await;
            assert!(kept.await.is_ok());
            assert_no_request(&mut peer).await;
            connection.abort();
            match connection.await {
                Err(error) => assert!(error.is_cancelled()),
                Ok(_) => panic!("connection should be cancelled"),
            }
        })
        .await
        .expect("cancelled createMany test deadline");
    });
}

#[test]
fn mixed_capture_receipt_pauses_on_unknown_and_reports_unclaimed_not_added_urls() {
    use crate::app::{CaptureSubmissionFailure, capture_calls, submit_captures_detached};

    let runtime = Arc::new(tokio::runtime::Runtime::new().expect("runtime"));
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (client, mut command_rx) = test_client(&runtime);
            let port = AgentDownloadsPort::new(client.clone());
            let (events, _event_rx) = mpsc::channel(1024);
            let (socket, mut peer) = connected_pair().await;
            let mut transport = SubmissionTransport::new(client.submissions.clone());
            let mut interruptions = client.submissions.interruption.subscribe();
            client.submissions.set_ready(true);
            let connection = tokio::spawn(async move {
                run_connected(
                    socket,
                    &mut command_rx,
                    &events,
                    Bootstrap {
                        capture_batch: true,
                        ..Bootstrap::at("mixed-capture", 0)
                    },
                    PreferenceWrites::new(0),
                    &mut transport,
                )
                .await
            });

            let submit = |name: &str| {
                let captures = capture_calls(
                    [
                        SystemOpenTarget::Link(format!("https://example.test/{name}")),
                        SystemOpenTarget::Torrent("/tmp/capture.torrent".into()),
                    ],
                    true,
                )
                .expect("capture");
                submit_captures_detached(&client, captures)
            };
            let definite = submit("definite");
            let sent = request(&mut peer, method::AGENT_CAPTURE_SUBMIT).await;
            reply(
                &mut peer,
                &sent,
                json!({"rejected": 2, "failedCount": 2, "unknown": 0}),
            )
            .await;
            assert_eq!(
                definite.await.expect("confirmed failure reported"),
                Some(CaptureSubmissionFailure::BatchNotAdded(2))
            );
            assert!(!client.submissions.subscribe().borrow().suspended());
            assert!(interruptions.borrow().is_none());

            let uncertain = submit("uncertain");
            let sent = request(&mut peer, method::AGENT_CAPTURE_SUBMIT).await;
            reply(
                &mut peer,
                &sent,
                json!({
                    "rejected": 1, "unreportedRejected": 1, "unknown": 1,
                    "unattempted": 5, "unreportedUnattempted": 2,
                    "failedCount": 1, "uncertainCount": 1,
                }),
            )
            .await;
            assert_eq!(
                uncertain.await.expect("unknown result reported"),
                Some(CaptureSubmissionFailure::BatchUnknown { not_added: 3 })
            );
            interruptions.changed().await.expect("interruption notice");
            assert!(interruptions.borrow_and_update().is_some());
            assert!(client.submissions.subscribe().borrow().suspended());

            let fresh = submit("fresh");
            assert_no_request(&mut peer).await;
            let resume = tokio::spawn(port.execute(DownloadsCommand::ResumeAll));
            let sent = request(&mut peer, method::DAEMON_TASK_RESUME_ALL).await;
            reply(&mut peer, &sent, json!({"ok": true})).await;
            assert!(resume.await.expect("resume").is_ok());
            let sent = request(&mut peer, method::AGENT_CAPTURE_SUBMIT).await;
            assert_eq!(
                sent["params"]["items"][0]["request"]["url"],
                "https://example.test/fresh"
            );
            reply(&mut peer, &sent, json!({"rejected": 0})).await;
            assert_eq!(fresh.await.expect("new submission completed"), None);
            assert_no_request(&mut peer).await;
            connection.abort();
            assert!(connection.await.is_err_and(|error| error.is_cancelled()));
        })
        .await
        .expect("mixed capture receipt test deadline");
    });
}

#[test]
fn legacy_system_open_sends_single_items_and_never_replays_an_unknown_torrent() {
    use crate::app::{CaptureSubmissionFailure, capture_calls, submit_captures_detached};

    let runtime = Arc::new(tokio::runtime::Runtime::new().expect("runtime"));
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (client, mut command_rx) = test_client(&runtime);
            let port = AgentDownloadsPort::new(client.clone());
            let (events, _event_rx) = mpsc::channel(1024);
            let (socket, mut peer) = connected_pair().await;
            let mut transport = SubmissionTransport::new(client.submissions.clone());
            let mut interruptions = client.submissions.interruption.subscribe();
            let first_events = events.clone();
            client.submissions.set_ready(true);
            let connection = tokio::spawn(async move {
                let result = run_connected(
                    socket,
                    &mut command_rx,
                    &first_events,
                    Bootstrap::at("legacy-capture", 0),
                    PreferenceWrites::new(0),
                    &mut transport,
                )
                .await;
                assert!(result.is_err());
                (command_rx, transport)
            });
            let captures = capture_calls(
                [
                    SystemOpenTarget::Link(
                        "fluxdown://download?url=https%3A%2F%2Fexample.test%2Fone&filename=one.zip"
                            .into(),
                    ),
                    SystemOpenTarget::Link("magnet:?xt=urn:btih:two".into()),
                    SystemOpenTarget::Torrent("/tmp/uncertain.torrent".into()),
                    SystemOpenTarget::Torrent("/tmp/last.torrent".into()),
                ],
                true,
            )
            .expect("capture");
            let finished = submit_captures_detached(&client, captures);
            let first = request(&mut peer, method::AGENT_CAPTURE_SUBMIT).await;
            assert_eq!(
                first["params"],
                json!({
                    "silent": true, "association": null, "contextUnknown": true,
                    "request": {"url": "https://example.test/one", "filename": "one.zip"},
                }),
            );
            reply(&mut peer, &first, json!({"taskIds": ["first"]})).await;
            let second = request(&mut peer, method::AGENT_CAPTURE_SUBMIT).await;
            assert_eq!(
                second["params"],
                json!({
                    "silent": true, "association": "magnet", "contextUnknown": false,
                    "request": {"url": "magnet:?xt=urn:btih:two", "filename": ""},
                }),
            );
            reject(&mut peer, &second).await;
            let torrent = request(&mut peer, method::AGENT_CAPTURE_SUBMIT_TORRENT_FILE).await;
            assert_eq!(
                torrent["params"],
                json!({"silent": true, "association": "torrent", "path": "/tmp/uncertain.torrent"}),
            );
            drop(peer);
            interruptions
                .changed()
                .await
                .expect("lost reply interrupts");
            assert_eq!(
                interruptions
                    .borrow_and_update()
                    .as_ref()
                    .and_then(|notice| notice.url.as_deref()),
                Some("/tmp/uncertain.torrent"),
            );
            assert!(client.submissions.subscribe().borrow().suspended());
            let (mut command_rx, mut transport) = connection.await.expect("disconnect");

            let (socket, mut peer) = connected_pair().await;
            let connection = tokio::spawn(async move {
                run_connected(
                    socket,
                    &mut command_rx,
                    &events,
                    Bootstrap::at("legacy-capture-reconnected", 0),
                    PreferenceWrites::new(0),
                    &mut transport,
                )
                .await
            });
            let resume = tokio::spawn(port.execute(DownloadsCommand::ResumeAll));
            let sent = request(&mut peer, method::DAEMON_TASK_RESUME_ALL).await;
            reply(&mut peer, &sent, json!({"ok": true})).await;
            assert!(resume.await.expect("resume").is_ok());
            let last = request(&mut peer, method::AGENT_CAPTURE_SUBMIT_TORRENT_FILE).await;
            assert_eq!(
                last["params"],
                json!({"silent": true, "association": "torrent", "path": "/tmp/last.torrent"}),
            );
            reply(&mut peer, &last, json!({"taskId": "last"})).await;
            assert_eq!(
                finished.await.expect("legacy capture completes"),
                Some(CaptureSubmissionFailure::BatchUnknown { not_added: 1 }),
            );
            assert_no_request(&mut peer).await;
            connection.abort();
            assert!(connection.await.is_err_and(|error| error.is_cancelled()));
        })
        .await
        .expect("legacy system-open test deadline");
    });
}

#[test]
fn legacy_wrapper_refresh_rejection_keeps_unsent_torrent_open_runnable() {
    use crate::app::{CaptureSubmissionFailure, capture_calls, submit_captures_detached};
    use fluxdown_protocol::{CLOSE_REASON_CAPABILITIES_CHANGED, ErrorReason};
    use tokio_tungstenite::tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};

    let runtime = Arc::new(tokio::runtime::Runtime::new().expect("runtime"));
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(3), async {
            let (client, mut commands) = test_client(&runtime);
            let (events, _event_rx) = mpsc::channel(8);
            let mut transport = SubmissionTransport::new(client.submissions.clone());
            client.submissions.set_ready(true);
            let finished = submit_captures_detached(
                &client,
                capture_calls(
                    [
                        SystemOpenTarget::Link(
                            "fluxdown://download?url=https://example.test/one%0Ahttps://example.test/two"
                                .into(),
                        ),
                        SystemOpenTarget::Torrent("/tmp/remaining.torrent".into()),
                    ],
                    true,
                )
                .expect("mixed capture"),
            );
            let (socket, mut peer) = connected_pair().await;
            let (session, ()) = tokio::join!(
                run_connected(
                    socket,
                    &mut commands,
                    &events,
                    Bootstrap::at("legacy", 0),
                    PreferenceWrites::new(0),
                    &mut transport,
                ),
                async {
                    let wrapper = request(&mut peer, method::AGENT_CAPTURE_SUBMIT).await;
                    assert_eq!(
                        wrapper["params"]["request"]["url"],
                        "https://example.test/one\nhttps://example.test/two",
                    );
                    let error = RpcErrorData::new(ApplicationErrorCode::Unavailable, true)
                        .with_reason(ErrorReason::RpcCapabilitiesRefreshing);
                    peer.send(Message::Text(
                        json!({
                            "jsonrpc": "2.0",
                            "id": wrapper["id"],
                            "error": {"code": -32000, "message": "refresh", "data": error},
                        })
                        .to_string()
                        .into(),
                    ))
                    .await
                    .expect("confirmed rejection");
                    peer.close(Some(CloseFrame {
                        code: CloseCode::Away,
                        reason: CLOSE_REASON_CAPABILITIES_CHANGED.into(),
                    }))
                    .await
                    .expect("close after rejecting the wrapper");
                },
            );
            assert!(session.is_err());
            assert!(client.submissions.interruption.borrow().is_none());

            let (socket, mut peer) = connected_pair().await;
            let (session, ()) = tokio::join!(
                run_connected(
                    socket,
                    &mut commands,
                    &events,
                    Bootstrap {
                        capture_batch: true,
                        ..Bootstrap::at("modern", 0)
                    },
                    PreferenceWrites::new(0),
                    &mut transport,
                ),
                async {
                    let torrent = request(&mut peer, method::AGENT_CAPTURE_SUBMIT_TORRENT_FILE).await;
                    assert_eq!(torrent["params"]["path"], "/tmp/remaining.torrent");
                    reply(&mut peer, &torrent, json!({"taskId": "created"})).await;
                    assert_eq!(
                        finished.await.expect("mixed capture receipt"),
                        Some(CaptureSubmissionFailure::BatchNotAdded(2))
                    );
                    peer.close(None).await.expect("close second connection");
                },
            );
            assert!(session.is_err());
        })
        .await
        .expect("an unsent torrent open does not require ResumeAll after a confirmed rejection");
    });
}

#[test]
fn legacy_torrent_unavailable_is_unknown_and_pauses_remaining_files() {
    check_system_open_error_receipt(false, false, true, ApplicationErrorCode::Unavailable);
}

#[test]
fn modern_torrent_unavailable_remains_a_definite_rejection() {
    check_system_open_error_receipt(true, false, false, ApplicationErrorCode::Unavailable);
}

#[test]
fn legacy_url_unavailable_is_reported_as_uncertain() {
    check_system_open_error_receipt(false, true, false, ApplicationErrorCode::Unavailable);
}

#[test]
fn legacy_wrapper_unavailable_pauses_later_torrent_chunk_without_replay() {
    check_system_open_error_receipt(false, true, true, ApplicationErrorCode::Unavailable);
}

#[test]
fn legacy_wrapper_conflict_pauses_mixed_open_until_resume() {
    check_system_open_error_receipt(false, true, true, ApplicationErrorCode::Conflict);
}

fn check_system_open_error_receipt(
    capture_batch: bool,
    first_is_url: bool,
    with_tail: bool,
    error_code: ApplicationErrorCode,
) {
    use crate::app::{CaptureSubmissionFailure, capture_calls, submit_captures_detached};
    use fluxdown_protocol::capture_link::SYSTEM_OPEN_BATCH_LIMIT;

    let runtime = Arc::new(tokio::runtime::Runtime::new().expect("runtime"));
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (client, mut command_rx) = test_client(&runtime);
            let port = AgentDownloadsPort::new(client.clone());
            let (events, _event_rx) = mpsc::channel(1024);
            let (socket, mut peer) = connected_pair().await;
            let mut transport = SubmissionTransport::new(client.submissions.clone());
            let mut interruptions = client.submissions.interruption.subscribe();
            client.submissions.set_ready(true);
            let connection = tokio::spawn(async move {
                run_connected(
                    socket,
                    &mut command_rx,
                    &events,
                    Bootstrap {
                        capture_batch,
                        ..Bootstrap::at("capture-error", 0)
                    },
                    PreferenceWrites::new(0),
                    &mut transport,
                )
                .await
            });
            let wrapper_links = if error_code == ApplicationErrorCode::Conflict {
                2
            } else {
                SYSTEM_OPEN_BATCH_LIMIT
            };
            let first = if first_is_url && with_tail {
                let wrapper = (0..wrapper_links)
                    .map(|id| format!("https://example.test/{id}%0A"))
                    .collect::<String>();
                SystemOpenTarget::Link(format!("fluxdown://download?url={wrapper}"))
            } else if first_is_url {
                SystemOpenTarget::Link("https://example.test/0".to_owned())
            } else {
                SystemOpenTarget::Torrent("/tmp/uncertain.torrent".into())
            };
            let targets = std::iter::once(first).chain(
                with_tail.then(|| SystemOpenTarget::Torrent("/tmp/remaining.torrent".into())),
            );
            let captures = capture_calls(targets, !first_is_url || with_tail).expect("capture");
            let finished = submit_captures_detached(&client, captures);
            let first_method = if first_is_url {
                method::AGENT_CAPTURE_SUBMIT
            } else {
                method::AGENT_CAPTURE_SUBMIT_TORRENT_FILE
            };
            let first = request(&mut peer, first_method).await;
            if first_is_url {
                let expected = if with_tail {
                    (0..wrapper_links)
                        .map(|id| format!("https://example.test/{id}\n"))
                        .collect::<String>()
                } else {
                    "https://example.test/0".to_owned()
                };
                assert_eq!(
                    first["params"],
                    json!({"silent": true, "association": null, "contextUnknown": with_tail, "request": {"url": expected, "filename": ""}}),
                );
            } else {
                assert_eq!(first["params"]["path"], "/tmp/uncertain.torrent");
            }
            peer.send(Message::Text(
                json!({
                    "jsonrpc": "2.0", "id": first["id"],
                    "error": {
                        "code": -32000, "message": "capture failed",
                        "data": RpcErrorData::new(
                            error_code,
                            error_code == ApplicationErrorCode::Unavailable,
                        ),
                    },
                })
                .to_string()
                .into(),
            ))
            .await
            .expect("error reply");
            if !with_tail {
                let expected = if capture_batch {
                    CaptureSubmissionFailure::Single
                } else {
                    CaptureSubmissionFailure::SingleUnknown
                };
                assert_eq!(
                    finished.await.expect("capture receipt"),
                    Some(expected)
                );
                assert!(!client.submissions.subscribe().borrow().suspended());
                assert!(!interruptions.has_changed().expect("interruption receiver open"));
            } else {
                tokio::select! {
                    changed = interruptions.changed() => changed.expect("lost reply interrupts"),
                    unexpected = peer.next() => panic!("sent another request before resuming: {unexpected:?}"),
                }
                {
                    let notice = interruptions.borrow_and_update();
                    let notice = notice.as_ref().expect("interruption published");
                    assert_eq!(
                        notice.url.as_deref(),
                        (!first_is_url).then_some("/tmp/uncertain.torrent")
                    );
                }
                assert!(client.submissions.subscribe().borrow().suspended());
                assert_no_request(&mut peer).await;
                let resume = tokio::spawn(port.execute(DownloadsCommand::ResumeAll));
                let sent = request(&mut peer, method::DAEMON_TASK_RESUME_ALL).await;
                reply(&mut peer, &sent, json!({"ok": true})).await;
                assert!(resume.await.expect("resume").is_ok());
                let remaining = request(&mut peer, method::AGENT_CAPTURE_SUBMIT_TORRENT_FILE).await;
                assert_eq!(remaining["params"]["path"], "/tmp/remaining.torrent");
                reply(&mut peer, &remaining, json!({"taskId": "remaining"})).await;
                assert_eq!(
                    finished.await.expect("capture receipt"),
                    Some(CaptureSubmissionFailure::BatchUnknown { not_added: 0 })
                );
            }
            assert_no_request(&mut peer).await;
            connection.abort();
            assert!(connection.await.is_err_and(|error| error.is_cancelled()));
        })
        .await
        .expect("system-open error test deadline");
    });
}
