use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{Arc, Mutex},
};

use fluxdown_protocol::{
    PluginViewFrameDto, VIEW_CLOSE_REASON_REQUESTED, ViewEffect, ViewEventDto, ViewOp,
};
use fluxdown_ui_i18n::I18nCatalog;
use gpui::{AppContext as _, Entity, TestApp};
use serde_json::{Value, json};

use super::{PluginViewHost, dispatch_closed, dispatch_frame, install, resync_all};
use crate::{PluginUiPort, PortFuture, ViewContainer, nsh::SurfaceEvent, set_navigator};

fn tree(text: &str) -> Value {
    json!({
        "id": "root", "k": "stack", "p": {}, "c": [
            {"id": "root/0", "k": "text", "p": {"text": text}, "c": []}
        ]
    })
}
const PNG_1X1: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89\x00\x00\x00\x0bIDATx\x9cc\x60\x00\x02\x00\x00\x05\x00\x01\xa5\xf6\x45\x40\x00\x00\x00\x00IEND\xaeB\x60\x82";
const IMAGE_ID: &str = "12345678-1234-1234-1234-123456789abc";

fn image_tree() -> Value {
    json!({
        "id": "root", "k": "image",
        "p": {"src": format!("flux-image:{IMAGE_ID}"), "alt": "preview"},
        "c": []
    })
}

/// 记录全部调用；`view.open` 返回会话 `s1`，`view.snapshot` 返回 seq 4 的树。
#[derive(Default)]
struct MockPort {
    calls: Mutex<Vec<(String, Value)>>,
    session_exists: Mutex<bool>,
    /// `view.open` 的应答晚一拍（先让出一次执行权），用来模拟事件先于应答到达。
    slow_open: Mutex<bool>,
    event_fails: Mutex<bool>,
    image_failures_before_success: Mutex<usize>,
    image_tree: Mutex<bool>,
    image_ids: Mutex<Vec<String>>,
}

/// 第一次 poll 让出（并立即请求重新调度），第二次就绪。
struct YieldOnce(bool);

impl Future for YieldOnce {
    type Output = ();

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<()> {
        if self.0 {
            return std::task::Poll::Ready(());
        }
        self.0 = true;
        cx.waker().wake_by_ref();
        std::task::Poll::Pending
    }
}

impl MockPort {
    fn methods(&self) -> Vec<String> {
        self.calls
            .lock()
            .map(|calls| calls.iter().map(|(method, _)| method.clone()).collect())
            .unwrap_or_default()
    }

    fn count(&self, method: &str) -> usize {
        self.methods().iter().filter(|m| *m == method).count()
    }

    fn image_ids(&self) -> Vec<String> {
        self.image_ids
            .lock()
            .map(|ids| ids.clone())
            .unwrap_or_default()
    }
}

