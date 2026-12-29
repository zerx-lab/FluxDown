use crate::RssPort;
use fluxdown_protocol::{ApplicationErrorCode, RpcErrorData, RssItemDto, method};
use serde_json::json;
use std::collections::HashSet;

// Match the Web/NSH client and the host's torrent fetch concurrency.
const DOWNLOAD_BATCH_SIZE: usize = 16;
pub(crate) const PAGE_SIZE: usize = 500;

pub(crate) async fn load(
    port: &dyn RssPort,
    source_id: &str,
    mut current: impl FnMut() -> bool,
) -> Result<Vec<RssItemDto>, RpcErrorData> {
    let mut offset = 0;
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    loop {
        let value = port
            .call(
                method::DAEMON_RSS_GET_ITEMS,
                json!({"sourceId": source_id, "offset": offset}),
            )
            .await?;
        let page: Vec<RssItemDto> = serde_json::from_value(value)
            .map_err(|_| RpcErrorData::new(ApplicationErrorCode::Unavailable, true))?;
        let count = page.len();
        if offset == 0 && count < PAGE_SIZE {
            return Ok(page);
        }
        let before = items.len();
        items.extend(
            page.into_iter()
                .filter(|item| seen.insert(item.guid.clone())),
        );
        // Old hosts ignore offset. Also tolerate overlap when a new row arrives between pages.
        if count < PAGE_SIZE || items.len() == before || !current() {
            return Ok(items);
        }
        offset += count;
    }
}

pub(crate) fn batches<'a>(guids: &'a [String], action: &str) -> std::slice::Chunks<'a, String> {
    guids.chunks(if action == "download" {
        DOWNLOAD_BATCH_SIZE
    } else {
        1
    })
}

pub(crate) async fn act(
    port: &dyn RssPort,
    source_id: &str,
    action: &str,
    batch: &[String],
) -> usize {
    let params = if action == "download" {
        json!({"sourceId": source_id, "action": action, "guids": batch})
    } else {
        json!({"sourceId": source_id, "action": action, "guid": batch.first()})
    };
    let Ok(result) = port.call(method::DAEMON_RSS_ITEM_ACTION, params).await else {
        return 0;
    };
    if result["ok"] != true {
        return 0;
    }
    if action != "download" {
        return 1;
    }
    // A legacy {ok:true} acknowledges the RPC, not the requested downloads.
    let (Some(done), Some(failed)) = (result["done"].as_u64(), result["failed"].as_u64()) else {
        return 0;
    };
    match (usize::try_from(done), usize::try_from(failed)) {
        (Ok(done), Ok(failed)) if done.checked_add(failed) == Some(batch.len()) => done,
        _ => 0,
    }
}
