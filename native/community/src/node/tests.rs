//! 从引擎的查询到回执：真实节点对真实对端，只有控制面是假的。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::Ipv4Addr;

use fluxlink_path::native::Totals;
use fluxlink_proto::ticket::AuditTraceId;

use super::*;
use crate::testing::{Cloud, Fixture, GROUP, LIMIT, URL, node, node_with, policy, query, ticket};

fn offer(node: &Node, fixture: &Fixture, to: PeerId, serial: u8, at: SocketAddr) -> Offer {
    Offer {
        ticket: ticket(node.id(), to, fixture.binding, serial, 90),
        endpoints: vec![at],
        relayed: false,
        nat: Some(Nat::Open),
    }
}

/// 同一个对端的又一次撮合：与续签不同，控制面换一个编号。
fn offer_again(node: &Node, fixture: &Fixture, to: PeerId, serial: u8, at: SocketAddr) -> Offer {
    let mut offered = offer(node, fixture, to, serial, at);
    let mut payload = offered.ticket.payload;
    payload.audit_trace_id = AuditTraceId([serial; 16]);
    offered.ticket = SignedTicket::sign("issuer".into(), payload, &crate::testing::issuer());
    offered
}

/// 节点查到文件，并连上一个一直供数的对端。
async fn connected(fixture: &Fixture, cloud: &Cloud, node: &Node) -> Arc<dyn PeerFile> {
    let remote = crate::testing::host(7);
    let address = remote.endpoint.local_addr().unwrap();
    *cloud.binding.lock().unwrap() = Some(fixture.binding);
    let offered = offer(node, fixture, remote.id, 7, address);
    cloud.offers.lock().unwrap().push(offered);
    let seed = Arc::clone(&fixture.seed);
    tokio::spawn(async move {
        let session = remote.endpoint.accept().await.unwrap();
        let exchange = fluxlink_xfer::swarm::Exchange::new(&session).unwrap();
        while session.ticket().is_ok() {
            if exchange.serve(Arc::clone(&seed)).await.is_err() {
                tokio::task::yield_now().await;
            }
        }
    });
    let file = node.source().open(query(fixture, URL)).await.unwrap();
    tokio::time::timeout(LIMIT, async {
        while file.lanes() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("a peer joins");
    file
}

#[tokio::test]
async fn a_query_becomes_verified_data_and_one_receipt() {
    let fixture = Fixture::new(5);
    let cloud = Arc::new(Cloud::default());
    let node = node(&fixture, &cloud, 60);
    let file = connected(&fixture, &cloud, &node).await;
    let block = file.read(GROUP, 2 * GROUP).await.unwrap();
    let start = usize::try_from(GROUP).unwrap();
    assert_eq!(block.data()[..], fixture.data[start..3 * start]);
    block.written();
    assert!(
        file.verify(&fixture.dir.path().join("source"), 2 * GROUP)
            .await
            .unwrap()
    );
    drop(file);

    let receipts = cloud.receipts(1).await;
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].verified_bytes, 2 * GROUP);
    assert_eq!(receipts[0].terminal_code, None);

    let (outcome, connection) = cloud.reported().await;
    assert_eq!(
        outcome.root,
        Some(fixture.binding.content_id.blake3_root_hash)
    );
    assert_eq!(outcome.peer_bytes, 2 * GROUP);
    assert_eq!(connection.result, Ok(Route::Lan));
    assert_eq!(connection.closed, Some(crate::Closed::Released));
    assert_eq!(connection.peer_nat, Some(Nat::Open));
}