impl PluginUiPort for MockPort {
    fn call(&self, method: String, params: Value) -> PortFuture<Value> {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push((method.clone(), params));
        }
        let exists = self.session_exists.lock().map(|e| *e).unwrap_or(true);
        let slow = method == "daemon.plugin.view.open"
            && self.slow_open.lock().map(|slow| *slow).unwrap_or(false);
        let reply = match method.as_str() {
            "daemon.plugin.view.open" => Ok(json!({
                "session": "s1",
                "seq": 0,
                "tree": if self.image_tree.lock().map(|has_image| *has_image).unwrap_or(false) {
                    image_tree()
                } else {
                    tree("0")
                }
            })),
            "daemon.plugin.view.snapshot" if exists => Ok(json!({"seq": 4, "tree": tree("4")})),
            "daemon.plugin.view.snapshot" => Err(fluxdown_protocol::RpcErrorData::new(
                fluxdown_protocol::ApplicationErrorCode::InvalidArgument,
                false,
            )),
            "daemon.plugin.view.event" if self.event_fails.lock().is_ok_and(|fails| *fails) => {
                Err(fluxdown_protocol::RpcErrorData::new(
                    fluxdown_protocol::ApplicationErrorCode::Unavailable,
                    true,
                ))
            }
            _ => Ok(json!({})),
        };
        Box::pin(async move {
            if slow {
                YieldOnce(false).await;
            }
            reply
        })
    }
    fn image(&self, _session: String, id: String) -> PortFuture<Vec<u8>> {
        if let Ok(mut ids) = self.image_ids.lock() {
            ids.push(id);
        }
        let mut failures = self
            .image_failures_before_success
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *failures > 0 {
            *failures -= 1;
            Box::pin(async {
                Err(fluxdown_protocol::RpcErrorData::new(
                    fluxdown_protocol::ApplicationErrorCode::Unavailable,
                    true,
                ))
            })
        } else {
            Box::pin(async { Ok(PNG_1X1.to_vec()) })
        }
    }
}
fn frame(seq: u64, text: &str) -> PluginViewFrameDto {
    let mut set = serde_json::Map::new();
    set.insert("text".to_owned(), json!(text));
    PluginViewFrameDto {
        session: "s1".to_owned(),
        seq,
        ops: vec![ViewOp::Props {
            id: "root/0".to_owned(),
            set,
            unset: Vec::new(),
        }],
        effects: Vec::new(),
    }
}

