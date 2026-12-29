//! 请求与应答的写法取自 FluxLink `docs/11` 第 4 节。
#![allow(clippy::unwrap_used)]

use std::collections::VecDeque;
use std::net::Ipv4Addr;
use std::sync::Arc;

use fluxdown_engine::peer_source::{OriginHop, PeerQuery};

use super::*;
use crate::Reach;
use crate::testing::ticket;

#[derive(Default)]
struct Script {
    answers: Mutex<VecDeque<Option<Answer>>>,
    calls: Mutex<Vec<Call>>,
}

#[async_trait]
impl Transport for Script {
    async fn send(&self, call: Call) -> Option<Answer> {
        self.calls.lock().unwrap().push(call);
        self.answers.lock().unwrap().pop_front().unwrap()
    }
}

fn says(status: u16, body: Value) -> Option<Answer> {
    let body = if body.is_null() {
        Vec::new()
    } else {
        body.to_string().into_bytes()
    };
    Some(Answer { status, body })
}

fn refuses(status: u16, code: &str) -> Option<Answer> {
    says(status, json!({ "code": code, "message": "x" }))
}

fn plane(answers: Vec<Option<Answer>>) -> (Arc<Script>, ControlPlane<Arc<Script>>) {
    let script = Arc::new(Script {
        answers: Mutex::new(answers.into()),
        ..Script::default()
    });
    let account = Account {
        user_id: "user-1".into(),
        device_id: "device-1".into(),
    };
    let plane = ControlPlane::new(Arc::clone(&script), 1000, account, [0x11; 32]);
    (script, plane)
}

const PEER: &str = "d04ab232742bb4ab3a1368bd4615e4e6d0224ab71a016baf8520a332c9778737";

fn resource() -> Resource {
    let url = "https://example.org/a.iso";
    Resource::admit(&PeerQuery {
        task_id: "t".into(),
        url: url.into(),
        total_bytes: 734_003_200,
        etag: "\"abc\"".into(),
        last_modified: String::new(),
        route: vec![OriginHop {
            url: url.into(),
            address: Some(Ipv4Addr::new(1, 1, 1, 1).into()),
        }],
    })
    .unwrap()
}

fn binding() -> ContentBinding {
    ContentBinding {
        content_id: ContentId {
            blake3_root_hash: [2; 32],
            total_bytes: 734_003_200,
        },
        mapping_id: [4; 16],
    }
}

impl Script {
    fn count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    fn last(&self) -> Value {
        let calls = self.calls.lock().unwrap();
        calls.last().unwrap().body.clone().into()
    }
}

fn connection_config(reports: bool) -> Value {
    json!({
        "enabled": true, "protocolVersion": 2, "spec": { "min": 1 },
        "ticketKeys": [], "connectionReports": reports,
    })
}

fn paths(script: &Script) -> Vec<&'static str> {
    let calls = script.calls.lock().unwrap();
    calls.iter().map(|call| call.path).collect()
}

#[test]
fn the_registration_proof_matches_the_conformance_vector() {
    let (_, plane) = plane(Vec::new());
    assert_eq!(plane.peer, PEER);
    let text = registration(&plane.account, 1000, &plane.peer, 1_700_000_000);
    assert_eq!(
        hex(&plane.key.sign(text.as_bytes()).to_bytes()),
        "1b99eb7373ae27f722fd4d2221c295351e84118d0c3e0bdb7d184a7644c178f7\
         aad17fe687fe6100ce97653a4c122cc372219384505bffd40e4dce1bc79b2e0f"
    );
}

#[test]
fn hex_is_read_strictly() {
    assert_eq!(unhex::<2>("0aFf"), Some([10, 255]));
    for bad in ["", "0a", "0aff0", "0afg", "+a+a", "é00"] {
        assert_eq!(unhex::<2>(bad), None, "{bad}");
    }
}

