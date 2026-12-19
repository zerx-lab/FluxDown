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
        directory: "/download".into(),
        changes,
        ticket: Some((
            "ticket".into(),
            Instant::now(),
            pinned(&std::env::temp_dir()),
        )),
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
    review.ticket.as_mut().expect("planned").1 = Instant::now() - Duration::from_secs(61);
    assert!(review.start("ticket").is_err());
}

#[test]
fn changes_are_scoped_and_never_ignore_configuration_or_route_changes() {
    let review = review();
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