fn text_of(host: &PluginViewHost) -> String {
    host.tree()
        .and_then(|tree| tree.c.first())
        .and_then(|node| node.p.get("text"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

fn setup() -> (TestApp, Arc<MockPort>, Entity<PluginViewHost>) {
    setup_with(ViewContainer::default())
}

fn setup_with(container: ViewContainer) -> (TestApp, Arc<MockPort>, Entity<PluginViewHost>) {
    let (mut app, port, host) = unopened(container);
    app.update(|cx| host.update(cx, |host, cx| host.activate(cx)));
    app.run_until_parked();
    (app, port, host)
}

/// 只创建宿主，不 `activate`（测试自行控制 open 与事件的先后）。
fn unopened(container: ViewContainer) -> (TestApp, Arc<MockPort>, Entity<PluginViewHost>) {
    let port = Arc::new(MockPort {
        session_exists: Mutex::new(true),
        ..MockPort::default()
    });
    unopened_with_port(container, port)
}

fn unopened_with_port(
    container: ViewContainer,
    port: Arc<MockPort>,
) -> (TestApp, Arc<MockPort>, Entity<PluginViewHost>) {
    let mut app = TestApp::new();
    let host = app.update(|cx| {
        let catalog = I18nCatalog::load_embedded().expect("embedded translations");
        let translator = cx.new(|_| catalog.translator("en"));
        install(cx, port.clone(), translator.clone());
        let port: Arc<dyn PluginUiPort> = port.clone();
        cx.new(|cx| {
            PluginViewHost::new(
                "t@p".to_owned(),
                "main".to_owned(),
                None,
                container,
                port,
                translator,
                cx,
            )
        })
    });
    (app, port, host)
}

/// 打开一个带图片的会话并取一次图。
fn image_request(failures: usize, id: &str) -> (Arc<MockPort>, Result<String, String>) {
    let port = Arc::new(MockPort {
        session_exists: Mutex::new(true),
        image_failures_before_success: Mutex::new(failures),
        image_tree: Mutex::new(true),
        ..MockPort::default()
    });
    let (mut app, port, host) = unopened_with_port(ViewContainer::default(), port);
    app.update(|cx| host.update(cx, |host, cx| host.activate(cx)));
    app.run_until_parked();
    let result = Rc::new(RefCell::new(None));
    let slot = result.clone();
    app.update(|cx| {
        let image = host.update(cx, |host, cx| host.load_image(id.to_owned(), cx));
        cx.spawn(async move |_| {
            slot.replace(Some(image.await));
        })
        .detach();
    });
    app.run_until_parked();
    let result = result.borrow_mut().take().expect("finished");
    (port, result)
}

#[test]
fn an_image_shown_by_the_view_is_returned_as_a_data_url() {
    let (port, result) = image_request(0, IMAGE_ID);
    assert_eq!(port.image_ids(), [IMAGE_ID]);
    let url = result.expect("loaded");
    assert!(
        url.starts_with("data:image/png;base64,iVBORw0KGgo"),
        "{url}"
    );
}

#[test]
fn image_failures_go_back_to_the_renderer_without_a_host_retry() {
    let (port, result) = image_request(usize::MAX, IMAGE_ID);
    assert!(result.is_err());
    assert_eq!(port.image_ids().len(), 1);
}

#[test]
fn images_the_view_does_not_show_are_never_requested() {
    let (port, result) = image_request(0, "ffffffff-1234-1234-1234-123456789abc");
    assert!(result.is_err());
    assert!(port.image_ids().is_empty());
}

#[test]
fn a_failed_event_keeps_the_tree_revision_and_shows_a_banner() {
    let (mut app, port, host) = setup();
    let before = app.update(|cx| host.read(cx).frame(cx)).expect("frame");
    *port.event_fails.lock().expect("flag") = true;
    app.update(|cx| {
        host.update(cx, |host, cx| {
            let press = ViewEventDto {
                kind: "press".to_owned(),
                value: None,
                key: None,
                action: None,
            };
            host.send_event("root/0", press, cx);
        })
    });
    app.run_until_parked();
    let after = app.update(|cx| host.read(cx).frame(cx)).expect("frame");
    assert!(before["banner"].is_null());
    assert!(after["banner"].is_string(), "{after}");
    assert_eq!(after["revision"], before["revision"]);

    app.update(|cx| dispatch_frame(frame(1, "1"), cx));
    let next = app.update(|cx| host.read(cx).frame(cx)).expect("frame");
    assert!(next["banner"].is_null());
    assert_ne!(next["revision"], before["revision"]);
}

#[test]
fn a_crashed_renderer_closes_its_daemon_session() {
    let (mut app, port, host) = setup();
    app.update(|cx| {
        host.update(cx, |host, cx| {
            host.on_surface_event(SurfaceEvent::Failed("trap".to_owned()), cx);
        })
    });
    app.run_until_parked();
    assert_eq!(port.count("daemon.plugin.view.close"), 1);
    app.update(|cx| assert_eq!(host.read(cx).session(), None));
}

#[test]
fn frames_apply_in_order_and_a_gap_fetches_a_snapshot() {
    let (mut app, port, host) = setup();
    app.update(|cx| {
        let host = host.read(cx);
        assert_eq!(host.session(), Some("s1"));
        assert_eq!(host.seq(), 0);
        assert_eq!(text_of(host), "0");
    });

    app.update(|cx| dispatch_frame(frame(1, "1"), cx));
    app.update(|cx| dispatch_frame(frame(2, "2"), cx));
    app.run_until_parked();
    app.update(|cx| {
        assert_eq!(host.read(cx).seq(), 2);
        assert_eq!(text_of(host.read(cx)), "2");
    });
    assert_eq!(port.count("daemon.plugin.view.snapshot"), 0);

    // 重复帧被忽略。
    app.update(|cx| dispatch_frame(frame(2, "dup"), cx));
    app.update(|cx| assert_eq!(text_of(host.read(cx)), "2"));

    // seq 跳到 4：重取 snapshot，树与序号追平。
    app.update(|cx| dispatch_frame(frame(4, "gap"), cx));
    app.run_until_parked();
    assert_eq!(port.count("daemon.plugin.view.snapshot"), 1);
    app.update(|cx| {
        assert_eq!(host.read(cx).seq(), 4);
        assert_eq!(text_of(host.read(cx)), "4");
    });
}

#[test]
fn frames_for_other_sessions_are_ignored() {
    let (mut app, _port, host) = setup();
    let mut other = frame(1, "x");
    other.session = "other".to_owned();
    app.update(|cx| dispatch_frame(other, cx));
    app.update(|cx| assert_eq!(host.read(cx).seq(), 0));
}

#[test]
fn closed_session_is_marked_and_reopen_opens_a_new_one() {
    let (mut app, port, host) = setup();
    app.update(|cx| dispatch_closed("s1", "pluginUnloaded", cx));
    app.update(|cx| {
        assert!(host.read(cx).is_closed());
        assert_eq!(host.read(cx).session(), None);
    });
    app.update(|cx| host.update(cx, |host, cx| host.activate(cx)));
    app.run_until_parked();
    assert_eq!(port.count("daemon.plugin.view.open"), 2);
    app.update(|cx| assert!(!host.read(cx).is_closed()));
}

/// 记录跳转请求 `(identity, route)`；`fail` 为真时模拟目标不存在。
fn install_navigator(app: &mut TestApp, fail: bool) -> Rc<RefCell<Vec<(String, String)>>> {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let recorder = seen.clone();
    app.update(|cx| {
        set_navigator(
            cx,
            Rc::new(move |identity, route, _| {
                recorder
                    .borrow_mut()
                    .push((identity.to_owned(), route.to_owned()));
                if fail {
                    Err("missing".to_owned())
                } else {
                    Ok(())
                }
            }),
        );
    });
    seen
}

fn navigate_frame(seq: u64, target: &str) -> PluginViewFrameDto {
    PluginViewFrameDto {
        session: "s1".to_owned(),
        seq,
        ops: Vec::new(),
        effects: vec![
            ViewEffect::Unknown,
            ViewEffect::Navigate {
                target: target.to_owned(),
            },
        ],
    }
}

#[test]
fn effects_only_frame_navigates_without_touching_tree_or_seq() {
    let (mut app, port, host) = setup();
    let seen = install_navigator(&mut app, false);

    // 动作帧沿用会话当前序号（0），不改树、不触发 snapshot。
    app.update(|cx| dispatch_frame(navigate_frame(0, "downloads"), cx));
    app.run_until_parked();
    assert_eq!(*seen.borrow(), [("t@p".to_owned(), "downloads".to_owned())]);
    app.update(|cx| {
        assert_eq!(host.read(cx).seq(), 0);
        assert_eq!(text_of(host.read(cx)), "0");
    });
    assert_eq!(port.count("daemon.plugin.view.snapshot"), 0);

    // 带 ops 的下一帧：动作先执行，ops 仍按序号规则应用。
    let mut next = frame(1, "1");
    next.effects = vec![ViewEffect::Navigate {
        target: "plugin:t@p:dash".to_owned(),
    }];
    app.update(|cx| dispatch_frame(next, cx));
    assert_eq!(seen.borrow().len(), 2);
    assert_eq!(seen.borrow()[1].1, "plugin:t@p:dash");
    app.update(|cx| {
        assert_eq!(host.read(cx).seq(), 1);
        assert_eq!(text_of(host.read(cx)), "1");
    });
}

#[test]
fn failed_navigation_and_foreign_sessions_are_ignored() {
    let (mut app, _port, host) = setup();
    let seen = install_navigator(&mut app, true);
    app.update(|cx| dispatch_frame(navigate_frame(0, "rss"), cx));
    assert_eq!(seen.borrow().len(), 1);
    app.update(|cx| assert_eq!(host.read(cx).seq(), 0));

    let mut other = navigate_frame(0, "rss");
    other.session = "other".to_owned();
    app.update(|cx| dispatch_frame(other, cx));
    assert_eq!(seen.borrow().len(), 1);
}

#[test]
fn requested_close_closes_a_closable_container() {
    let closes = Rc::new(Cell::new(0_u32));
    let counter = closes.clone();
    let container = ViewContainer::closable(move |_| counter.set(counter.get() + 1));
    let (mut app, _port, host) = setup_with(container);

    app.update(|cx| dispatch_closed("s1", VIEW_CLOSE_REASON_REQUESTED, cx));
    assert_eq!(closes.get(), 1);
    app.update(|cx| {
        // 容器会随之关闭，不显示「已结束」。
        assert!(!host.read(cx).is_closed());
        assert_eq!(host.read(cx).session(), None);
    });

    // 其他原因（插件卸载等）仍显示已结束态，不动容器。
    let (mut app, _port, host) = setup_with(ViewContainer::closable({
        let counter = closes.clone();
        move |_| counter.set(counter.get() + 1)
    }));
    app.update(|cx| dispatch_closed("s1", "pluginUnloaded", cx));
    assert_eq!(closes.get(), 1);
    app.update(|cx| assert!(host.read(cx).is_closed()));
}

#[test]
fn requested_close_without_a_container_shows_the_closed_state() {
    let (mut app, _port, host) = setup();
    app.update(|cx| dispatch_closed("s1", VIEW_CLOSE_REASON_REQUESTED, cx));
    app.update(|cx| {
        assert!(host.read(cx).is_closed());
        assert_eq!(host.read(cx).session(), None);
    });
}

#[test]
fn actions_arriving_before_the_open_reply_run_once_the_session_registers() {
    let closes = Rc::new(Cell::new(0_u32));
    let counter = closes.clone();
    let (mut app, port, host) = unopened(ViewContainer::closable(move |_| {
        counter.set(counter.get() + 1);
    }));
    if let Ok(mut slow) = port.slow_open.lock() {
        *slow = true;
    }
    let seen = install_navigator(&mut app, false);
    // 插件在 init 里 navigate + close：事件先于 open 应答到达（同一轮里 open 尚未完成）。
    app.update(|cx| {
        host.update(cx, |host, cx| host.activate(cx));
        dispatch_frame(navigate_frame(0, "downloads"), cx);
        dispatch_closed("s1", VIEW_CLOSE_REASON_REQUESTED, cx);
        // 应答尚未到达：会话未登记，动作只被缓存。
        assert_eq!(host.read(cx).session(), None);
        assert!(seen.borrow().is_empty());
        assert_eq!(closes.get(), 0);
    });
    app.run_until_parked();
    assert_eq!(*seen.borrow(), [("t@p".to_owned(), "downloads".to_owned())]);
    assert_eq!(closes.get(), 1);
    app.update(|cx| assert_eq!(host.read(cx).session(), None));
}

#[test]
fn actions_for_unknown_sessions_are_not_kept_without_an_open_in_flight() {
    let closes = Rc::new(Cell::new(0_u32));
    let counter = closes.clone();
    let (mut app, _port, host) = unopened(ViewContainer::closable(move |_| {
        counter.set(counter.get() + 1);
    }));
    // 没有进行中的 open：别的客户端会话的关闭事件不缓存，之后同名会话登记也不受影响。
    app.update(|cx| dispatch_closed("s1", VIEW_CLOSE_REASON_REQUESTED, cx));
    app.update(|cx| host.update(cx, |host, cx| host.activate(cx)));
    app.run_until_parked();
    assert_eq!(closes.get(), 0);
    app.update(|cx| assert_eq!(host.read(cx).session(), Some("s1")));
}

#[test]
fn resync_all_reopens_sessions_the_daemon_no_longer_has() {
    let (mut app, port, host) = setup();
    app.update(resync_all);
    app.run_until_parked();
    assert_eq!(port.count("daemon.plugin.view.snapshot"), 1);
    app.update(|cx| assert_eq!(host.read(cx).seq(), 4));

    if let Ok(mut exists) = port.session_exists.lock() {
        *exists = false;
    }
    app.update(resync_all);
    app.run_until_parked();
    assert_eq!(port.count("daemon.plugin.view.open"), 2);
    app.update(|cx| {
        assert_eq!(host.read(cx).seq(), 0);
        assert_eq!(text_of(host.read(cx)), "0");
    });
}

#[test]
fn releasing_the_host_closes_the_session() {
    let (mut app, port, host) = setup();
    drop(host);
    // 释放在下一次 effect flush 时执行。
    app.update(|_| ());
    app.run_until_parked();
    assert_eq!(port.count("daemon.plugin.view.close"), 1);
}
