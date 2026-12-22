use super::*;

#[test]
fn directory_open_failure_exposes_only_the_controlled_reason() {
    let unavailable = RpcErrorData::new(ApplicationErrorCode::Unavailable, false)
        .with_reason(ErrorReason::SaveDirUnavailable);
    let mut error = unavailable.clone();
    error.field = Some("/private/downloads".into());
    assert_eq!(directory_open_error(error), unavailable);
    let conflict = RpcErrorData::new(ApplicationErrorCode::Conflict, false);
    assert_eq!(
        directory_open_error(
            conflict
                .clone()
                .with_reason(ErrorReason::SaveDirUnavailable)
        ),
        conflict
    );
    assert_eq!(directory_open_error(stale()), stale());
}

fn pinned() -> Dir {
    Dir {
        key: Uuid::new_v4().to_string(),
        daemon: std::sync::Weak::new(),
    }
}

fn scope() -> ReviewScope {
    ReviewScope {
        task_id: Some("task".into()),
        selection_ids: Vec::new(),
        status: Some(1),
        game_limit: 0,
        download_policy_epoch: 0,
        queues: queues::Scope::capture(&Default::default(), Some("task"), &[]),
        directory: "/download".into(),
        retired: CancellationToken::new(),
        reauthorize: Notify::new(),
    }
}

pub(super) fn review() -> Review {
    Review {
        report_id: "report".into(),
        scope: Arc::new(scope()),
        ticket: Some(Pending {
            id: "ticket".into(),
            deadline: Instant::now() + TICKET_TTL,
            wall_deadline: SystemTime::now() + TICKET_TTL,
            dir: pinned(),
            _stop_timer: CancellationToken::new().drop_guard(),
        }),
        running: None,
    }
}

#[test]
fn confirmation_is_single_use_bound_and_cancellable() {
    let mut initial = review();
    assert!(initial.start("wrong").is_err());
    let (_dir, cancel) = initial.start("ticket").expect("confirmed");
    assert!(initial.start("ticket").is_err());
    drop(initial);
    assert!(cancel.is_cancelled());
    let mut suspended = review();
    suspended.ticket.as_mut().expect("planned").wall_deadline = SystemTime::now();
    assert!(suspended.start("ticket").is_err());
    assert!(suspended.ticket.is_none());
    let mut review = review();
    review.ticket.as_mut().expect("planned").deadline = Instant::now();
    assert!(review.start("ticket").is_err());
}

#[tokio::test(start_paused = true)]
async fn unused_plan_expires_without_rpc_and_never_closes_replacement_or_running_probe() {
    let session = Arc::new(Session::default());
    let issue = || {
        let mut state = session.state.lock().expect("session");
        session.issue(state.get_or_insert_with(review), pinned())
    };
    let advance = |seconds| async move {
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(seconds)).await;
        tokio::task::yield_now().await;
    };
    issue();
    advance(59).await;
    let replacement = issue();
    advance(2).await;
    let (dir, cancel) = session
        .state
        .lock()
        .expect("state")
        .as_mut()
        .expect("review")
        .start(&replacement)
        .expect("new ticket survives");
    advance(60).await;
    assert!(!cancel.is_cancelled());
    assert!(!dir.key.is_empty());
    session.state.lock().expect("state").take();
    issue();
    advance(61).await;
    assert!(
        session
            .state
            .lock()
            .expect("state")
            .as_ref()
            .expect("review")
            .ticket
            .is_none()
    );
}

#[test]
fn changes_are_scoped_and_never_ignore_configuration_or_route_changes() {
    let scope = scope();
    let snapshot = AgentSnapshot::default();
    let invalidates = |event| scope.invalidated(&snapshot, &AgentEvent::Daemon(event));
    assert!(!invalidates(DaemonEvent::TaskDeleted {
        task_id: "other".into()
    }));
    assert!(invalidates(DaemonEvent::TaskDeleted {
        task_id: "task".into()
    }));
    assert!(invalidates(DaemonEvent::Engine(
        WsServerMsg::TaskRouteChanged {
            task_id: "task".into(),
            route: "direct".into()
        }
    )));
    assert!(invalidates(DaemonEvent::ConfigChanged(Default::default())));
    assert!(scope.invalidated(&snapshot, &AgentEvent::DaemonConnectionChanged(false)));
}

