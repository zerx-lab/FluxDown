//! 可移植视图宿主：一个视图会话对应一个 `PluginViewHost` 实体。
//!
//! 会话由 daemon 持有；本实体只缓存最新的树与序号，帧不连续时用 snapshot 追平。画面由内置的
//! NSH 应用（`packages/plugin-ui/portable.tsx`）渲染：每次变化把整棵树发给它，用户操作由它发回。

use std::{rc::Rc, sync::Arc};

use base64::Engine as _;
use fluxdown_protocol::{
    PluginFailureDetail, PluginViewEventParams, PluginViewFrameDto, PluginViewOpenParams,
    PluginViewOpenedDto, PluginViewSnapshotDto, VIEW_CLOSE_REASON_REQUESTED, ViewEffect,
    ViewEventDto, ViewNode, apply_view_ops,
};
use fluxdown_ui_i18n::Translator;
use gpui::{
    App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    Styled as _, Task, Window, div,
};
use gpui_component::{
    Sizable as _,
    button::{Button, ButtonVariants as _},
    spinner::Spinner,
};
use nsh_engine::Capabilities;
use serde_json::{Map, Value, json};

use super::PortableSessions;
use crate::{
    PluginUiPort, PortFuture, ViewContainer,
    nsh::{HostContext, NshSurface, SurfaceEvent, SurfaceSpec},
};

/// 渲染应用（`packages/plugin-ui/scripts/build-desktop.ts` 生成，勿手改）。
const RENDERER: &str = include_str!("../../assets/portable.js");

const IMAGE_MAX_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// 已创建，尚未 `activate`。
    Idle,
    /// `view.open` 进行中。
    Opening,
    Open,
    /// 会话已结束（daemon 关闭 / 插件卸载 / 丢失），等待用户重新打开。
    Closed,
}

pub struct PluginViewHost {
    identity: String,
    view: String,
    task_id: Option<String>,
    container: ViewContainer,
    port: Arc<dyn PluginUiPort>,
    translator: Entity<Translator>,
    locale: String,
    phase: Phase,
    session: Option<String>,
    seq: u64,
    tree: Option<ViewNode>,
    /// 每次发给渲染应用的画面 +1。
    revision: u64,
    error: Option<String>,
    /// 渲染应用；每个会话一个，首次渲染时创建。
    surface: Option<Entity<NshSurface>>,
    resyncing: bool,
}

impl PluginViewHost {
    /// 只创建实体，不开会话；需要显示时调用 [`Self::activate`]。
    pub fn new(
        identity: String,
        view: String,
        task_id: Option<String>,
        container: ViewContainer,
        port: Arc<dyn PluginUiPort>,
        translator: Entity<Translator>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.on_release(|host: &mut Self, cx: &mut App| host.close_session(cx))
            .detach();
        cx.observe(&translator, |this, _, cx| this.sync_locale(cx))
            .detach();
        Self {
            container,
            identity,
            view,
            task_id,
            port,
            translator,
            locale: String::new(),
            phase: Phase::Idle,
            session: None,
            seq: 0,
            tree: None,
            revision: 0,
            error: None,
            surface: None,
            resyncing: false,
        }
    }

    pub fn identity(&self) -> &str {
        &self.identity
    }

    pub fn view_id(&self) -> &str {
        &self.view
    }

