//! 插件自带的 NSH 应用（`contributes.views[].nsh`）。

use std::{path::Path, rc::Rc};

use fluxdown_ui_i18n::Translator;
use gpui::{
    AnyView, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, Window, div,
};
use gpui_component::{
    Sizable as _,
    alert::Alert,
    button::{Button, ButtonVariants as _},
    spinner::Spinner,
};
use nsh_engine::Capabilities;
use serde_json::{Map, Value, json};

use super::{HostContext, NshSurface, SurfaceEvent, SurfaceSpec, package};
use crate::{
    PluginScriptHost, PluginUiError, PluginWindowSpec, ViewContainer,
    audit::{self, AuditEntry},
    grant, load_failure_view,
};

enum State {
    Loading,
    Ready(package::LoadedApp),
    Running(Entity<NshSurface>),
    Failed(String),
}

/// 承载一个插件 NSH 应用：取文件、运行、出错时给出重新打开按钮。
pub(crate) struct AppHost {
    spec: PluginWindowSpec,
    task_id: Option<String>,
    context: HostContext,
    data_dir: std::path::PathBuf,
    translator: Option<Entity<Translator>>,
    /// 本机能力（文件、剪贴板读取）已放开：有 `desktop` 权限，且运行的是本机已授权的插件。
    trusted: bool,
    state: State,
}

/// 创建插件 NSH 应用的视图并开始加载。
pub(crate) fn app_view(
    spec: PluginWindowSpec,
    task_id: Option<String>,
    container: ViewContainer,
    cx: &mut App,
) -> AnyView {
    let Some(host) = cx.try_global::<PluginScriptHost>() else {
        return load_failure_view(
            &PluginUiError::Runtime("plugin UI host is not initialized".to_owned()),
            cx,
        );
    };
    let context = HostContext {
        identity: spec.identity.clone(),
        container,
        port: host.port.clone(),
        privileged: spec.privileged,
    };
    let data_dir = grant::data_dir(&host.data_root, &spec.identity).join("nsh");
    let translator = host.translator.clone();
    cx.new(|cx| {
        let mut this = AppHost {
            spec,
            task_id,
            context,
            data_dir,
            translator,
            trusted: false,
            state: State::Loading,
        };
        this.load(cx);
        this
    })
    .into()
}

impl AppHost {
    fn load(&mut self, cx: &mut Context<Self>) {
        self.state = State::Loading;
        cx.notify();
        let spec = self.spec.clone();
        let port = self.context.port.clone();
        // 视图 id 可能来自远端主机；编码后不会离开 `packages`。
        let cache = grant::data_dir(&self.data_dir.join("packages"), &spec.view_id);
        cx.spawn(async move |this, cx| {
            let loaded = package::load(spec, port, cache, cx).await;
            if this
                .update(cx, |host, cx| {
                    host.state = match loaded {
                        Ok(app) => State::Ready(app),
                        Err(message) => {
                            host.record("error", &message, cx);
                            State::Failed(message)
                        }
                    };
                    cx.notify();
                })
                .is_err()
            {
                log::debug!("plugin app view released before its files were read");
            }
        })
        .detach();
    }

