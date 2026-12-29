//! 回执的存盘与补签。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use fluxlink_proto::control::ContentId;
use fluxlink_proto::ticket::ContentBinding;

use super::*;
use crate::testing::{Cloud, LIMIT, ticket};

fn key() -> SigningKey {
    SigningKey::from_bytes(&[60; 32])
}

fn owed(serial: u8) -> SignedTicket {
    let local = PeerId(key().verifying_key().to_bytes());
    let binding = ContentBinding {
        content_id: ContentId {
            blake3_root_hash: [2; 32],
            total_bytes: 9,
        },
        mapping_id: [4; 16],
    };
    ticket(local, PeerId([serial; 32]), binding, serial, 90)
}

fn book(dir: &Path) -> Book {
    serde_json::from_slice(&std::fs::read(dir.join(FILE)).unwrap()).unwrap()
}

fn codes(ledger: &Ledger) -> Vec<String> {
    let state = ledger.state();
    let receipts = state.signed.iter().map(|signed| {
        let bytes = STANDARD.decode(&signed.receipt).unwrap();
        SignedReceipt::decode(&bytes).unwrap().receipt
    });
    receipts.filter_map(|r| r.terminal_code).collect()
}

#[tokio::test]
async fn receipts_reach_the_disk_while_the_control_plane_is_away() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Arc::new(Ledger::open(dir.path(), key()).unwrap());
    let offline = Cloud {
        online: false,
        ..Cloud::default()
    };
    let running = tokio::spawn(Arc::clone(&ledger).run(Arc::new(offline)));
    for serial in 1..=3 {
        drop(ledger.owe(owed(serial), false));
        // 提交失败后的等待远长于此。
        tokio::time::timeout(LIMIT / 2, async {
            while !dir.path().join(FILE).exists()
                || book(dir.path()).signed.len() < usize::from(serial)
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("saved");
    }
    running.abort();
}

#[tokio::test]
async fn only_receipts_on_disk_are_submitted_and_each_ticket_gets_one() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Arc::new(Ledger::open(dir.path(), key()).unwrap());
    let claim = ledger.owe(owed(1), true).unwrap();
    assert!(ledger.owe(owed(1), true).is_none(), "同一撮合只记一次");
    let receipt = TransferReceipt::unreachable(&claim.ticket().payload, ledger.local()).unwrap();
    ledger.settle(receipt);
    drop(claim);
    assert_eq!(codes(&ledger), ["ERR_UNREACHABLE"]);
    assert!(ledger.batch(BATCH).is_empty());
    ledger.save().await.unwrap();
    assert_eq!(ledger.batch(BATCH).len(), 1);
}

#[tokio::test]
async fn a_restart_tells_used_tickets_from_unused_ones() {
    let dir = tempfile::tempdir().unwrap();
    let before = Arc::new(Ledger::open(dir.path(), key()).unwrap());
    let claims = [before.owe(owed(1), false), before.owe(owed(2), true)];
    before.save().await.unwrap();
    // 进程消失，没有机会交代。
    let _crashed = std::mem::ManuallyDrop::new(claims);
    let after = Arc::new(Ledger::open(dir.path(), key()).unwrap());
    assert_eq!(codes(&after), ["OK_UNUSED", "ERR_RECOVERED"]);
    assert_eq!(after.spent().len(), 2, "两张都不得再用");
    assert!(after.owe(owed(2), true).is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn the_download_history_is_private() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let ledger = Arc::new(Ledger::open(dir.path(), key()).unwrap());
    drop(ledger.owe(owed(1), false));
    ledger.save().await.unwrap();
    let mode = std::fs::metadata(dir.path().join(FILE))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[tokio::test]
async fn a_forgotten_ticket_is_answered_for_once_when_asked() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Arc::new(Ledger::open(dir.path(), key()).unwrap());
    let held = ledger.owe(owed(1), true).unwrap();
    let debt = |serial: u8| {
        let ticket = owed(serial).payload;
        Debt {
            ticket: ticket.ticket_id,
            trace: ticket.audit_trace_id,
            app_id: 1001,
            local: ledger.local(),
            remote: ticket.responder_pk,
            content: ticket.binding.map(|binding| binding.content_id),
        }
    };
    let mut foreign = debt(3);
    foreign.local = PeerId([9; 32]);
    for _ in 0..2 {
        ledger.answer_for(&[debt(1), debt(2), foreign.clone()]);
    }
    assert_eq!(codes(&ledger), ["ERR_RECOVERED"], "正在使用的不受影响");
    drop(held);
    assert!(!Ledger::has_debts(dir.path()));
    ledger.save().await.unwrap();
    assert!(Ledger::has_debts(dir.path()));
}