#[tokio::test]
async fn a_file_that_differs_from_the_record_is_reported_once_and_not_used_again() {
    let fixture = Fixture::new(5);
    let cloud = Arc::new(Cloud::default());
    let node = node(&fixture, &cloud, 60);
    let file = connected(&fixture, &cloud, &node).await;
    file.read(GROUP, GROUP).await.unwrap().written();
    let other = fixture.dir.path().join("other");
    let mut data = fixture.data.clone();
    data[0] ^= 1;
    std::fs::write(&other, data).unwrap();
    assert!(!file.verify(&other, GROUP).await.unwrap());
    drop(file);
    let (outcome, _) = cloud.reported().await;
    assert_eq!((outcome.root, outcome.peer_bytes), (None, GROUP));
    assert!(node.source().open(query(&fixture, URL)).await.is_none());
    assert_eq!(cloud.outcomes.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn tickets_that_lead_nowhere_are_accounted_for() {
    let fixture = Fixture::new(2);
    let cloud = Arc::new(Cloud::default());
    let node = node(&fixture, &cloud, 60);
    let gone = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let (dead, relayed) = (crate::testing::host(8).id, crate::testing::host(9).id);
    let address = gone.local_addr().unwrap();
    *cloud.binding.lock().unwrap() = Some(fixture.binding);
    cloud.offers.lock().unwrap().extend([
        offer(&node, &fixture, dead, 8, address),
        Offer {
            relayed: true,
            ..offer(&node, &fixture, relayed, 9, address)
        },
    ]);
    let file = node.source().open(query(&fixture, URL)).await.unwrap();
    let mut receipts = tokio::time::timeout(Duration::from_secs(40), cloud.receipts(2)).await;
    if receipts.is_err() {
        receipts = Ok(cloud.receipts.lock().unwrap().clone());
    }
    let codes: Vec<_> = receipts
        .unwrap()
        .into_iter()
        .map(|receipt| (receipt.remote_peer, receipt.terminal_code.unwrap()))
        .collect();
    assert!(codes.contains(&(relayed, "OK_UNUSED".into())), "{codes:?}");
    assert!(
        codes.contains(&(dead, "ERR_UNREACHABLE".into())),
        "{codes:?}"
    );
    assert_eq!(file.lanes(), 0);
    let failed = tokio::time::timeout(LIMIT, async {
        while cloud.connections.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    failed.await.expect("the failed connection is reported");
    let connections = cloud.connections.lock().unwrap().clone();
    assert_eq!(connections.len(), 1, "没有去连的不算");
    assert!(connections[0].result.is_err() && connections[0].closed.is_none());
}

/// 应答一个会话，直到 `leave`。
async fn serve_until(
    remote: &crate::testing::Host,
    fixture: &Fixture,
    leave: impl Future<Output = ()>,
) {
    let served = async {
        let session = remote.endpoint.accept().await.unwrap();
        let exchange = fluxlink_xfer::swarm::Exchange::new(&session).unwrap();
        let serving = async {
            while session.ticket().is_ok() {
                if exchange.serve(Arc::clone(&fixture.seed)).await.is_err() {
                    tokio::task::yield_now().await;
                }
            }
        };
        tokio::select! {
            () = serving => {}
            () = leave => {}
        }
    };
    let served = tokio::time::timeout(Duration::from_secs(60), served).await;
    assert!(served.is_ok(), "the peer is not connected");
}

async fn lanes(file: &Arc<dyn PeerFile>, count: usize) {
    tokio::time::timeout(Duration::from_secs(60), async {
        while file.lanes() != count {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("lanes");
}

#[tokio::test]
async fn the_only_peer_is_connected_again_after_it_left() {
    let fixture = Fixture::new(5);
    let cloud = Arc::new(Cloud::default());
    let node = node(&fixture, &cloud, 60);
    let remote = crate::testing::host(8);
    let address = remote.endpoint.local_addr().unwrap();
    *cloud.binding.lock().unwrap() = Some(fixture.binding);
    let first = offer(&node, &fixture, remote.id, 8, address);
    cloud.offers.lock().unwrap().push(first);
    let file = node.source().open(query(&fixture, URL)).await.unwrap();
    let using = async {
        lanes(&file, 1).await;
        file.read(0, GROUP).await.unwrap().written();
        let second = offer_again(&node, &fixture, remote.id, 18, address);
        cloud.offers.lock().unwrap().push(second);
        tokio::time::sleep(Duration::from_millis(1500)).await;
    };
    serve_until(&remote, &fixture, using).await;
    lanes(&file, 0).await;
    let using = async {
        lanes(&file, 1).await;
        file.read(GROUP, GROUP).await.unwrap().written();
    };
    serve_until(&remote, &fixture, using).await;
}

#[tokio::test]
async fn a_peer_that_could_not_be_reached_is_tried_again() {
    let fixture = Fixture::new(5);
    let cloud = Arc::new(Cloud::default());
    let node = node(&fixture, &cloud, 60);
    let remote = crate::testing::host(8);
    let gone = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    *cloud.binding.lock().unwrap() = Some(fixture.binding);
    let nowhere = offer(&node, &fixture, remote.id, 8, gone.local_addr().unwrap());
    cloud.offers.lock().unwrap().push(nowhere);
    let file = node.source().open(query(&fixture, URL)).await.unwrap();
    let failed = async {
        while cloud.connections.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(40), failed)
        .await
        .expect("the first attempt fails");
    assert!(cloud.connections.lock().unwrap()[0].result.is_err());
    let address = remote.endpoint.local_addr().unwrap();
    let again = offer_again(&node, &fixture, remote.id, 18, address);
    cloud.offers.lock().unwrap().push(again);
    let using = async {
        lanes(&file, 1).await;
        file.read(0, GROUP).await.unwrap().written();
    };
    serve_until(&remote, &fixture, using).await;
}

#[tokio::test]
async fn tickets_for_another_file_get_one_receipt() {
    let fixture = Fixture::new(2);
    let cloud = Arc::new(Cloud::default());
    let node = node(&fixture, &cloud, 60);
    let remote = crate::testing::host(8);
    let mut other = fixture.binding;
    other.mapping_id = [9; 16];
    *cloud.binding.lock().unwrap() = Some(fixture.binding);
    cloud.offers.lock().unwrap().push(Offer {
        ticket: ticket(node.id(), remote.id, other, 8, 90),
        endpoints: vec![remote.endpoint.local_addr().unwrap()],
        relayed: false,
        nat: None,
    });
    let _file = node.source().open(query(&fixture, URL)).await.unwrap();
    let receipts = cloud.receipts(1).await;
    assert_eq!(receipts[0].terminal_code.as_deref(), Some("OK_UNUSED"));
}

#[tokio::test]
async fn a_download_that_ends_during_matching_still_answers_for_its_tickets() {
    let fixture = Fixture::new(2);
    let cloud = Arc::new(Cloud {
        delay: Duration::from_millis(200),
        ..Cloud::default()
    });
    let node = node(&fixture, &cloud, 60);
    let remote = crate::testing::host(8);
    let address = remote.endpoint.local_addr().unwrap();
    *cloud.binding.lock().unwrap() = Some(fixture.binding);
    let offered = offer(&node, &fixture, remote.id, 8, address);
    cloud.offers.lock().unwrap().push(offered);
    let file = node.source().open(query(&fixture, URL)).await.unwrap();
    cloud.matching.notified().await;
    drop(file);
    let receipts = cloud.receipts(1).await;
    assert_eq!(receipts[0].terminal_code.as_deref(), Some("OK_UNUSED"));
}

#[tokio::test]
async fn shutdown_ends_sessions_in_use_and_delivers_their_receipts() {
    let fixture = Fixture::new(5);
    let cloud = Arc::new(Cloud::default());
    let node = node(&fixture, &cloud, 60);
    let file = connected(&fixture, &cloud, &node).await;
    let block = file.read(0, GROUP).await.unwrap();
    block.written();
    // 引擎还没有放开文件。
    node.shutdown(LIMIT).await;
    let receipts = cloud.receipts.lock().unwrap().clone();
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].verified_bytes, GROUP);
    assert!(file.read(GROUP, GROUP).await.is_err());
}

#[test]
fn both_families_together_stay_within_the_punch_budget() {
    let addresses = |text: &str, count: u16| -> Vec<_> {
        let ip: IpAddr = text.parse().unwrap();
        (1..=count)
            .map(|port| candidate((ip, port).into()))
            .collect()
    };
    for (v6, v4, budget, expected) in [
        (8, 8, 64, (8, 8)),
        (8, 8, 6, (3, 3)),
        (8, 1, 6, (5, 1)),
        (1, 8, 6, (1, 5)),
        (2, 2, 1, (1, 0)),
        (0, 2, 1, (0, 1)),
        (2, 2, 0, (0, 0)),
    ] {
        let mut v6 = addresses("2606:4700::1", v6);
        let mut v4 = addresses("1.1.1.1", v4);
        share_budget(&mut v6, &mut v4, budget);
        assert_eq!((v6.len(), v4.len()), expected, "{budget}");
    }
}

#[tokio::test]
async fn private_or_mismatched_files_are_not_used() {
    let fixture = Fixture::new(2);
    let cloud = Arc::new(Cloud::default());
    let node = node(&fixture, &cloud, 60);
    let source = node.source();
    *cloud.binding.lock().unwrap() = Some(fixture.binding);
    let private = query(&fixture, "https://example.com/a.iso?token=1");
    assert!(source.open(private).await.is_none());
    assert!(cloud.lookups.lock().unwrap().is_empty(), "nothing was sent");
    let other = PeerQuery {
        total_bytes: 1,
        ..query(&fixture, URL)
    };
    assert!(source.open(other).await.is_none());
    assert_eq!(*cloud.lookups.lock().unwrap(), [URL]);
}

#[tokio::test]
async fn a_restart_answers_for_tickets_that_were_in_use() {
    let fixture = Fixture::new(2);
    let dir = fixture.dir.path().join("60");
    std::fs::create_dir_all(&dir).unwrap();
    let key = SigningKey::from_bytes(&[60; 32]);
    let local = PeerId(key.verifying_key().to_bytes());
    let owed = ticket(local, PeerId([1; 32]), fixture.binding, 3, 90);
    // 进程在传输途中消失：没有签回执，只有最后一次存盘的字节数。
    let before = Arc::new(Ledger::open(&dir, key).unwrap());
    let claim = before.owe(owed, true).unwrap();
    claim.note(Totals {
        verified_bytes: 77,
        sent_bytes: 0,
        duration_ms: 9,
    });
    before.save().await.unwrap();
    let _crashed = std::mem::ManuallyDrop::new(claim);

    let cloud = Arc::new(Cloud::default());
    let node = node(&fixture, &cloud, 60);
    let receipts = cloud.receipts(1).await;
    assert_eq!(receipts[0].verified_bytes, 77);
    assert_eq!(receipts[0].terminal_code.as_deref(), Some("ERR_RECOVERED"));
    drop(node);
}

#[test]
fn the_node_key_is_stable_and_private() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(load_or_create_key(dir.path(), || [1; 32]).unwrap(), [1; 32]);
    assert_eq!(load_or_create_key(dir.path(), || [2; 32]).unwrap(), [1; 32]);
    let path = dir.path().join("node.key");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    std::fs::write(&path, [0; 5]).unwrap();
    assert!(load_or_create_key(dir.path(), || [3; 32]).is_err());
}

#[tokio::test]
async fn a_file_that_contradicts_the_origin_is_not_offered_again_after_a_restart() {
    let fixture = Fixture::new(5);
    let cloud = Arc::new(Cloud::default());
    let first = node(&fixture, &cloud, 60);
    let file = connected(&fixture, &cloud, &first).await;
    let other = fixture.dir.path().join("other");
    std::fs::write(&other, vec![0; fixture.data.len()]).unwrap();
    assert!(!file.verify(&other, GROUP).await.unwrap());
    let again = first.source().open(query(&fixture, URL)).await;
    assert!(again.is_none());
    drop(file);
    first.shutdown(LIMIT).await;
    let second = node(&fixture, &cloud, 60);
    assert!(second.source().open(query(&fixture, URL)).await.is_none());
}

#[tokio::test]
async fn a_result_is_kept_when_the_node_reopens_during_the_download() {
    let fixture = Fixture::new(5);
    let cloud = Arc::new(Cloud::default());
    let books = Arc::new(Books::open(&fixture.dir.path().join("60")).unwrap());
    let first = node_with(&fixture, &cloud, 60, Arc::clone(&books));
    let file = connected(&fixture, &cloud, &first).await;
    first.shutdown(LIMIT).await;
    drop(first);
    let second = node_with(&fixture, &cloud, 60, books);
    let other = fixture.dir.path().join("other");
    std::fs::write(&other, vec![0; fixture.data.len()]).unwrap();
    assert!(!file.verify(&other, GROUP).await.unwrap());
    let (outcome, _) = cloud.reported().await;
    assert_eq!((outcome.root, outcome.peer_bytes), (None, GROUP));
    assert_eq!(outcome.mapping, fixture.binding.mapping_id);
    assert!(second.source().open(query(&fixture, URL)).await.is_none());
    second.shutdown(LIMIT).await;
    assert!(!fixture.dir.path().join("60/reports.json").exists());
}

#[tokio::test]
async fn a_file_of_the_closed_node_learns_of_a_later_revocation() {
    let fixture = Fixture::new(5);
    let cloud = Arc::new(Cloud::default());
    let books = Arc::new(Books::open(&fixture.dir.path().join("60")).unwrap());
    let first = node_with(&fixture, &cloud, 60, Arc::clone(&books));
    let file = connected(&fixture, &cloud, &first).await;
    first.shutdown(LIMIT).await;
    drop(first);
    assert!(file.is_closed());
    let source = fixture.dir.path().join("source");
    let second = node_with(&fixture, &cloud, 60, books);
    let revoked = policy(2, Some(fixture.binding.content_id));
    second.apply_policy(revoked).unwrap();
    assert!(!file.verify(&source, GROUP).await.unwrap());
}

#[tokio::test]
async fn debts_that_nobody_accepts_any_more_do_not_count() {
    let fixture = Fixture::new(2);
    let week = i64::try_from(crate::ledger::KEEP.as_secs()).unwrap();
    for (name, secs, counts) in [("fresh", 90, true), ("old", -week - 60, false)] {
        let dir = fixture.dir.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let ledger = Arc::new(Ledger::open(&dir, SigningKey::from_bytes(&[60; 32])).unwrap());
        let owed = ticket(PeerId([2; 32]), PeerId([1; 32]), fixture.binding, 3, secs);
        let claim = std::mem::ManuallyDrop::new(ledger.owe(owed, true));
        assert!(claim.is_some());
        ledger.save().await.unwrap();
        assert_eq!(Ledger::has_debts(&dir), counts, "{name}");
    }
}

#[test]
fn an_unused_key_is_removed_after_the_receipt_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    assert_eq!(retire(dir).unwrap(), None);
    let age = |name: &str, days: u64| {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(name))
            .unwrap();
        let at = SystemTime::now() - Duration::from_secs(days * 24 * 3600);
        file.set_modified(at).unwrap();
    };
    load_or_create_key(dir, || [1; 32]).unwrap();
    assert!(retire(dir).unwrap().is_some());

    // 私钥早已建立，但最近还存过票据。
    age(KEY, 30);
    age(ledger::FILE, 6);
    assert!(retire(dir).unwrap().is_some());
    assert_eq!(load_or_create_key(dir, || [2; 32]).unwrap(), [1; 32]);

    age(ledger::FILE, 8);
    assert_eq!(retire(dir).unwrap(), None);
    assert!(!dir.join(ledger::FILE).exists());
    assert_eq!(load_or_create_key(dir, || [2; 32]).unwrap(), [2; 32]);
}

#[test]
fn an_account_unused_for_a_month_leaves_nothing_behind() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("u1");
    std::fs::create_dir(&dir).unwrap();
    let list = dir.join("shared.json");
    std::fs::write(&list, "[]").unwrap();
    let age = |path: &Path, days: u64| {
        let at = SystemTime::now() - Duration::from_secs(days * 24 * 3600);
        std::fs::File::open(path).unwrap().set_modified(at).unwrap();
    };
    age(&list, 29);
    age(&dir, 31);
    expire(&dir).unwrap();
    assert!(dir.exists());
    age(&list, 31);
    age(&dir, 31);
    expire(&dir).unwrap();
    assert!(!dir.exists());
}
