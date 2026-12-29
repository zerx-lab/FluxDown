#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use crate::testing::{Cloud, Fixture, URL, query};

fn outcome(resource: &Resource, id: u8, started_at: i64) -> Outcome {
    Outcome {
        id: [id; 16],
        resource: resource.clone(),
        mapping: [4; 16],
        root: None,
        peer_bytes: 5,
        started_at,
        duration_ms: 1000,
    }
}

#[tokio::test]
async fn unsent_results_survive_a_restart_until_they_expire() {
    let fixture = Fixture::new(1);
    let dir = fixture.dir.path();
    let resource = Resource::admit(&query(&fixture, URL)).unwrap();
    let (fresh, old) = (
        outcome(&resource, 1, unix_now() - 60),
        outcome(&resource, 2, unix_now() - KEEP_SECS - 60),
    );
    let outbox = Arc::new(Outbox::open(dir));
    outbox.download(old.clone());
    outbox.save().await;
    assert!(!outbox.has_unsent(), "过期的不值得为它联网");
    outbox.download(fresh.clone());
    let offline = Cloud {
        online: false,
        ..Cloud::default()
    };
    assert!(outbox.submit(&offline).await.is_err());
    outbox.save().await;
    let outbox = Arc::new(Outbox::open(dir));
    assert!(outbox.has_unsent());
    let cloud = Cloud::default();
    outbox.submit(&cloud).await.unwrap();
    assert_eq!(*cloud.outcomes.lock().unwrap(), [fresh]);
    outbox.save().await;
    assert!(!dir.join(FILE).exists());
}

#[test]
fn a_damaged_file_only_loses_the_results() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(FILE), "{").unwrap();
    let outbox = Outbox::open(dir.path());
    assert!(outbox.is_empty() && !outbox.has_unsent());
}