#[test]
fn selection_resolution_only_retires_the_review_owning_the_request() {
    use fluxdown_protocol::daemon::{SelectionKind, SelectionOutcome, SelectionRequestDto};

    let mut initial = AgentSnapshot {
        daemon_connected: true,
        ..Default::default()
    };
    for id in ["a", "b"] {
        initial.daemon.tasks.push(
            serde_json::from_value(serde_json::json!({
                "taskId": id, "url": "https://example.test/file", "fileName": id,
                "saveDir": "/download", "createdAt": "1", "status": 0,
                "downloadedBytes": 0, "totalBytes": -1
            }))
            .expect("pending task"),
        );
    }
    for (task, request) in [("a", "a1"), ("b", "b1"), ("a", "a2")] {
        initial.daemon.pending_selections.push(SelectionRequestDto {
            task_id: task.into(),
            request_id: request.into(),
            kind: SelectionKind::Hls { options: vec![] },
            default_choice: SelectionOutcome::Cancelled,
            deadline_unix_ms: i64::MAX,
        });
    }
    let hub = AgentEventHub::new(initial);
    let (mut a, _) = snapshot(&hub, Some("a".into()), None);
    a.ticket = review().ticket.take();
    let (b, _) = snapshot(&hub, Some("b".into()), None);
    let resolve = |id: &str| {
        hub.publish(AgentEvent::Daemon(DaemonEvent::SelectionResolved {
            request_id: id.into(),
        }));
    };
    resolve("b1");
    assert!(b.scope.retired.is_cancelled());
    assert!(!a.scope.retired.is_cancelled());
    resolve("a2");
    assert!(a.start("ticket").is_err());
    let (fresh, _) = snapshot(&hub, Some("a".into()), None);
    resolve("a2");
    assert!(!fresh.scope.retired.is_cancelled());
    resolve("a1");
    assert!(fresh.scope.retired.is_cancelled());
}

#[test]
fn remote_throttle_round_trip_retires_confirmations_and_running_probes() {
    let mut initial = AgentSnapshot {
        daemon_connected: true,
        ..Default::default()
    };
    initial.daemon.runtime_stats.download_policy_epoch = 7;
    let hub = AgentEventHub::new(initial);
    let (mut pending, _) = snapshot(&hub, None, None);
    pending.ticket = review().ticket.take();
    let (mut running, _) = snapshot(&hub, None, None);
    running.ticket = review().ticket.take();
    let (_dir, cancel) = running.start("ticket").expect("active probe");
    let publish = |epoch| {
        hub.publish(AgentEvent::Daemon(DaemonEvent::RuntimeStatsChanged(
            fluxdown_protocol::DaemonRuntimeStatsDto {
                download_policy_epoch: epoch,
                total_download_bps: 512,
                ..Default::default()
            },
        )));
    };
    publish(7);
    assert!(!pending.scope.retired.is_cancelled() && !cancel.is_cancelled());
    publish(8);
    let (limited, _) = snapshot(&hub, None, None);
    publish(9);
    assert!(limited.scope.retired.is_cancelled());
    assert!(pending.start("ticket").is_err());
    assert!(cancel.is_cancelled());
    let (fresh, _) = snapshot(&hub, None, None);
    publish(9);
    assert!(!fresh.scope.retired.is_cancelled());
}

