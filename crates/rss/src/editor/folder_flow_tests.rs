//! 点一次「订阅」要依次授权、检查、保存；中途失败必须收回授权。
#![cfg(target_os = "macos")] // 目录来源只在 macOS 桌面开放。

use std::sync::{Arc, Mutex};

use fluxdown_protocol::{ApplicationErrorCode, RpcErrorData, method};
use fluxdown_ui_i18n::I18nCatalog;
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use gpui_component::Root;
use serde_json::{Value, json};

use super::{Auth, Editor, HostData};
use crate::{PortFuture, RssPort};

const INPUT: &str = "/tmp/lists";
const OUTPUT: &str = "/tmp/downloads";
const DEFAULT: &str = "/tmp/default";

struct Host {
    calls: Mutex<Vec<(&'static str, Value)>>,
    preview_error: &'static str,
}

impl Host {
    fn new(preview_error: &'static str) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::default(),
            preview_error,
        })
    }

    fn methods(&self) -> Vec<&'static str> {
        self.calls.lock().unwrap().iter().map(|c| c.0).collect()
    }
}

impl RssPort for Host {
    fn call(&self, method: &'static str, params: Value) -> PortFuture<Value> {
        let reply = match method {
            method::AGENT_SUBSCRIPTION_AUTHORIZE => {
                json!({"id": "grant", "path": params["path"], "saveDir": params["saveDir"]})
            }
            method::DAEMON_RSS_VALIDATE => json!({
                "url": params["url"], "feedTitle": "lists", "items": [], "error": self.preview_error
            }),
            _ => json!({}),
        };
        self.calls.lock().unwrap().push((method, params));
        Box::pin(async move { Ok(reply) })
    }

    fn image(&self, _: String, _: String, _: usize) -> PortFuture<Vec<u8>> {
        Box::pin(async { Err(RpcErrorData::new(ApplicationErrorCode::Unavailable, true)) })
    }
}

fn open<'a>(
    cx: &'a mut TestAppContext,
    host: &Arc<Host>,
    output: &'static str,
) -> (Entity<Editor>, &'a mut VisualTestContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        fluxdown_ui_theme::init(cx);
    });
    let port = host.clone();
    let mut editor = None;
    let (_, cx) = cx.add_window_view(|window, cx| {
        let catalog = I18nCatalog::load_embedded().unwrap();
        let translator = cx.new(|_| catalog.translator("zh"));
        let view = cx.new(|cx| {
            Editor::new(
                translator,
                port,
                None,
                HostData {
                    queues: vec![],
                    default_dir: DEFAULT.into(),
                    plugins: vec![],
                },
                window,
                cx,
            )
        });
        editor = Some(view.clone());
        Root::new(view, window, cx)
    });
    let editor = editor.unwrap();
    editor.update_in(cx, |this, window, cx| {
        this.url
            .update(cx, |input, cx| input.set_value(INPUT, window, cx));
        this.save_dir
            .update(cx, |input, cx| input.set_value(output, window, cx));
    });
    cx.run_until_parked();
    host.calls.lock().unwrap().clear();
    (editor, cx)
}

fn subscribe<'a>(
    cx: &'a mut TestAppContext,
    host: &Arc<Host>,
    output: &'static str,
) -> (Entity<Editor>, &'a mut VisualTestContext) {
    let (editor, cx) = open(cx, host, output);
    editor.update_in(cx, |this, window, cx| this.submit(window, cx));
    cx.run_until_parked();
    (editor, cx)
}

#[gpui::test]
fn one_click_authorizes_checks_and_saves(cx: &mut TestAppContext) {
    let host = Host::new("");
    let _ = subscribe(cx, &host, OUTPUT);
    assert_eq!(
        host.methods(),
        [
            method::AGENT_SUBSCRIPTION_AUTHORIZE,
            method::DAEMON_RSS_VALIDATE,
            method::DAEMON_RSS_CREATE_SOURCE,
        ]
    );
    let calls = host.calls.lock().unwrap();
    assert_eq!(calls[0].1, json!({"path": INPUT, "saveDir": OUTPUT}));
    assert_eq!(calls[2].1["saveDir"], OUTPUT);
}

#[gpui::test]
fn failed_check_returns_the_grant_and_saves_nothing(cx: &mut TestAppContext) {
    let host = Host::new("denied");
    let (editor, cx) = subscribe(cx, &host, OUTPUT);
    assert_eq!(
        host.methods(),
        [
            method::AGENT_SUBSCRIPTION_AUTHORIZE,
            method::DAEMON_RSS_VALIDATE,
            method::AGENT_SUBSCRIPTION_REVOKE,
        ]
    );
    assert_eq!(
        host.calls.lock().unwrap()[2].1,
        json!({"temporaryId": "grant"})
    );
    editor.read_with(cx, |this, cx| {
        assert!(this.error.is_some());
        assert!(this.folder_ready(cx), "the same paths can be retried");
    });
}

#[gpui::test]
fn overlapping_folders_never_request_access(cx: &mut TestAppContext) {
    let host = Host::new("");
    let (editor, cx) = subscribe(cx, &host, "/tmp");
    assert!(host.methods().is_empty());
    editor.read_with(cx, |this, cx| assert!(this.folders_overlap(cx)));
}

#[gpui::test]
fn empty_save_folder_uses_the_default_one(cx: &mut TestAppContext) {
    let host = Host::new("");
    let _ = subscribe(cx, &host, "");
    let calls = host.calls.lock().unwrap();
    assert_eq!(calls[0].1, json!({"path": INPUT, "saveDir": DEFAULT}));
    assert_eq!(calls[2].0, method::DAEMON_RSS_CREATE_SOURCE);
    assert_eq!(calls[2].1["saveDir"], DEFAULT);
}

#[gpui::test]
fn denied_anonymous_access_asks_for_a_login(cx: &mut TestAppContext) {
    let host = Host::new("remoteAuth");
    let (editor, cx) = open(cx, &host, "");
    editor.update_in(cx, |this, window, cx| {
        this.url.update(cx, |input, cx| {
            input.set_value("dav://127.0.0.1/", window, cx)
        });
    });
    cx.run_until_parked();
    editor.update_in(cx, |this, window, cx| this.validate(window, cx));
    cx.run_until_parked();
    editor.read_with(cx, |this, cx| {
        assert_eq!(this.directory.auth, Auth::Account);
        let expected = this.t("rssRemoteLoginRequired", cx).to_string();
        assert_eq!(this.error.as_deref(), Some(expected.as_str()));
    });
}

#[gpui::test]
fn preview_keeps_the_grant_for_the_following_subscribe(cx: &mut TestAppContext) {
    let host = Host::new("");
    let (editor, cx) = open(cx, &host, "");
    editor.update_in(cx, |this, window, cx| this.validate(window, cx));
    cx.run_until_parked();
    editor.read_with(cx, |this, _| assert!(this.preview.validated.is_some()));
    editor.update_in(cx, |this, window, cx| this.submit(window, cx));
    cx.run_until_parked();
    assert_eq!(
        host.methods(),
        [
            method::AGENT_SUBSCRIPTION_AUTHORIZE,
            method::DAEMON_RSS_VALIDATE,
            method::DAEMON_RSS_CREATE_SOURCE,
        ]
    );
}