    pub fn session(&self) -> Option<&str> {
        self.session.as_deref()
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn tree(&self) -> Option<&ViewNode> {
        self.tree.as_ref()
    }

    pub fn is_closed(&self) -> bool {
        self.phase == Phase::Closed
    }

    /// 打开（或重新打开）会话：`daemon.plugin.view.open`。
    pub fn activate(&mut self, cx: &mut Context<Self>) {
        if matches!(self.phase, Phase::Opening) {
            return;
        }
        self.forget_session(cx);
        self.phase = Phase::Opening;
        self.error = None;
        self.tree = None;
        self.seq = 0;
        let locale = self.translator.read(cx).locale().to_owned();
        self.locale.clone_from(&locale);
        let params = PluginViewOpenParams {
            identity: self.identity.clone(),
            view: self.view.clone(),
            props: Value::Object(serde_json::Map::new()),
            task_id: self.task_id.clone(),
            locale: (!locale.is_empty()).then_some(locale),
        };
        let call = self.call("daemon.plugin.view.open", serde_json::to_value(&params));
        // open 进行中缓存未知会话的动作：插件在 init 里 close / navigate 的事件可能先于应答到达。
        PortableSessions::begin_open(cx);
        cx.spawn(async move |this, cx| {
            let result = decode!(call.await, PluginViewOpenedDto);
            if this
                .update(cx, |host, cx| host.on_opened(result, cx))
                .is_err()
            {
                log::debug!("plugin view host released before open finished");
            }
            cx.update(PortableSessions::end_open);
        })
        .detach();
        cx.notify();
    }

    fn on_opened(&mut self, result: Result<PluginViewOpenedDto, String>, cx: &mut Context<Self>) {
        match result {
            Ok(opened) => {
                self.phase = Phase::Open;
                self.session = Some(opened.session.clone());
                self.seq = opened.seq;
                self.tree = Some(opened.tree);
                self.after_tree_change(cx);
                let early = PortableSessions::register(opened.session, cx.weak_entity(), cx);
                if let Some(early) = early {
                    self.apply_early(early, cx);
                }
                self.sync_locale(cx);
            }
            Err(message) => {
                self.phase = Phase::Closed;
                self.error = Some(message);
            }
        }
        cx.notify();
    }

    fn sync_locale(&mut self, cx: &mut Context<Self>) {
        let locale = self.translator.read(cx).locale();
        if locale == self.locale || self.phase != Phase::Open {
            return;
        }
        let Some(session) = self.session.clone() else {
            return;
        };
        self.locale = locale.to_owned();
        let call = self.call(
            "daemon.plugin.view.setLocale",
            Ok(serde_json::json!({ "session": session, "locale": self.locale })),
        );
        cx.spawn(async move |this, cx| {
            if let Err(error) = call.await
                && this
                    .update(cx, |host, cx| {
                        if host.session.as_deref() == Some(session.as_str()) {
                            host.show_error(&error, cx);
                        }
                    })
                    .is_err()
            {
                log::debug!("plugin view host released before locale update finished");
            }
        })
        .detach();
    }

    /// 执行 open 应答前已到达的动作：先动作、后关闭（与 daemon 发出的先后一致）。
    fn apply_early(&mut self, early: super::EarlyActions, cx: &mut Context<Self>) {
        for effect in &early.effects {
            self.run_effect(effect, cx);
        }
        if let Some(reason) = early.closed {
            self.mark_closed(&reason, cx);
        }
    }

    /// 应用 daemon 推来的帧。
    pub(super) fn apply_frame(&mut self, frame: PluginViewFrameDto, cx: &mut Context<Self>) {
        if self.session.as_deref() != Some(frame.session.as_str()) || self.tree.is_none() {
            return;
        }
        // 动作先于 ops 执行，且不受序号判定影响：动作帧沿用会话当前序号。
        for effect in &frame.effects {
            self.run_effect(effect, cx);
        }
        if frame.seq <= self.seq {
            return;
        }
        if frame.seq != self.seq + 1 {
            self.resync(false, cx);
            return;
        }
        let applied = match self.tree.as_mut() {
            Some(tree) => apply_view_ops(tree, &frame.ops),
            None => return,
        };
        match applied {
            Ok(()) => {
                self.seq = frame.seq;
                self.after_tree_change(cx);
                cx.notify();
            }
            Err(error) => {
                log::warn!("plugin view frame rejected: {error}");
                self.resync(false, cx);
            }
        }
    }

    /// 执行 daemon 随帧下发的宿主动作。
    fn run_effect(&self, effect: &ViewEffect, cx: &mut App) {
        match effect {
            ViewEffect::Navigate { target } => {
                // 插件那边 `ctx.navigate()` 已成功返回，这里失败只能留在日志里，用 warn 便于诊断。
                if let Err(message) = crate::navigate(cx, &self.identity, target) {
                    log::warn!(
                        "plugin view {}/{} navigate to {target} ignored: {message}",
                        self.identity,
                        self.view
                    );
                }
            }
            ViewEffect::Unknown => log::debug!(
                "plugin view {}/{} sent an action this client does not support",
                self.identity,
                self.view
            ),
        }
    }

    /// 重取 snapshot。`reopen_if_missing`：会话已不存在时重新 open（agent 重连后）。
    pub(super) fn resync(&mut self, reopen_if_missing: bool, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        if self.resyncing {
            return;
        }
        self.resyncing = true;
        let call = self.call(
            "daemon.plugin.view.snapshot",
            Ok(json!({ "session": session })),
        );
        cx.spawn(async move |this, cx| {
            let result = decode!(call.await, PluginViewSnapshotDto);
            if this
                .update(cx, |host, cx| {
                    host.resyncing = false;
                    match result {
                        Ok(snapshot) => {
                            host.seq = snapshot.seq;
                            host.tree = Some(snapshot.tree);
                            host.after_tree_change(cx);
                            cx.notify();
                        }
                        Err(message) if reopen_if_missing => {
                            log::debug!("plugin view session lost, reopening: {message}");
                            host.phase = Phase::Closed;
                            host.activate(cx);
                        }
                        Err(message) => host.on_session_lost(message, cx),
                    }
                })
                .is_err()
            {
                log::debug!("plugin view host released before resync finished");
            }
        })
        .detach();
    }

    fn on_session_lost(&mut self, message: String, cx: &mut Context<Self>) {
        self.forget_session(cx);
        self.phase = Phase::Closed;
        self.error = Some(message);
        cx.notify();
    }

    /// daemon 宣布会话结束：显示「已结束」与重新打开按钮。
    pub(super) fn mark_closed(&mut self, reason: &str, cx: &mut Context<Self>) {
        self.forget_session(cx);
        log::debug!(
            "plugin view {}/{} closed: {reason}",
            self.identity,
            self.view
        );
        // 插件主动请求关闭（`ctx.close()`）且承载容器可关闭：直接关容器，不显示「已结束」。
        if reason == VIEW_CLOSE_REASON_REQUESTED && self.container.close(cx) {
            return;
        }
        self.phase = Phase::Closed;
        self.error = None;
        cx.notify();
    }

    fn forget_session(&mut self, cx: &mut App) {
        if let Some(session) = self.session.take() {
            PortableSessions::unregister(&session, cx);
        }
        self.surface = None;
        self.resyncing = false;
    }

    /// 注销并通知 daemon 关闭会话（实体释放、渲染应用崩溃）。
    fn close_session(&mut self, cx: &mut App) {
        if let Some(session) = self.session.take() {
            PortableSessions::unregister(&session, cx);
            let call = self.call(
                "daemon.plugin.view.close",
                Ok(json!({ "session": session })),
            );
            cx.spawn(async move |_| {
                if let Err(error) = call.await {
                    log::debug!("plugin view close failed: {error:?}");
                }
            })
            .detach();
        }
    }

    fn after_tree_change(&mut self, cx: &mut App) {
        self.error = None;
        self.revision += 1;
        self.publish(cx);
    }

    /// 会话仍在、只是某次操作失败：在内容上方显示横幅，下一次树变化时消失。
    fn show_error(&mut self, error: &fluxdown_protocol::RpcErrorData, cx: &mut App) {
        self.error = Some(match &error.plugin_detail {
            Some(PluginFailureDetail::ScriptError { message }) => message.clone(),
            _ => error_text(error),
        });
        self.publish(cx);
    }

    /// 把当前画面发给渲染应用；应用尚未创建时由首帧参数带上。
    pub(super) fn publish(&self, cx: &App) {
        if let (Some(surface), Some(frame)) = (&self.surface, self.frame(cx)) {
            surface.read(cx).send("portable.frame", frame);
        }
    }

    /// 契约里的 `PortableFrame`。
    pub(super) fn frame(&self, cx: &App) -> Option<Value> {
        let tree = self.tree.as_ref()?;
        let banner = tree
            .p
            .get("__error")
            .and_then(Value::as_str)
            .filter(|message| !message.is_empty())
            .or(self.error.as_deref())
            .map(|message| {
                self.translator
                    .read(cx)
                    .text_with("pluginViewError", &[("message", message)])
            });
        let units = if fluxdown_ui_components::size_units::is_iec() {
            "iec"
        } else {
            "legacy"
        };
        Some(json!({
            "revision": self.revision, "tree": tree, "banner": banner, "fileSizeUnits": units,
        }))
    }

    fn call(&self, method: &str, params: serde_json::Result<Value>) -> PortFuture<Value> {
        match params {
            Ok(value) => self.port.call(method.to_owned(), value),
            Err(error) => {
                log::warn!("plugin view params not serializable: {error}");
                Box::pin(async {
                    Err(fluxdown_protocol::RpcErrorData::new(
                        fluxdown_protocol::ApplicationErrorCode::InvalidArgument,
                        false,
                    ))
                })
            }
        }
    }

    /// 用户操作 → `daemon.plugin.view.event`。
    pub(super) fn send_event(&mut self, node: &str, event: ViewEventDto, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        let params = PluginViewEventParams {
            session,
            node: node.to_owned(),
            event,
        };
        let call = self.call("daemon.plugin.view.event", serde_json::to_value(&params));
        cx.spawn(async move |this, cx| {
            if let Err(error) = call.await
                && this
                    .update(cx, |host, cx| host.show_error(&error, cx))
                    .is_err()
            {
                log::debug!("plugin view host released before event finished");
            }
        })
        .detach();
    }

    /// 渲染应用发来的消息。
    pub(super) fn on_surface_event(&mut self, event: SurfaceEvent, cx: &mut Context<Self>) {
        let call = match event {
            SurfaceEvent::Call(call) => call,
            SurfaceEvent::Failed(message) => {
                self.close_session(cx);
                return self.on_session_lost(message, cx);
            }
        };
        let context = HostContext {
            identity: self.identity.clone(),
            container: self.container.clone(),
            port: self.port.clone(),
            privileged: false,
        };
        let Some(call) = context.handle(call, cx) else {
            return;
        };
        match call.name() {
            "portable.event" => {
                let node = call.data().get("node").and_then(Value::as_str);
                let event = call.data().get("event").cloned().unwrap_or_default();
                match (node, serde_json::from_value::<ViewEventDto>(event)) {
                    (Some(node), Ok(event)) => {
                        self.send_event(node, event, cx);
                        call.resolve(Value::Null);
                    }
                    (_, Err(error)) => call.reject(error.to_string()),
                    (None, _) => call.reject("portable.event needs a node"),
                }
            }
            "portable.image" => {
                let id = call.data().get("id").and_then(Value::as_str);
                let image = self.load_image(id.unwrap_or_default().to_owned(), cx);
                cx.spawn(async move |_, _| call.reply(image.await.map(Value::from)))
                    .detach();
            }
            name => {
                let message = format!("{name} is not available here");
                call.reject(message);
            }
        }
    }

    /// 取 `flux-image:<uuid>` 的 PNG，返回 data URL。重试由渲染应用负责（`packages/plugin-ui/src/portable/images.ts`）。
    pub(super) fn load_image(
        &self,
        id: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<String, String>> {
        let shown = self
            .tree
            .as_ref()
            .is_some_and(|tree| tree_has_image(tree, &id));
        let Some(session) = self.session.clone().filter(|_| shown) else {
            return Task::ready(Err("the image is no longer shown".to_owned()));
        };
        let request = self.port.image(session, id);
        cx.spawn(async move |_, _| match request.await {
            Ok(bytes) => image_data_url(&bytes),
            Err(error) => Err(error_text(&error)),
        })
    }

    fn text(&self, key: &str, cx: &App) -> String {
        self.translator.read(cx).text(key).to_owned()
    }
}

fn image_data_url(bytes: &[u8]) -> Result<String, String> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") || bytes.len() > IMAGE_MAX_BYTES {
        return Err("not a PNG image within the size limit".to_owned());
    }
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(format!("data:image/png;base64,{data}"))
}