    fn start(
        &mut self,
        app: package::LoadedApp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> State {
        self.trusted = self.spec.privileged && app.local;
        let capabilities = match capabilities(&self.spec, self.trusted) {
            Ok(capabilities) => capabilities,
            Err(message) => return State::Failed(message),
        };
        self.record("ok", "", cx);
        let weak = cx.weak_entity();
        let surface = NshSurface::new(
            SurfaceSpec {
                app_id: format!(
                    "com.fluxdown.plugin.{}",
                    grant::data_dir(Path::new(""), &self.spec.identity).display()
                ),
                code: app.code,
                assets: Some(app.assets),
                data_dir: Some(self.data_dir.join("data")),
                capabilities,
                params: self.params(),
            },
            self.translator.clone(),
            Rc::new(move |event, cx| {
                if let Err(error) = weak.update(cx, |host, cx| host.on_event(event, cx)) {
                    log::debug!("plugin app view released before its event ran: {error:#}");
                }
            }),
            window,
            cx,
        );
        State::Running(surface)
    }

    fn params(&self) -> Map<String, Value> {
        let mut params = Map::new();
        params.insert("mode".to_owned(), "app".into());
        params.insert("identity".to_owned(), self.spec.identity.clone().into());
        params.insert("view".to_owned(), self.spec.view_id.clone().into());
        params.insert("taskId".to_owned(), json!(self.task_id));
        params.insert(
            "closable".to_owned(),
            self.context.container.can_close().into(),
        );
        params.insert("routes".to_owned(), json!(self.spec.routes));
        params.insert("privileged".to_owned(), self.spec.privileged.into());
        params
    }

    fn on_event(&mut self, event: SurfaceEvent, cx: &mut Context<Self>) {
        match event {
            SurfaceEvent::Call(call) => {
                if let Some(call) = self.context.handle(call, cx) {
                    let message = format!("{} is not available here", call.name());
                    call.reject(message);
                }
            }
            SurfaceEvent::Failed(message) => {
                self.record("error", &message, cx);
                self.state = State::Failed(message);
                cx.notify();
            }
        }
    }

    fn record(&self, outcome: &'static str, message: &str, cx: &mut App) {
        let hosts = &self.spec.entry.network_hosts;
        let mut detail = if self.trusted {
            grant::summary(hosts)
        } else if hosts.is_empty() {
            "network:none".to_owned()
        } else {
            format!("network:{}", hosts.join(","))
        };
        if !message.is_empty() {
            detail = format!("{detail}; {message}");
        }
        let target = format!("{}/{}", self.spec.view_id, self.spec.entry.entry);
        audit::record(
            cx,
            AuditEntry::new(&self.spec.identity, "desktop.load", target, outcome, detail),
        );
    }

    fn text(&self, key: &str, cx: &App) -> String {
        self.translator.as_ref().map_or_else(
            || key.to_owned(),
            |translator| translator.read(cx).text(key).to_owned(),
        )
    }
}

impl Render for AppHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let State::Ready(_) = self.state
            && let State::Ready(app) = std::mem::replace(&mut self.state, State::Loading)
        {
            self.state = self.start(app, window, cx);
        }
        let gap = fluxdown_ui_theme::active_theme(cx).tokens().spacing.sm;
        let root = div().size_full().min_w_0();
        match &self.state {
            State::Loading | State::Ready(_) => root
                .flex()
                .items_center()
                .justify_center()
                .gap(gap)
                .child(Spinner::new().small())
                .child(self.text("pluginViewLoading", cx)),
            State::Running(surface) => root.child(surface.clone()),
            State::Failed(message) => root
                .flex()
                .flex_col()
                .items_start()
                .p(gap)
                .gap(gap)
                .child(
                    Alert::error("plugin-app-failure", message.clone())
                        .title(self.text("pluginWindowLoadFailed", cx))
                        .w_full(),
                )
                .child(
                    Button::new("plugin-app-reopen")
                        .label(self.text("pluginViewReopen", cx))
                        .primary()
                        .on_click(cx.listener(|host, _, _, cx| host.load(cx))),
                ),
        }
    }
}

/// 应用可用的能力：联网到声明过的主机、调用宿主函数；`trusted` 时另可读写文件与剪贴板。
/// 进程始终不开放：NSH 只能逐个授权可执行文件。
pub(super) fn capabilities(spec: &PluginWindowSpec, trusted: bool) -> Result<Capabilities, String> {
    let hosts: Vec<String> = spec
        .entry
        .network_hosts
        .iter()
        .map(|host| url_host(host))
        .collect();
    let mut value = json!({
        "host": ["fluxdown.*"],
        "network": { "hosts": hosts },
        "openUrl": { "schemes": ["http", "https", "mailto"] },
        "audio": true,
    });
    if trusted {
        let roots: Vec<String> = grant::filesystem_roots()
            .into_iter()
            .map(|root| root.display().to_string())
            .collect();
        value["fs"] = json!({ "read": roots, "write": roots });
        value["clipboard"] = true.into();
        value["homeDir"] = true.into();
        value["picker"] = true.into();
    }
    Capabilities::from_json(&value)
}

/// manifest 的 IPv6 主机不带方括号；NSH 按 URL 里的写法（`[::1]`）比对。
fn url_host(host: &str) -> String {
    match host.parse::<std::net::Ipv6Addr>() {
        Ok(address) => format!("[{address}]"),
        Err(_) => host.to_owned(),
    }
}