#[tokio::test]
async fn a_hit_is_used_unless_its_class_needs_evidence_it_lacks() {
    let hit = |trust: &str| {
        let result = json!({
            "result": "hit", "mappingId": "04".repeat(16), "rootHash": "02".repeat(32),
            "totalBytes": 734_003_200, "trust": trust, "classes": ["archive"],
            "logIndex": 42, "commitmentSalt": "x",
        });
        says(200, json!({ "results": [result] }))
    };
    let result = |result: Value| says(200, json!({ "results": [result] }));
    let config = json!({
        "enabled": true, "protocolVersion": 2, "spec": { "current": 1, "min": 1 },
        "policySequence": 7, "minPolicyEpoch": null, "minFileBytes": 1_048_576,
        "maxFileBytes": null, "verifiedOnlyClasses": ["archive"],
        "ticketKeys": [{ "keyId": "k", "publicKey": STANDARD.encode(unhex::<32>(PEER).unwrap()) }],
        "sharing": { "version": 1 },
    });
    let mut newer = config.clone();
    newer["spec"]["min"] = json!(2);
    let (script, plane) = plane(vec![
        hit("community"),
        says(200, config),
        hit("community"),
        hit("verified"),
        result(json!({ "result": "miss" })),
        result(json!({ "result": "rejected", "code": "not_public" })),
        refuses(422, "fluxlink_resource_rejected"),
        refuses(503, "fluxlink_busy"),
        says(200, newer),
    ]);
    assert_eq!(plane.lookup(&resource()).await, Ok(Some(binding())));
    let config = plane.config().await.unwrap();
    assert!(config.usable && config.file_bytes.contains(&u64::MAX));
    assert!(!config.file_bytes.contains(&1_048_575));
    assert_eq!((config.policy_sequence, config.policy_epoch), (7, 0));
    assert_eq!(plane.lookup(&resource()).await, Ok(None));
    assert_eq!(plane.lookup(&resource()).await, Ok(Some(binding())));
    for _ in 0..3 {
        assert_eq!(plane.lookup(&resource()).await, Ok(None));
    }
    assert!(plane.lookup(&resource()).await.is_err());
    assert!(!plane.config().await.unwrap().usable, "要求更新的规范");

    let calls = script.calls.lock().unwrap();
    assert_eq!(
        calls[0].body,
        Some(json!({
            "appId": 1000, "consent": true,
            "resources": [{ "kind": "http", "url": "https://example.org/a.iso",
                            "totalBytes": 734_003_200, "etag": "\"abc\"" }],
        }))
    );
    assert!(calls[0].signed_in && !calls[1].signed_in);
}

#[tokio::test]
async fn matching_registers_first_and_keeps_its_request_id_when_an_answer_is_lost() {
    let issued = ticket(PeerId([1; 32]), PeerId([2; 32]), binding(), 3, 60);
    let item = |relay: Value| {
        json!({
            "ticket": STANDARD.encode(issued.encode()), "ticketId": "x", "traceId": "x",
            "expiresAt": 1, "relay": relay,
            "peer": { "peerId": "x", "appId": 1000, "endpoints": ["198.51.100.4:41000"],
                      "network": { "ipv6": false, "inbound": true, "stableMapping": true } },
        })
    };
    let relay = json!({ "rvId": "r", "peerId": "x", "endpoints": [], "wsUrl": null, "region": "" });
    let (script, plane) = plane(vec![
        says(200, json!({ "generation": "g" })),
        refuses(409, "fluxlink_peer_unregistered"),
        says(200, json!({ "generation": "g" })),
        None,
        says(
            200,
            json!({ "policySequence": 9, "reason": null, "retryAfterSecs": 30, "locked": null,
                    "tickets": [item(Value::Null), item(relay)] }),
        ),
    ]);
    let request = MatchRequest {
        binding: binding(),
        limit: 8,
        exclude: vec![PeerId([7; 32])],
    };
    let matched = plane.matching(request).await.unwrap();
    assert_eq!((matched.policy, matched.offers.len()), (9, 2));
    assert_eq!(matched.retry_after, Duration::from_secs(30));
    assert!(!matched.offers[0].relayed && matched.offers[1].relayed);
    assert_eq!(matched.offers[0].ticket, issued);
    assert_eq!(
        paths(&script),
        [
            "peers/register",
            "peers/match",
            "peers/register",
            "peers/match",
            "peers/match"
        ]
    );
    let calls = script.calls.lock().unwrap();
    assert_eq!(calls[3], calls[4], "同一个 requestId 才会得到同一批票据");
    let body = calls[4].body.as_ref().unwrap();
    assert_eq!(body["mappingId"], "04".repeat(16));
    assert_eq!(body["excludePeers"], json!(["07".repeat(32)]));
}

