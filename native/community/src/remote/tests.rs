//! 从真实会话读取：对齐、取消、对端离开或冻结、续签与吊销。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use fluxlink_xfer::merkle::compute_outboard;

use super::*;
use crate::testing::{Fixture, GROUP, LIMIT, host, policy, ticket, wait_lanes};

#[tokio::test]
async fn reads_match_the_file_and_only_written_blocks_reach_the_receipt() {
    let fixture = Fixture::new(5);
    let file = fixture.file();
    let (session, _remote, _serving) = fixture.peer(7, 90).await;
    fixture.join(&file, session);
    wait_lanes(&file, 1).await;

    let head = file.read(0, 2 * GROUP).await.unwrap();
    assert_eq!(head.data()[..], fixture.data[..head.data().len()]);
    let tail = file.read(5 * GROUP, 37).await.unwrap();
    assert_eq!(tail.data()[..], fixture.data[fixture.data.len() - 37..]);
    // 引擎写盘失败的块不得算作收到。
    drop(head);
    tail.written();
    // 文件还没有核对就不再使用：暂停或取消。
    drop(file);

    let receipt = fixture.receipt().await;
    assert_eq!(receipt.verified_bytes, 37);
    assert_eq!(receipt.terminal_code.as_deref(), Some("ERR_ABORTED"));
}

#[tokio::test]
async fn misaligned_or_oversized_ranges_are_refused_without_losing_the_peer() {
    let fixture = Fixture::new(300);
    let file = fixture.file();
    let (session, _remote, _serving) = fixture.peer(7, 90).await;
    fixture.join(&file, session);
    wait_lanes(&file, 1).await;
    let total = fixture.binding.content_id.total_bytes;
    for (start, len) in [
        (1, GROUP),
        (0, GROUP + 1),
        (0, 0),
        (total - 37, 38),
        (u64::MAX, 2),
        (0, 257 * GROUP),
    ] {
        assert!(file.read(start, len).await.is_err(), "{start}+{len}");
    }
    assert_eq!(file.lanes(), 1);
    assert!(file.read(0, 64 * GROUP).await.is_ok());
}

#[tokio::test]
async fn a_cancelled_read_leaves_the_peer_usable() {
    let fixture = Fixture::new(300);
    let file = fixture.file();
    let (session, _remote, _serving) = fixture.peer(7, 90).await;
    fixture.join(&file, session);
    wait_lanes(&file, 1).await;
    // 只推进一次便丢弃。
    tokio::select! {
        biased;
        _ = file.read(0, 256 * GROUP) => panic!("finished at once"),
        () = tokio::task::yield_now() => {}
    }
    let block = tokio::time::timeout(LIMIT, async {
        loop {
            match file.read(GROUP, GROUP).await {
                Ok(block) => return block,
                Err(_) => tokio::time::sleep(Duration::from_millis(5)).await,
            }
        }
    })
    .await
    .unwrap();
    let group = usize::try_from(GROUP).unwrap();
    assert_eq!(block.data()[..], fixture.data[group..2 * group]);
}

#[tokio::test]
async fn a_peer_that_leaves_gives_up_its_lane_and_the_other_continues() {
    let fixture = Fixture::new(4);
    let file = fixture.file();
    let (first, first_host, first_serving) = fixture.peer(7, 90).await;
    let (second, _second_host, _second_serving) = fixture.peer(8, 90).await;
    fixture.join(&file, first);
    fixture.join(&file, second);
    wait_lanes(&file, 2).await;
    first_serving.abort();
    wait_lanes(&file, 1).await;
    drop(first_host);
    assert!(file.read(0, GROUP).await.is_ok());
}