fn tree_has_image(node: &ViewNode, id: &str) -> bool {
    node.p
        .get("src")
        .and_then(Value::as_str)
        .and_then(|src| src.strip_prefix("flux-image:"))
        == Some(id)
        || node.c.iter().any(|child| tree_has_image(child, id))
}

pub(crate) fn error_text(error: &fluxdown_protocol::RpcErrorData) -> String {
    serde_json::to_string(error).unwrap_or_else(|_| format!("{:?}", error.code))
}

/// RPC 结果 → 目标类型；失败为可显示的文本。
macro_rules! decode {
    ($result:expr, $ty:ty) => {{
        match $result {
            Ok(value) => serde_json::from_value::<$ty>(value).map_err(|error| error.to_string()),
            Err(error) => Err(error_text(&error)),
        }
    }};
}
use decode;

impl Render for PluginViewHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = div().id("plugin-view-root").size_full().min_w_0();
        let gap = fluxdown_ui_theme::active_theme(cx).tokens().spacing.sm;
        match self.phase {
            Phase::Idle | Phase::Opening => root
                .flex()
                .items_center()
                .justify_center()
                .gap(gap)
                .child(Spinner::new().small())
                .child(self.text("pluginViewLoading", cx))
                .into_any_element(),
            Phase::Closed => {
                let mut column = root.flex().flex_col().items_start().p(gap).gap(gap);
                let message = match &self.error {
                    Some(message) => self
                        .translator
                        .read(cx)
                        .text_with("pluginViewError", &[("message", message.as_str())]),
                    None => self.text("pluginViewClosed", cx),
                };
                column = column.child(message);
                let reopen = Button::new("plugin-view-reopen")
                    .label(self.text("pluginViewReopen", cx))
                    .primary()
                    .on_click(cx.listener(|host, _, _, cx| host.activate(cx)));
                column.child(reopen).into_any_element()
            }
            Phase::Open => root.child(self.surface(window, cx)).into_any_element(),
        }
    }
}

