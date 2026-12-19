use super::*;

fn pinned(path: &Path) -> Dir {
    Dir::open_ambient_dir(path, cap_std::ambient_authority()).expect("open test directory")
}

fn review() -> Review {
    let (_sender, changes) = broadcast::channel(8);
    Review {
        report_id: "report".into(),
        task_id: Some("task".into()),
        status: Some(1),
        game_limit: 0,
        queues: queues::Scope::capture(&Default::default(), Some("task"), &[]),
        directory: "/download".into(),
        changes,
        ticket: Some(Pending {
            id: "ticket".into(),
            deadline: Instant::now() + Duration::from_secs(60),
            dir: pinned(&std::env::temp_dir()),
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
    let mut review = review();
    review.ticket.as_mut().expect("planned").deadline = Instant::now();
    assert!(review.start("ticket").is_err());
}

#[tokio::test(start_paused = true)]
async fn unused_plan_expires_without_rpc_and_never_closes_replacement_or_running_probe() {
    let session = Arc::new(Session::default());
    let issue = || {
        let mut state = session.state.lock().expect("session");
        session.issue(
            state.get_or_insert_with(review),
            pinned(&std::env::temp_dir()),
        )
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
    assert!(dir.dir_metadata().expect("still pinned").is_dir());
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
    let mut review = review();
    let agent = |event| ServiceEvent::Agent(AgentEvent::Daemon(event));
    assert!(!review.invalidated(&agent(DaemonEvent::TaskDeleted {
        task_id: "other".into()
    })));
    assert!(review.invalidated(&agent(DaemonEvent::TaskDeleted {
        task_id: "task".into()
    })));
    assert!(
        review.invalidated(&agent(DaemonEvent::Engine(WsServerMsg::TaskRouteChanged {
            task_id: "task".into(),
            route: "direct".into()
        })))
    );
    assert!(review.invalidated(&agent(DaemonEvent::ConfigChanged(Default::default()))));
    assert!(
        review.invalidated(&ServiceEvent::Agent(AgentEvent::DaemonConnectionChanged(
            false
        )))
    );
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
    let mut review = review();
    review.status = Some(3);
    let progress = |status, directory: &str| {
        ServiceEvent::Daemon(DaemonEvent::Engine(WsServerMsg::TaskProgress {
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
    assert!(!review.invalidated(&progress(3, "")));
    assert!(!review.invalidated(&progress(3, "/download")));
    assert!(review.invalidated(&progress(3, "/other")));
    assert!(review.invalidated(&progress(1, "")));
    let mode = |active, limit| {
        ServiceEvent::Agent(AgentEvent::GameModeChanged(
            fluxdown_protocol::GameModeStatusDto {
                active,
                effective_download_limit_bytes: limit,
                current_cpu_percent: Some(83),
                ..Default::default()
            },
        ))
    };
    assert!(!review.invalidated(&mode(false, 100)));
    assert!(review.invalidated(&mode(true, 100)));
    review.game_limit = 100;
    assert!(!review.invalidated(&mode(true, 100)));
    assert!(review.invalidated(&mode(false, 100)));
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

#[cfg(unix)]
#[test]
fn replacing_a_confirmed_symlink_refuses_the_probe() {
    use std::os::unix::fs::symlink;
    let root = std::env::temp_dir().join(format!("fluxdown-diag-test-{}", Uuid::new_v4()));
    let link = root.join("selected");
    let other = root.join("other");
    std::fs::create_dir_all(&other).expect("second directory");
    symlink(&root, &link).expect("select root");
    let dir = pinned(&link);
    std::fs::remove_file(&link).expect("unlink");
    symlink(&other, &link).expect("replace");
    let result = write_probe(&dir, &link, &CancellationToken::new());
    std::fs::remove_file(link).expect("cleanup link");
    std::fs::remove_dir(other).expect("empty other directory");
    std::fs::remove_dir(root).expect("empty original directory");
    assert_eq!(result.code, "directoryFailed");
}

#[test]
fn cancelled_write_probe_creates_nothing() {
    let directory = std::env::temp_dir().join(format!("fluxdown-diag-test-{}", Uuid::new_v4()));
    std::fs::create_dir(&directory).expect("test directory");
    let cancel = CancellationToken::new();
    cancel.cancel();
    write_probe(&pinned(&directory), &directory, &cancel);
    assert_eq!(
        std::fs::read_dir(&directory)
            .expect("read directory")
            .count(),
        0
    );
    std::fs::remove_dir(&directory).expect("cleanup");
}

#[test]
fn directory_probe_never_falls_back_to_parent_and_cleans_owned_file() {
    let directory = std::env::temp_dir().join(format!("fluxdown-diag-test-{}", Uuid::new_v4()));
    std::fs::create_dir(&directory).expect("test directory");
    let cancel = CancellationToken::new();
    assert_eq!(
        write_probe(&pinned(&directory), &directory.join("missing"), &cancel).code,
        "directoryFailed"
    );
    assert_eq!(
        write_probe(&pinned(&directory), &directory, &cancel).code,
        "directoryOk"
    );
    assert_eq!(
        std::fs::read_dir(&directory)
            .expect("read directory")
            .count(),
        0
    );
    std::fs::remove_dir(&directory).expect("cleanup");
}