#[tokio::test]
async fn refusals_say_what_to_do_next() {
    let debt = json!({
        "ticketId": "01".repeat(16), "auditTraceId": "03".repeat(16), "appId": 1001,
        "localPeer": PEER, "remotePeer": "05".repeat(32), "rootHash": "02".repeat(32),
        "totalBytes": 734_003_200, "expiresAt": 1,
    });
    let (_, plane) = plane(vec![
        says(200, json!({})),
        refuses(409, "fluxlink_not_announced"),
        says(
            403,
            json!({ "code": "fluxlink_receipts_overdue", "message": "", "owed": [debt] }),
        ),
        says(
            503,
            json!({ "code": "fluxlink_busy", "message": "", "retryAfterSecs": 30 }),
        ),
        Some(Answer {
            status: 502,
            body: b"<html>".to_vec(),
        }),
        refuses(429, "rate_limited"),
        refuses(403, "fluxlink_member_banned"),
    ]);
    let mut failures = Vec::new();
    for _ in 0..6 {
        let request = MatchRequest {
            binding: binding(),
            limit: 1,
            exclude: Vec::new(),
        };
        failures.push(plane.matching(request).await.unwrap_err());
    }
    assert_eq!(failures[0].cause, Cause::NotAnnounced);
    let Cause::Overdue(debts) = &failures[1].cause else {
        panic!("{:?}", failures[1])
    };
    assert_eq!((debts.len(), debts[0].app_id), (1, 1001));
    assert_eq!(debts[0].content, Some(binding().content_id));
    assert_eq!(failures[2].retry_after, Duration::from_secs(30));
    assert_eq!(failures[3], Failed::default());
    assert_eq!(failures[4].retry_after, RATE_LIMITED);
    assert_eq!(plane.halted().await, "fluxlink_member_banned");
}

#[tokio::test]
async fn announcing_says_whether_and_why_not_this_device_uploads() {
    let answer = json!({
        "generation": "g", "expiresAt": 1, "accepted": 0, "observedIp": null, "endpoints": [],
        "rejected": [{ "mappingId": "04".repeat(16), "code": "revoked" },
                     { "mappingId": "05".repeat(16), "code": "invalid_spans" }],
    });
    let (script, plane) = plane(vec![
        says(200, json!({})),
        says(200, answer.clone()),
        says(200, answer),
        says(204, Value::Null),
    ]);
    let mut announcement = Announcement {
        reach: Reach {
            endpoints: vec!["203.0.113.7:40000".parse().unwrap()],
            stable_mapping: true,
            ..Reach::default()
        },
        sharing: true,
        paused_by: None,
        upload_bytes_per_sec: 2_000_000,
        max_sessions: 4,
        items: vec![binding()],
        policy: 6,
    };
    let announced = plane.announce(announcement.clone()).await.unwrap();
    assert_eq!(announced.rejected, [[4; 16]]);
    announcement.paused_by = Some(PausedBy::DailyLimit);
    plane.announce(announcement).await.unwrap();
    plane.withdraw().await.unwrap();
    let calls = script.calls.lock().unwrap();
    let body = |at: usize| calls[at].body.clone().unwrap();
    assert_eq!(body(1)["accepting"], true);
    assert_eq!(body(1)["items"][0]["spans"], json!([[0, 734_003_200]]));
    assert_eq!(body(1)["endpoints"], json!(["203.0.113.7:40000"]));
    assert_eq!(body(2)["accepting"], false);
    assert_eq!(body(2)["pausedBy"], "daily_limit");
    assert_eq!(calls[3].method, Method::Delete);
    assert_eq!(calls[3].query[1], ("peerId", PEER.to_owned()));
}

