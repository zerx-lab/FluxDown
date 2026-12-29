//! 界面事件流与统一调用入口的端到端行为（脚本化连接 + 暂停的 tokio 时间）。

use std::sync::Arc;
use std::time::Duration;

use fluxdown_protocol::{
    ApplicationErrorCode, DaemonEvent, ErrorReason, EventFrame, RpcErrorData, RpcErrorObject,
    ServiceEvent, WsServerMsg,
};
use futures_util::FutureExt;
use serde_json::{Value, json};
use tokio::time::{Instant, sleep, timeout};

use crate::driver::Timing;
use crate::error::{ErrorCodeDto, FluxError, InvokeError};
use crate::link::{CloseInfo, ConnectFailure};
use crate::projection::fixtures::daemon_frame;
use crate::session::HostSession;
use crate::testkit::{LinkHandle, ScriptedConnector, agent_hello, deleted_frame, mock_link, open};
use crate::wire::{WireHub, WireStream};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// 打开会话，并像外壳一样一直拉取 `next_signal`。
async fn start(connector: Arc<ScriptedConnector>) -> TestResult<Arc<HostSession>> {
    let (session, _driver) = open(connector, Timing::default()).await?;
    let pump = Arc::clone(&session);
    tokio::spawn(async move { while pump.next_signal().await.is_some() {} });
    Ok(session)
}

/// 单连接会话：首个快照序号 5，含给定任务。
async fn single(task_ids: &[&str]) -> TestResult<(Arc<HostSession>, LinkHandle)> {
    let connector = Arc::new(ScriptedConnector::default());
    let (link, handle) = mock_link(agent_hello());
    handle.send_snapshot(5, task_ids);
    connector.push(Ok(link));
    Ok((start(connector).await?, handle))
}

/// 下一批；流已结束时为 `None`。
async fn next(stream: &WireStream) -> TestResult<Option<Vec<Value>>> {
    let text = timeout(Duration::from_secs(60), stream.next_batch()).await?;
    Ok(text.map(|text| serde_json::from_str(&text)).transpose()?)
}

async fn batch(stream: &WireStream) -> TestResult<Vec<Value>> {
    Ok(next(stream).await?.ok_or("the stream has ended")?)
}

/// 累积若干批，直到至少有 `count` 个元素。
async fn items(stream: &WireStream, count: usize) -> TestResult<Vec<Value>> {
    let mut items = Vec::new();
    while items.len() < count {
        items.extend(batch(stream).await?);
    }
    Ok(items)
}

