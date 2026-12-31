//! 哪些对端此刻不撮合，以及离开之后何时再试。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;

fn peer(serial: u8) -> PeerId {
    PeerId([serial; 32])
}

fn left(crew: &mut Crew, serial: u8, delivered: bool, lasted: Duration, at: Instant) {
    crew.departed(Departure {
        peer: peer(serial),
        delivered,
        lasted,
        at,
    });
}

#[test]
fn an_unreachable_peer_is_tried_again_at_growing_intervals() {
    let (mut crew, mut now) = (Crew::default(), Instant::now());
    let mut waits = Vec::new();
    for _ in 0..10 {
        crew.offered(peer(1), now);
        let wait = crew.members[&peer(1)].rests_until.unwrap() - now;
        assert_eq!(crew.excluded(now), [peer(1)]);
        now += wait;
        assert!(crew.excluded(now).is_empty(), "rested for {wait:?}");
        waits.push(wait);
    }
    assert_eq!(waits[..3], [REST_MIN, REST_MIN * 2, REST_MIN * 4]);
    assert_eq!(waits.last(), Some(&REST_MAX));
}

#[tokio::test]
async fn a_connected_peer_stays_excluded_until_it_leaves() {
    let (mut crew, start) = (Crew::default(), Instant::now());
    crew.offered(peer(1), start);
    let (leave, left) = tokio::sync::oneshot::channel::<()>();
    let session = tokio::spawn(async move {
        left.await.unwrap();
        Departure {
            peer: peer(1),
            delivered: true,
            lasted: STEADY,
            at: start,
        }
    });
    crew.joined(peer(1), session);
    assert_eq!(crew.excluded(start + REST_MAX * 10), [peer(1)]);
    leave.send(()).unwrap();
    tokio::time::timeout(RECONNECT * 2, crew.vacancy())
        .await
        .expect("the vacancy is noticed");
    assert!(start.elapsed() >= RECONNECT);
    assert!(crew.excluded(Instant::now()).is_empty());
}

#[test]
fn a_steady_peer_comes_back_soon_and_a_flapping_one_rests_longer_each_time() {
    let (mut crew, now) = (Crew::default(), Instant::now());
    let rests = |crew: &Crew| crew.members[&peer(1)].rests_until.unwrap() - now;
    crew.offered(peer(1), now);
    left(&mut crew, 1, true, STEADY / 2, now);
    assert_eq!(rests(&crew), REST_MIN);
    crew.offered(peer(1), now);
    left(&mut crew, 1, true, STEADY / 2, now);
    assert_eq!(rests(&crew), REST_MIN * 2);
    // 其他持有者不必等它歇完。
    assert_eq!(crew.seek_at, Some(now + RECONNECT));
    crew.offered(peer(1), now);
    left(&mut crew, 1, true, STEADY, now);
    assert_eq!(rests(&crew), RECONNECT);
    crew.offered(peer(1), now);
    assert_eq!(rests(&crew), REST_MIN);
}

#[test]
fn a_peer_without_data_does_not_hurry_the_next_match() {
    let (mut crew, now) = (Crew::default(), Instant::now());
    crew.offered(peer(1), now);
    left(&mut crew, 1, false, STEADY, now);
    assert_eq!(crew.seek_at, None);
    assert_eq!(crew.excluded(now), [peer(1)]);
}

#[test]
fn connected_peers_are_kept_when_too_many_are_excluded() {
    let (mut crew, now) = (Crew::default(), Instant::now());
    for serial in 0..=u8::MAX {
        crew.offered(peer(serial), now);
    }
    crew.members.insert(PeerId([7; 32]), Member::default());
    let mut busy = [1; 32];
    busy[0] = 2;
    crew.members.insert(PeerId(busy), Member::default());
    let excluded = crew.excluded(now);
    assert_eq!(excluded.len(), MAX_EXCLUDED);
    assert!(excluded.contains(&peer(7)) && excluded.contains(&PeerId(busy)));
}