#[tokio::test]
async fn the_inbox_skips_other_kinds_of_tickets_but_moves_past_them() {
    let issued = ticket(PeerId([1; 32]), PeerId([2; 32]), binding(), 3, 60);
    let delivery = |cursor: u64, extra: (&str, Value)| {
        let mut item = json!({
            "cursor": cursor, "ticket": STANDARD.encode(issued.encode()), "ticketId": "x",
            "traceId": "x", "expiresAt": 1, "relay": null,
            "peer": { "peerId": "x", "endpoints": [], "network": {} },
        });
        item[extra.0] = extra.1;
        item
    };
    let deliveries = [
        delivery(1, ("mappingId", json!("04".repeat(16)))),
        delivery(2, ("scope", json!(2))),
    ];
    let (script, plane) = plane(vec![
        says(200, json!({})),
        says(
            200,
            json!({ "generation": "g", "policySequence": null, "deliveries": deliveries }),
        ),
    ]);
    let inbox = plane.inbox(Some(5), 8).await.unwrap();
    assert!(inbox.deliveries[0].offer.is_some());
    assert!(inbox.deliveries[1].cursor == 2 && inbox.deliveries[1].offer.is_none());
    let calls = script.calls.lock().unwrap();
    assert!(calls[1].query.contains(&("after", "5".into())));
    assert_eq!(calls[1].wait, Duration::from_secs(25));
}

#[tokio::test]
async fn receipts_of_another_account_are_kept() {
    let results = ["accepted", "duplicate", "notOwner", "malformed"];
    let (_, plane) = plane(vec![says(200, json!({ "results": results }))]);
    let verdicts = plane.submit(&vec![String::new(); 4]).await.unwrap();
    use Verdict::{Final, Keep};
    assert_eq!(verdicts, [Final, Final, Keep, Final]);
}

#[tokio::test]
async fn results_are_sent_in_the_documented_form_and_a_refusal_is_final() {
    let (script, plane) = plane(vec![
        says(200, json!({ "results": ["accepted", "accepted"] })),
        refuses(400, "validation"),
        refuses(429, "rate_limited"),
        says(403, Value::Null),
        says(200, connection_config(false)),
        says(200, connection_config(true)),
        says(200, json!({ "results": ["accepted", "accepted"] })),
    ]);
    let done = Outcome {
        id: [1; 16],
        resource: resource(),
        mapping: [5; 16],
        root: Some([2; 32]),
        peer_bytes: 1000,
        started_at: 1_700_000_000,
        duration_ms: 60_000,
    };
    let differs = Outcome {
        root: None,
        ..done.clone()
    };
    plane
        .report_downloads(&[done.clone(), differs])
        .await
        .unwrap();
    let total = resource().total_bytes();
    let body = script.last();
    assert_eq!(
        body["reports"][0],
        json!({
            "reportId": "01".repeat(16), "taskId": "01".repeat(16),
            "resource": { "url": resource().url(), "totalBytes": total, "etag": resource().etag() },
            "mappingId": "05".repeat(16),
            "root": "02".repeat(32), "verification": "community",
            "originBytes": total - 1000, "peerBytes": 1000,
            "startedAt": 1_700_000_000, "durationMs": 60_000,
        })
    );
    assert_eq!(body["reports"][1]["verification"], "mismatch");
    assert_eq!(body["reports"][1]["root"], Value::Null);
    plane
        .report_downloads(std::slice::from_ref(&done))
        .await
        .unwrap();
    for _ in ["限流", "网关的错误页"] {
        plane
            .report_downloads(std::slice::from_ref(&done))
            .await
            .unwrap_err();
    }

    let failed = Connection {
        ticket: TicketId([3; 16]),
        trace: AuditTraceId([4; 16]),
        result: Err(Stage::Handshake),
        closed: None,
        nat: Some(Nat::Stable),
        peer_nat: None,
        took: Duration::from_millis(1500),
    };
    let joined = Connection {
        result: Ok(Route::V4),
        closed: Some(Closed::TransportLost),
        ..failed.clone()
    };
    plane.config().await.unwrap();
    let sent = script.count();
    plane
        .report_connections(std::slice::from_ref(&failed))
        .await
        .unwrap();
    assert_eq!(script.count(), sent, "运营者没有打开统计");
    plane.config().await.unwrap();
    plane.report_connections(&[failed, joined]).await.unwrap();
    let body = script.last();
    assert_eq!(
        body["reports"][0],
        json!({
            "ticketId": "03".repeat(16), "traceId": "04".repeat(16), "peerId": PEER,
            "path": "failed", "failureStage": "handshake", "closeReason": null,
            "nat": "eim", "peerNat": null, "timings": { "totalMs": 1500 },
        })
    );
    assert_eq!(body["reports"][1]["path"], "directV4");
    assert_eq!(body["reports"][1]["closeReason"], "transportLost");
}