#[tokio::test]
async fn a_peer_that_goes_silent_is_given_up_long_before_the_stream_deadline() {
    let fixture = Fixture::new(4);
    let file = fixture.file();
    let (hello, greeted) = std::sync::mpsc::channel();
    // 对端在自己的线程上接受会话，然后整个冻结：不应答，也不关闭。
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let remote = host(7);
            hello
                .send((remote.id, remote.endpoint.local_addr().unwrap()))
                .unwrap();
            let _session = remote.endpoint.accept().await.unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
            std::thread::sleep(Duration::from_secs(60));
        });
    });
    let (id, address) = greeted.recv().unwrap();
    let ticket = ticket(fixture.local.id, id, fixture.binding, 7, 90);
    let session = fixture.local.endpoint.connect(address, id, ticket);
    fixture.join(&file, session.await.unwrap());
    wait_lanes(&file, 1).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let started = tokio::time::Instant::now();
    assert!(file.read(0, GROUP).await.is_err());
    assert!(started.elapsed() < Duration::from_secs(12));
    assert_eq!(file.lanes(), 0);
}

#[tokio::test]
async fn a_session_outlives_its_first_ticket_when_renewed() {
    let fixture = Fixture::new(2);
    let file = fixture.file();
    // 剩余时间少于提前量，立即续签；旧票据 3 秒后到期。
    let (session, remote, _serving) = fixture.peer(7, 3).await;
    let fresh = ticket(fixture.local.id, remote.id, fixture.binding, 70, 90);
    fixture.control.renewals.lock().unwrap().push(fresh);
    fixture.join(&file, session);
    wait_lanes(&file, 1).await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(file.read(0, GROUP).await.is_ok());
}

#[tokio::test]
async fn revoked_content_ends_the_session_and_fails_verification() {
    let fixture = Fixture::new(2);
    let file = fixture.file();
    let (session, _remote, _serving) = fixture.peer(7, 90).await;
    fixture.join(&file, session);
    wait_lanes(&file, 1).await;
    let source = fixture.dir.path().join("source");
    assert!(file.verify(&source, GROUP).await.unwrap());
    assert!(file.verify(&source, GROUP).await.unwrap());
    let received = crate::received(fixture.dir.path()).unwrap();
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].file_name, "a.iso");
    let mapping = crate::cloud::hex(&fixture.binding.mapping_id);
    assert_eq!(received[0].mapping_id, mapping);
    let revocation = policy(2, Some(fixture.binding.content_id));
    fixture.local.guard.apply(revocation).unwrap();
    assert!(!file.verify(&source, GROUP).await.unwrap());
    wait_lanes(&file, 0).await;
}

#[tokio::test]
async fn a_policy_outage_does_not_discard_verified_data() {
    let fixture = Fixture::new(2);
    let file = fixture.file();
    // 缺了一版：本机不再有有效的策略，但没有任何吊销。
    assert!(fixture.local.guard.apply(policy(3, None)).is_err());
    let source = fixture.dir.path().join("source");
    assert!(file.verify(&source, GROUP).await.unwrap());
}

#[test]
fn whole_file_check_finds_any_difference_with_either_index() {
    let dir = tempfile::tempdir().unwrap();
    let scratch = dir.path().join("scratch");
    let path = dir.path().join("file");
    let mut data = vec![7_u8; 100_000];
    let (content, _) = compute_outboard(&data).unwrap();
    for limit in [MAX_MEMORY_INDEX, 0] {
        std::fs::write(&path, &data).unwrap();
        assert!(matches_root(&path, content, &scratch, limit).unwrap());
        data[60_000] ^= 1;
        std::fs::write(&path, &data).unwrap();
        assert!(!matches_root(&path, content, &scratch, limit).unwrap());
        data[60_000] ^= 1;
        std::fs::write(&path, &data[..99_999]).unwrap();
        assert!(!matches_root(&path, content, &scratch, limit).unwrap());
    }
    assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
    std::fs::remove_file(&path).unwrap();
    assert!(matches_root(&path, content, &scratch, 0).is_err());

    // 账号目录已经删除时不重建。
    std::fs::write(&path, &data).unwrap();
    let gone = dir.path().join("account");
    assert!(matches_root(&path, content, &gone.join("scratch"), 0).is_err());
    assert!(!gone.exists());
}
