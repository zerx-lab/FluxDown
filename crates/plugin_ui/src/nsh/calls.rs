//! 各种插件界面共用的宿主函数（`fluxdown.*`）。

use std::sync::Arc;

use fluxdown_protocol::{NAV_BUILTIN_TARGETS, plugin_route_id};
use fluxdown_ui_components::toast;
use gpui::{App, ClipboardItem};
use gpui_component::WindowExt as _;
use nsh_engine::HostCall;
use serde_json::{Value, json};

use crate::{
    PluginUiPort, ViewContainer,
    audit::{self, AuditEntry},
    desktop::is_allowed_method,
    portable::error_text,
};

/// 发起调用的视图。
#[derive(Clone)]
pub(crate) struct HostContext {
    pub identity: String,
    pub container: ViewContainer,
    pub port: Arc<dyn PluginUiPort>,
    /// 插件有 `desktop` 权限，可经 `fluxdown.call` 访问 agent。
    pub privileged: bool,
}

impl HostContext {
    /// 处理 `fluxdown.*`；不认识的调用原样交还。
    pub(crate) fn handle(&self, call: HostCall, cx: &mut App) -> Option<HostCall> {
        let text = |key: &str| {
            call.data()
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        match call.name() {
            "fluxdown.call" => {
                let method = text("method");
                let allowed = self.privileged && is_allowed_method(&method);
                let outcome = if allowed { "ok" } else { "denied" };
                self.audit("desktop.call", &method, outcome, cx);
                if !allowed {
                    call.reject(format!(
                        "fluxdown.call: `{method}` is not allowed; it needs the `desktop` permission and a daemon.* or agent.* method"
                    ));
                    return None;
                }
                let params = call.data().get("params").cloned().unwrap_or_default();
                self.forward(call, method, params, cx);
            }
            "fluxdown.invoke" => {
                let name = text("name");
                self.audit("desktop.invoke", &name, "ok", cx);
                let args = call.data().get("args").cloned().unwrap_or_default();
                let params = json!({ "identity": self.identity, "name": name, "args": args });
                self.forward(call, "daemon.plugin.invoke".to_owned(), params, cx);
            }
            "fluxdown.toast" => show_toast(&text("level"), text("text"), cx),
            "fluxdown.close" => {
                self.container.close(cx);
            }
            "fluxdown.navigate" => {
                let target = text("target");
                let result = route(&self.identity, &target)
                    .ok_or_else(|| "unknown target".to_owned())
                    .and_then(|route| crate::navigate(cx, &self.identity, &route));
                if let Err(message) = result {
                    log::warn!("plugin {} navigate to {target}: {message}", self.identity);
                }
            }
            "fluxdown.copy" => cx.write_to_clipboard(ClipboardItem::new_string(text("text"))),
            "fluxdown.openUrl" => {
                let url = text("url");
                if is_external_url(&url) {
                    cx.open_url(&url);
                } else {
                    log::warn!("plugin {} openUrl refused: {url}", self.identity);
                }
            }
            _ => return Some(call),
        }
        None
    }

    fn forward(&self, call: HostCall, method: String, params: Value, cx: &mut App) {
        let reply = self.port.call(method, params);
        cx.spawn(async move |_| {
            call.reply(reply.await.map_err(|error| error_text(&error)));
        })
        .detach();
    }

    fn audit(&self, action: &'static str, target: &str, outcome: &'static str, cx: &mut App) {
        audit::record(
            cx,
            AuditEntry::new(&self.identity, action, target, outcome, ""),
        );
    }
}

/// 契约里的跳转目标 → 主界面路由 id：内置页名，或本插件的 `view:<id>`。
pub(super) fn route(identity: &str, target: &str) -> Option<String> {
    if NAV_BUILTIN_TARGETS.contains(&target) {
        return Some(target.to_owned());
    }
    let view = target.strip_prefix("view:")?;
    (!view.is_empty()).then(|| plugin_route_id(identity, view))
}

pub(super) fn is_external_url(url: &str) -> bool {
    url.split_once(':').is_some_and(|(scheme, _)| {
        ["http", "https", "mailto"]
            .iter()
            .any(|allowed| scheme.eq_ignore_ascii_case(allowed))
    })
}

fn show_toast(level: &str, text: String, cx: &mut App) {
    let note = match level {
        "success" => toast::success(text),
        "warning" => toast::warning(text),
        "error" => toast::error(text),
        _ => toast::info(text),
    };
    let Some(handle) = cx.active_window() else {
        return;
    };
    if let Err(error) = handle.update(cx, |_, window, cx| window.push_notification(note, cx)) {
        log::warn!("plugin toast dropped: {error}");
    }
}
