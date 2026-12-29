#![allow(clippy::unwrap_used)]

use super::*;
use crate::disk;
use crate::testing::{Cloud, Fixture, URL, node_with, query};

fn sharing(enabled: bool) -> Settings {
    Settings {
        sharing: UserLimits {
            enabled,
            ..UserLimits::default()
        },
        ..Settings::default()
    }
}

fn shared() -> Arc<Shared> {
    Arc::new(Shared {
        settings: watch::Sender::new(sharing(true)),
        node: watch::Sender::new(None),
        demand: watch::Sender::new(0),
        status: watch::Sender::new(Status::Off),
        policy: watch::Sender::new(0),
        downloads: Arc::default(),
        stop: CancellationToken::new(),
    })
}

fn open(fixture: &Fixture, cloud: &Arc<Cloud>, books: &Arc<Books>) -> Arc<Node> {
    let node = node_with(fixture, cloud, 60, Arc::clone(books));
    node.set_operator_rules(&serde_json::json!({ "version": 1, "role": "full" }));
    node.set_user_limits(sharing(true).sharing);
    Arc::new(node)
}

/// 文件在节点关闭时还没有建好索引；`again` = 其间用户没有关闭共享。
async fn reopened(again: bool) {
    let fixture = Fixture::new(3);
    let cloud = Arc::new(Cloud {
        reported: Some(crate::Reported {
            mapping: fixture.binding.mapping_id,
            active: true,
        }),
        ..Cloud::default()
    });
    let books = Arc::new(Books::open(&fixture.dir.path().join("60")).unwrap());
    let shared = shared();
    let source = Source(Arc::clone(&shared));
    let query = query(&fixture, URL);
    let resource = Resource::admit(&query).unwrap();
    shared.downloads.begin("t", &resource);
    source.completed(query, 0);

    let first = open(&fixture, &cloud, &books);
    shared.node.send_replace(Some(Arc::clone(&first)));
    // 同一目录里有别的文件正在读，因此它一直在排队。
    let reading = disk::turn(fixture.dir.path()).await;
    source.finished("t", &fixture.dir.path().join("source"));
    tokio::time::sleep(Duration::from_millis(200)).await;
    shared.node.send_replace(None);
    first.shutdown(FAREWELL).await;
    drop(first);
    if !again {
        shared.settings.send_replace(sharing(false));
        tokio::time::sleep(Duration::from_millis(50)).await;
        shared.settings.send_replace(sharing(true));
    }
    drop(reading);

    let second = open(&fixture, &cloud, &books);
    shared.node.send_replace(Some(second));
    if again {
        let announced = cloud.announced(|now| !now.items.is_empty()).await;
        assert_eq!(announced.items, [fixture.binding]);
    } else {
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(cloud.reports.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_file_waiting_when_the_node_closed_is_shared_by_the_next_one() {
    reopened(true).await;
}

#[tokio::test]
async fn a_file_waiting_when_sharing_was_turned_off_is_not_shared_later() {
    reopened(false).await;
}