/// 单独成批的快照里的任务 id。
fn snapshot_task_ids(batch: &[Value]) -> Vec<&str> {
    assert_eq!(batch.len(), 1, "a snapshot is a batch of its own");
    assert_eq!(batch[0]["t"], "snapshot");
    batch[0]["snapshot"]["daemon"]["tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|task| task["taskId"].as_str())
        .collect()
}

/// 这一帧到达界面时应有的样子：协议事件原样。
fn event_item(frame: &EventFrame) -> Value {
    match &frame.event {
        ServiceEvent::Agent(event) => json!({ "t": "event", "event": event }),
        _ => Value::Null,
    }
}

fn progress_frame(sequence: u64, speed: i64, file_name: &str) -> EventFrame {
    daemon_frame(
        sequence,
        DaemonEvent::Engine(WsServerMsg::TaskProgress {
            task_id: "a".to_owned(),
            status: 1,
            downloaded_bytes: 10,
            total_bytes: 100,
            speed,
            upload_speed: 0,
            file_name: file_name.to_owned(),
            save_dir: String::new(),
            url: String::new(),
            error_message: String::new(),
            uploaded_bytes: 0,
            seeding_status: 0,
            seeding_message: String::new(),
            seeding_time_secs: 0,
        }),
    )
}

async fn invoke(session: &HostSession, method: &str, params: Value) -> TestResult<Value> {
    let text = session
        .invoke(method.to_owned(), Some(params.to_string()))
        .await?;
    Ok(serde_json::from_str(&text)?)
}

#[tokio::test(start_paused = true)]
async fn starts_with_a_snapshot_then_carries_accepted_events_verbatim() -> TestResult {
    let (session, link) = single(&["a", "b"]).await?;
    let stream = session.attach_wire();
    let first = batch(&stream).await?;
    assert_eq!(snapshot_task_ids(&first), ["a", "b"]);
    assert_eq!(first[0]["hello"]["serviceName"], "fluxdown-agent");

    // 序号 5 已包含在快照里，不会再到界面。
    link.send_frame(deleted_frame(5, "b"));
    link.send_frame(progress_frame(6, 4321, ""));
    link.send_frame(deleted_frame(7, "b"));
    assert_eq!(
        items(&stream, 2).await?,
        [
            event_item(&progress_frame(6, 4321, "")),
            event_item(&deleted_frame(7, "b")),
        ]
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn each_stream_starts_from_the_current_state_and_stops_on_its_own() -> TestResult {
    let (session, link) = single(&["a", "b"]).await?;
    let first = session.attach_wire();
    batch(&first).await?;
    link.send_frame(deleted_frame(6, "a"));
    items(&first, 1).await?;

    let second = session.attach_wire();
    assert_eq!(snapshot_task_ids(&batch(&second).await?), ["b"]);

    // 停止时，挂起的拉取立即返回。
    let waiting = Arc::clone(&first);
    let pending = tokio::spawn(async move { waiting.next_batch().await });
    tokio::task::yield_now().await;
    first.stop();
    assert_eq!(timeout(Duration::from_secs(1), pending).await??, None);
    assert_eq!(first.next_batch().await, None);

    link.send_frame(deleted_frame(7, "b"));
    assert_eq!(
        batch(&second).await?,
        [event_item(&deleted_frame(7, "b"))],
        "the other stream is unaffected"
    );
    session.disconnect();
    assert_eq!(next(&second).await?, None);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn event_batches_are_spaced_so_progress_coalesces() -> TestResult {
    let (session, link) = single(&["a"]).await?;
    let stream = session.attach_wire();
    batch(&stream).await?;
    link.send_frame(progress_frame(6, 1, ""));
    let started = Instant::now();
    assert_eq!(batch(&stream).await?.len(), 1);
    assert_eq!(
        started.elapsed(),
        Duration::ZERO,
        "the first one is not held"
    );

    link.send_frame(progress_frame(7, 2, ""));
    sleep(Duration::from_millis(40)).await;
    link.send_frame(progress_frame(8, 3, ""));
    assert_eq!(batch(&stream).await?.len(), 2);
    assert_eq!(started.elapsed(), Duration::from_millis(100));

    // 状态变化不等间隔。
    link.send_frame(progress_frame(9, 4, ""));
    link.close(CloseInfo::ServiceQuit);
    let ended = items(&stream, 2).await?;
    assert_eq!(ended[0], event_item(&progress_frame(9, 4, "")));
    assert_eq!(ended[1]["t"], "fatal");
    assert_eq!(started.elapsed(), Duration::from_millis(100));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_overflowing_backlog_folds_into_one_current_snapshot() -> TestResult {
    let (session, link) = single(&["a", "b"]).await?;
    let stream = session.attach_wire();
    batch(&stream).await?;

    // 界面暂停拉取期间，事件总量超过积压上限（4 MiB）。
    let bulky = "x".repeat(1024 * 1024);
    for sequence in 6..12 {
        link.send_frame(progress_frame(sequence, 1, &bulky));
    }
    link.send_frame(deleted_frame(12, "a"));
    sleep(Duration::from_millis(5)).await;
    assert_eq!(snapshot_task_ids(&batch(&stream).await?), ["b"]);

    // 从这份快照接着走，没有重复也没有缺口。
    link.send_frame(deleted_frame(13, "b"));
    assert_eq!(batch(&stream).await?, [event_item(&deleted_frame(13, "b"))]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn offline_streams_show_the_last_state_then_restart_from_the_new_snapshot() -> TestResult {
    let connector = Arc::new(ScriptedConnector::default());
    let (first, first_link) = mock_link(agent_hello());
    first_link.send_snapshot(5, &["a"]);
    connector.push(Ok(first));
    connector.push(Err(ConnectFailure::Retry("network down".to_owned())));
    let (second, second_link) = mock_link(agent_hello());
    second_link.send_snapshot(50, &["a", "b"]);
    connector.push(Ok(second));
    let session = start(connector).await?;
    let stream = session.attach_wire();
    batch(&stream).await?;

    first_link.close(CloseInfo::Lost("reset".to_owned()));
    let stale = [json!({ "t": "stale" })];
    assert_eq!(batch(&stream).await?, stale);
    // 断线期间才打开的界面，也能看到最后的状态，并知道它只读。
    let late = session.attach_wire();
    assert_eq!(snapshot_task_ids(&batch(&late).await?), ["a"]);
    assert_eq!(batch(&late).await?, stale);

    for stream in [&stream, &late] {
        assert_eq!(snapshot_task_ids(&batch(stream).await?), ["a", "b"]);
    }
    second_link.send_frame(deleted_frame(51, "a"));
    assert_eq!(batch(&late).await?, [event_item(&deleted_frame(51, "a"))]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_fatal_error_reaches_every_stream_before_it_ends() -> TestResult {
    let (session, link) = single(&["a"]).await?;
    let read = session.attach_wire();
    batch(&read).await?;
    let unread = session.attach_wire();
    link.close(CloseInfo::ServiceQuit);
    sleep(Duration::from_millis(5)).await;

    let last = batch(&read).await?;
    assert_eq!(last.len(), 1);
    assert_eq!(last[0]["t"], "fatal");
    assert_eq!(last[0]["error"]["code"], "unavailable");
    assert_eq!(last[0]["error"]["retryable"], false);
    assert_eq!(next(&read).await?, None);

    assert_eq!(snapshot_task_ids(&batch(&unread).await?), ["a"]);
    assert_eq!(batch(&unread).await?[0]["t"], "fatal");
    assert_eq!(next(&unread).await?, None);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_stream_opened_while_tables_load_gets_the_header_then_the_full_table() -> TestResult {
    let connector = Arc::new(ScriptedConnector::default());
    let (link, handle) = mock_link(agent_hello());
    handle.send_header(5, 2, None);
    connector.push(Ok(link));
    let session = start(connector).await?;

    let stream = session.attach_wire();
    let loading = batch(&stream).await?;
    assert!(snapshot_task_ids(&loading).is_empty());
    assert_eq!(loading[0]["snapshot"]["daemon"]["taskTotal"], 2);

    handle.send_task_page(2, &["a", "b"], None);
    let loaded = batch(&stream).await?;
    assert_eq!(snapshot_task_ids(&loaded), ["a", "b"]);
    assert!(loaded[0]["snapshot"]["daemon"]["taskTotal"].is_null());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_long_task_table_follows_the_snapshot_in_pages() -> TestResult {
    let ids: Vec<String> = (0..700).map(|index| format!("t{index}")).collect();
    let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let (session, link) = single(&refs).await?;
    let stream = session.attach_wire();
    let header = batch(&stream).await?;
    assert!(snapshot_task_ids(&header).is_empty());
    assert_eq!(header[0]["snapshot"]["daemon"]["taskTotal"], 700);

    // 分页期间的事件排在全部表之后。
    link.send_frame(deleted_frame(6, "t0"));
    let mut received = Vec::new();
    for rows in [512, 188] {
        let page = batch(&stream).await?;
        assert_eq!(page.len(), 1);
        assert_eq!(page[0]["t"], "page");
        assert_eq!(page[0]["queuePositions"], json!([]));
        let tasks = page[0]["tasks"].as_array().ok_or("a page has tasks")?;
        assert_eq!(tasks.len(), rows);
        received.extend(
            tasks
                .iter()
                .filter_map(|task| task["taskId"].as_str().map(str::to_owned)),
        );
    }
    assert_eq!(received, ids);
    assert_eq!(batch(&stream).await?, [event_item(&deleted_frame(6, "t0"))]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_load_cut_short_keeps_the_last_complete_tables() -> TestResult {
    let connector = Arc::new(ScriptedConnector::default());
    let (first, first_link) = mock_link(agent_hello());
    first_link.send_snapshot(5, &["a", "b"]);
    connector.push(Ok(first));
    let (second, second_link) = mock_link(agent_hello());
    second_link.send_header(50, 2, None);
    connector.push(Ok(second));
    let session = start(Arc::clone(&connector)).await?;

    first_link.close(CloseInfo::Lost("reset".to_owned()));
    while connector.connects() < 2 {
        sleep(Duration::from_millis(50)).await;
    }
    sleep(Duration::from_millis(5)).await;
    // 任务表还没载完，又断了；这时才打开的界面仍看到上一份完整的表。
    second_link.close(CloseInfo::Lost("reset".to_owned()));
    sleep(Duration::from_millis(5)).await;
    let late = session.attach_wire();
    assert_eq!(snapshot_task_ids(&batch(&late).await?), ["a", "b"]);
    Ok(())
}

#[test]
fn nothing_is_encoded_while_no_interface_listens() {
    let hub = WireHub::default();
    assert!(hub.encode_event(&deleted_frame(6, "a").event).is_none());
}

#[tokio::test(start_paused = true)]
async fn retry_now_ends_the_backoff_wait() -> TestResult {
    let connector = Arc::new(ScriptedConnector::default());
    let (first, first_link) = mock_link(agent_hello());
    first_link.send_snapshot(5, &["a"]);
    connector.push(Ok(first));
    for _ in 0..6 {
        connector.push(Err(ConnectFailure::Retry("network down".to_owned())));
    }
    let session = start(Arc::clone(&connector)).await?;
    let stream = session.attach_wire();
    batch(&stream).await?;
    first_link.close(CloseInfo::Lost("reset".to_owned()));
    batch(&stream).await?;
    // 六次失败后，退避已到最长的 15 秒。
    while connector.connects() < 7 {
        sleep(Duration::from_millis(100)).await;
    }

    let (second, second_link) = mock_link(agent_hello());
    second_link.send_snapshot(9, &["a", "b"]);
    connector.push(Ok(second));
    let asked = Instant::now();
    session.retry_now();
    assert_eq!(snapshot_task_ids(&batch(&stream).await?), ["a", "b"]);
    assert_eq!(asked.elapsed(), Duration::ZERO);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn retry_now_abandons_an_attempt_that_hangs() -> TestResult {
    let connector = Arc::new(ScriptedConnector::default());
    let (first, first_link) = mock_link(agent_hello());
    first_link.send_snapshot(5, &["a"]);
    connector.push(Ok(first));
    connector.push_hang();
    let (second, second_link) = mock_link(agent_hello());
    second_link.send_snapshot(9, &["a", "b"]);
    connector.push(Ok(second));
    let session = start(Arc::clone(&connector)).await?;
    let stream = session.attach_wire();
    batch(&stream).await?;

    first_link.close(CloseInfo::Lost("network changed".to_owned()));
    batch(&stream).await?;
    sleep(Duration::from_secs(3)).await;
    assert_eq!(connector.connects(), 2, "the second attempt is hanging");
    let asked = Instant::now();
    session.retry_now();
    assert_eq!(snapshot_task_ids(&batch(&stream).await?), ["a", "b"]);
    assert_eq!(asked.elapsed(), Duration::ZERO);
    Ok(())
}

/// 导入一条链接，返回编号。
async fn import_one(session: &HostSession) -> TestResult<Value> {
    let params = json!({ "batches": [{ "common": {}, "items": [{ "url": "https://x/1" }] }] });
    Ok(invoke(session, "session.importStart", params).await?["importId"].clone())
}

#[tokio::test(start_paused = true)]
async fn a_new_import_is_known_to_streams_attached_right_after_it_starts() -> TestResult {
    let (session, _link) = single(&["a"]).await?;
    let import = import_one(&session).await?;
    // 不让出执行：后台任务还没有机会转发任何更新。
    let text = session
        .attach_wire()
        .next_batch()
        .now_or_never()
        .flatten()
        .ok_or("the import is not announced yet")?;
    let items: Vec<Value> = serde_json::from_str(&text)?;
    assert_eq!(items[0]["importId"], import);
    assert_eq!(
        items[0]["update"],
        json!({
            "kind": "progress",
            "progress": { "total": 1, "done": 0, "failed": 0, "retry": null },
        })
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_import_result_waits_for_the_interface_to_confirm_it() -> TestResult {
    let (session, link) = single(&["a"]).await?;
    link.recorder.reply(
        "daemon.task.createMany",
        Ok(json!({ "results": [{ "taskId": "t1" }] })),
    );
    // 导入结束时没有界面在听。
    let import = import_one(&session).await?;
    sleep(Duration::from_millis(5)).await;
    for _ in 0..2 {
        let rebuilt = session.attach_wire();
        let result = batch(&rebuilt).await?;
        assert_eq!(result.len(), 1);
        assert_eq!(result[0]["importId"], import);
        assert_eq!(result[0]["update"]["kind"], "finished");
        assert_eq!(snapshot_task_ids(&batch(&rebuilt).await?), ["a"]);
    }

    invoke(&session, "session.importAck", json!({ "importId": import })).await?;
    let later = session.attach_wire();
    assert_eq!(snapshot_task_ids(&batch(&later).await?), ["a"]);
    assert_ne!(import_one(&session).await?, import);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_dead_session_still_delivers_the_result_of_its_import() -> TestResult {
    let (session, link) = single(&["a"]).await?;
    // 结果无法确认：导入会退避重发，此时主机退出。
    link.recorder.reply(
        "daemon.task.createMany",
        Err(FluxError::transport("reply lost")),
    );
    let stream = session.attach_wire();
    batch(&stream).await?;
    let import = import_one(&session).await?;
    batch(&stream).await?;
    link.close(CloseInfo::ServiceQuit);

    let mut kinds = Vec::new();
    while let Some(items) = next(&stream).await? {
        for item in items {
            if item["t"] == "import" {
                assert_eq!(item["importId"], import);
                // 途中有几条进度取决于时机，这里只看结局。
                if item["update"]["kind"] != "progress" {
                    kinds.push(item["update"]["kind"].clone());
                }
            } else {
                kinds.push(item["t"].clone());
            }
        }
    }
    assert_eq!(kinds, ["fatal", "finished"]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_import_started_by_the_interface_reports_to_every_stream() -> TestResult {
    let (session, link) = single(&[]).await?;
    link.recorder.reply(
        "daemon.task.createMany",
        Ok(json!({ "results": [
            { "taskId": "t1" },
            { "error": { "code": "invalidArgument", "retryable": false, "field": "url" } },
        ] })),
    );
    let streams = [session.attach_wire(), session.attach_wire()];
    for stream in &streams {
        batch(stream).await?;
    }

    let started = invoke(
        &session,
        "session.importStart",
        json!({ "batches": [{
            "common": { "saveDir": "/data", "startPaused": true, "headers": null },
            "items": [{ "url": "https://x/1", "fileName": "one.bin", "nameIsHint": true }, { "url": "bad" }],
        }] }),
    )
    .await?;
    for stream in &streams {
        let finished = loop {
            let mut items = batch(stream).await?;
            if let Some(last) = items.pop()
                && last["update"]["kind"] == "finished"
            {
                break last;
            }
        };
        assert_eq!(finished["t"], "import");
        assert_eq!(finished["importId"], started["importId"]);
        let summary = &finished["update"]["summary"];
        assert_eq!(summary["succeeded"], 1);
        assert_eq!(summary["notSubmitted"], 0);
        assert_eq!(summary["firstError"]["code"], "invalidArgument");
        assert_eq!(summary["unfinished"], json!([1]));
    }

    let calls = link.recorder.calls();
    let (method, params) = calls.first().ok_or("nothing was submitted")?;
    assert_eq!(method, "daemon.task.createMany");
    assert_eq!(params["common"]["saveDir"], "/data");
    assert_eq!(params["common"]["startPaused"], true);
    assert_eq!(params["items"][0]["fileName"], "one.bin");
    assert_eq!(params["items"][0]["nameIsHint"], true);

    // 已结束的导入再取消没有作用，也不报错。
    let cancelled = invoke(
        &session,
        "session.importCancel",
        json!({ "importId": started["importId"] }),
    );
    assert_eq!(cancelled.await?, Value::Null);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn invoke_covers_session_methods_and_forwards_the_rest() -> TestResult {
    let (session, link) = single(&["a"]).await?;
    link.recorder
        .reply("daemon.task.get", Ok(json!({ "taskId": "a" })));
    assert_eq!(
        invoke(&session, "daemon.task.get", json!({ "taskId": "a" })).await?,
        json!({ "taskId": "a" })
    );
    // 旧主机的 `{ok: true}` 表示原地重新开始：编号不变。
    let again = json!({ "taskId": "a", "request": { "url": "https://x/a" } });
    assert_eq!(
        invoke(&session, "session.redownloadTask", again).await?,
        json!({ "taskId": "a" })
    );
    // 主机没有分类设置，就没有预测目录。
    let predicted = json!({ "fileName": "a.zip", "url": "https://x/a.zip" });
    assert_eq!(
        invoke(&session, "session.categorySaveDir", predicted).await?,
        Value::Null
    );

    let reached = link.recorder.calls().len();
    for (method, params) in [
        ("session.redownloadTask", Some(r#"{"taskId":"a"}"#)),
        ("session.importStart", None),
        ("session.unknown", None),
    ] {
        let (code, data) = failure(&session, method, params).await?;
        assert_eq!(code, ErrorCodeDto::InvalidArgument, "{method}");
        assert_eq!(data["dispatchNotDelivered"], true, "{method}");
    }
    assert_eq!(
        link.recorder.calls().len(),
        reached,
        "nothing reached the host"
    );
    Ok(())
}

/// `invoke` 失败时的错误码与协议错误数据。
async fn failure(
    session: &HostSession,
    method: &str,
    params: Option<&str>,
) -> TestResult<(ErrorCodeDto, Value)> {
    match session
        .invoke(method.to_owned(), params.map(str::to_owned))
        .await
    {
        Ok(result) => Err(format!("{method} succeeded: {result}").into()),
        Err(InvokeError::Failed { code, data, .. }) => Ok((code, serde_json::from_str(&data)?)),
    }
}

#[tokio::test(start_paused = true)]
async fn invoke_keeps_the_hosts_error_data_and_marks_requests_never_sent() -> TestResult {
    let (session, link) = single(&["a"]).await?;
    let mut refusal = RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)
        .with_reason(ErrorReason::SaveDirUnavailable)
        .confirm_dispatch_rejection();
    refusal.field = Some("saveDir".to_owned());
    link.recorder.refuse(
        "agent.link.dispatch",
        RpcErrorObject::application("no such directory", refusal.clone()),
    );
    assert_eq!(
        failure(&session, "agent.link.dispatch", Some("{}")).await?,
        (
            ErrorCodeDto::InvalidArgument,
            serde_json::to_value(&refusal)?
        )
    );

    // 断线后等不到连接：请求没有发出，可以放心重试。
    link.close(CloseInfo::Lost("reset".to_owned()));
    sleep(Duration::from_millis(5)).await;
    let (code, data) = failure(&session, "agent.link.dispatch", Some("{}")).await?;
    assert_eq!(code, ErrorCodeDto::Unavailable);
    assert_eq!(data["retryable"], true);
    assert_eq!(data["dispatchNotDelivered"], true);
    Ok(())
}