impl PluginViewHost {
    fn surface(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<NshSurface> {
        if let Some(surface) = &self.surface {
            return surface.clone();
        }
        let mut params = Map::new();
        params.insert("mode".to_owned(), "portable".into());
        params.insert("identity".to_owned(), self.identity.clone().into());
        params.insert("view".to_owned(), self.view.clone().into());
        params.insert("taskId".to_owned(), json!(self.task_id));
        params.insert("closable".to_owned(), self.container.can_close().into());
        params.insert("routes".to_owned(), json!([]));
        params.insert("privileged".to_owned(), false.into());
        params.insert("portable".to_owned(), json!(self.frame(cx)));
        let weak = cx.weak_entity();
        let surface = NshSurface::new(
            SurfaceSpec {
                app_id: "com.fluxdown.plugin-ui".to_owned(),
                code: RENDERER.to_owned(),
                assets: None,
                data_dir: None,
                capabilities: renderer_capabilities(),
                params,
            },
            Some(self.translator.clone()),
            Rc::new(move |event, cx| {
                if let Err(error) = weak.update(cx, |host, cx| host.on_surface_event(event, cx)) {
                    log::debug!("plugin view host released before its event ran: {error:#}");
                }
            }),
            window,
            cx,
        );
        self.surface = Some(surface.clone());
        surface
    }
}

/// 渲染应用只能调用宿主函数；插件给出的图片均为 data URL 或经 `portable.image` 取得。
fn renderer_capabilities() -> Capabilities {
    let mut capabilities = Capabilities::default();
    capabilities.host = vec!["fluxdown.*".to_owned(), "portable.*".to_owned()];
    capabilities
}