#[test]
fn report_does_not_retain_frames_and_directory_round_trip_retires_confirmation() {
    let mut initial = AgentSnapshot {
        daemon_connected: true,
        ..Default::default()
    };
    initial.daemon.runtime_stats.save_dir = "/download".into();
    let hub = AgentEventHub::new(initial);
    let (mut report, _) = snapshot(&hub, None, None);
    report.ticket = review().ticket.take();
    let stats = |directory: &str| {
        AgentEvent::Daemon(DaemonEvent::RuntimeStatsChanged(
            fluxdown_protocol::DaemonRuntimeStatsDto {
                save_dir: directory.into(),
                ..Default::default()
            },
        ))
    };
    let frame = hub.publish(stats("/download"));
    let weak = Arc::downgrade(&frame);
    drop(frame);
    assert!(weak.upgrade().is_none());
    assert!(!report.scope.retired.is_cancelled());
    hub.publish(stats("/other"));
    hub.publish(stats("/download"));
    assert!(report.start("ticket").is_err());
    let (mut fresh, _) = snapshot(&hub, None, None);
    fresh.ticket = review().ticket.take();
    let (_dir, cancel) = fresh.start("ticket").expect("fresh confirmation");
    hub.publish(stats("/download"));
    assert!(!cancel.is_cancelled());
    hub.publish(stats("/other"));
    hub.publish(stats("/download"));
    assert!(cancel.is_cancelled());
}

#[tokio::test(start_paused = true)]
async fn blocked_directory_releases_lane_on_cancel_or_timeout() {
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let result = await_probe(&cancel, async move {
        trigger.cancel();
        std::future::pending().await
    })
    .await;
    assert_eq!(
        result.expect_err("cancelled").code,
        ApplicationErrorCode::Cancelled
    );
    let cancel = CancellationToken::new();
    let result = await_probe(&cancel, std::future::pending()).await;
    assert_eq!(
        result.expect_err("deadline").code,
        ApplicationErrorCode::Timeout
    );
    assert!(cancel.is_cancelled());
}

#[test]
fn seeding_heartbeat_and_cpu_samples_preserve_confirmation() {
    let mut review = scope();
    let snapshot = AgentSnapshot::default();
    review.status = Some(3);
    let progress = |status, directory: &str| {
        AgentEvent::Daemon(DaemonEvent::Engine(WsServerMsg::TaskProgress {
            task_id: "task".into(),
            status,
            save_dir: directory.into(),
            downloaded_bytes: 100,
            total_bytes: 100,
            speed: 0,
            upload_speed: 1,
            file_name: String::new(),
            url: String::new(),
            error_message: String::new(),
            uploaded_bytes: 1,
            seeding_status: 1,
            seeding_message: String::new(),
            seeding_time_secs: 2,
        }))
    };
    assert!(!review.invalidated(&snapshot, &progress(3, "")));
    assert!(!review.invalidated(&snapshot, &progress(3, "/download")));
    assert!(review.invalidated(&snapshot, &progress(3, "/other")));
    assert!(review.invalidated(&snapshot, &progress(1, "")));
    let mode = |active, limit| {
        AgentEvent::GameModeChanged(fluxdown_protocol::GameModeStatusDto {
            active,
            effective_download_limit_bytes: limit,
            current_cpu_percent: Some(83),
            ..Default::default()
        })
    };
    assert!(!review.invalidated(&snapshot, &mode(false, 100)));
    assert!(review.invalidated(&snapshot, &mode(true, 100)));
    review.game_limit = 100;
    assert!(!review.invalidated(&snapshot, &mode(true, 100)));
    assert!(review.invalidated(&snapshot, &mode(false, 100)));
}

#[test]
fn incomplete_tables_and_disconnection_do_not_resolve_a_target() {
    let mut snapshot = AgentSnapshot::default();
    snapshot.daemon.runtime_stats.save_dir = "/download".into();
    assert_eq!(target(&snapshot, None), ("", None));
    snapshot.daemon_connected = true;
    assert_eq!(target(&snapshot, None), ("/download", None));
    snapshot.daemon.task_total = Some(5000);
    assert_eq!(target(&snapshot, Some("task")), ("", None));
}
