//! 同步页「同步范围」：云功能卡片里的范围摘要行（打开范围编辑器）、待处理项与变更记录，
//! 并承载全部同步写操作（范围开关、集合策略、补填 / 接受 / 忽略、覆盖 / 恢复、撤销）。
//!
//! 数据只来自 agent：范围树、待处理与变更记录都是按需拉取的快照，状态（含计数）变化时整体重拉。
//! 范围树不在卡片里展开，只给一行按组汇总；逐组配置在编辑器对话框里（`editor`）。

mod editor;
mod history;
mod pending;

use fluxdown_protocol::{
    ApplicationErrorCode, RpcErrorData, SyncBulkParams, SyncHistoryEntryDto, SyncLocalOnlyParams,
    SyncOutdatedDeviceDto, SyncPendingDto, SyncPrefer, SyncScopeDto, SyncStatusDto, method,
};
use fluxdown_ui_components::{
    ButtonVariant, FluxIcon, IconControlExt as _, button, humanize_field,
};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::{SemanticThemeTokens, active_theme};
use gpui::{
    Anchor, AnyElement, App, ClickEvent, Context, Div, Entity, FontWeight, IntoElement,
    ParentElement, Render, SharedString, Styled, Window, div, prelude::FluentBuilder as _,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::{Disableable as _, Icon, h_flex, v_flex};

use crate::dialogs::sync as sync_dialogs;
use crate::errors::{ErrorContext, error_text};
use crate::host::AccountHost;
use crate::pages::cloud_features::{row_icon, row_text};
use crate::sync_scope::{Badge, BadgeTone, fill_field_label_key, key_label, scope_summary};
use crate::ui::{self, NoticeTone};
use crate::{AccountCommand, PortFuture, t, t_with};

/// 覆盖 / 恢复两个批量操作；都先 `dryRun` 给出清单，确认后才真正执行。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BulkKind {
    OverwriteCloud,
    RestoreFromCloud,
}

impl BulkKind {
    pub(crate) fn method(self) -> &'static str {
        match self {
            Self::OverwriteCloud => method::AGENT_SYNC_OVERWRITE_CLOUD,
            Self::RestoreFromCloud => method::AGENT_SYNC_RESTORE_FROM_CLOUD,
        }
    }

    pub(crate) fn title_key(self) -> &'static str {
        match self {
            Self::OverwriteCloud => "syncOverwriteCloud",
            Self::RestoreFromCloud => "syncRestoreFromCloud",
        }
    }
}

/// 高级菜单项。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MenuAction {
    Bulk(BulkKind),
    History,
}

pub struct SyncScopeView {
    host: Entity<AccountHost>,
    scope: Option<SyncScopeDto>,
    pending: Vec<SyncPendingDto>,
    history: Vec<SyncHistoryEntryDto>,
    pending_open: bool,
    history_open: bool,
    error: Option<SharedString>,
    /// 上次观察到的同步状态：变化时重拉范围树。
    last_status: SyncStatusDto,
    was_stale: bool,
    /// 过期的加载结果（更早发起的请求晚于新请求返回）按代次丢弃。
    load_gen: u64,
    /// 变更记录相对时间刷新循环的代次：新一轮或记录收起后，旧循环在下次醒来时退出。
    history_tick: u64,
}

fn malformed() -> RpcErrorData {
    RpcErrorData::new(ApplicationErrorCode::Internal, false)
}

impl SyncScopeView {
    pub fn new(host: Entity<AccountHost>, cx: &mut Context<Self>) -> Self {
        cx.observe(&host, |this: &mut Self, host, cx| {
            let (status, stale) = {
                let controller = &host.read(cx).controller;
                (controller.sync_status().clone(), controller.is_stale())
            };
            let changed = status != this.last_status || (this.was_stale && !stale);
            this.was_stale = stale;
            if changed {
                this.last_status = status;
                this.reload(cx);
            }
            cx.notify();
        })
        .detach();
        let (last_status, was_stale) = {
            let controller = &host.read(cx).controller;
            (controller.sync_status().clone(), controller.is_stale())
        };
        let mut this = Self {
            host,
            scope: None,
            pending: Vec::new(),
            history: Vec::new(),
            pending_open: false,
            history_open: false,
            error: None,
            last_status,
            was_stale,
            load_gen: 0,
            history_tick: 0,
        };
        this.reload(cx);
        this
    }

    pub(crate) fn text(&self, key: &str, cx: &App) -> SharedString {
        t(self.host.read(cx).translator().read(cx), key)
    }

    /// 同步键 / agent 给的 `label` 的显示名（待处理、变更记录、覆盖清单共用）。
    pub(crate) fn key_label(&self, key: &str, label: &str, cx: &App) -> String {
        key_label(self.host.read(cx).translator().read(cx), key, label)
    }

    /// 补填表单字段的显示名：登记过的字段用表单上现有文案，其余由字段名推导。
    pub(crate) fn field_label(&self, pending_key: &str, field: &str, cx: &App) -> SharedString {
        match fill_field_label_key(pending_key, field) {
            Some(key) => self.text(key, cx),
            None => SharedString::from(humanize_field(field)),
        }
    }

    pub(crate) fn error_text(&self, error: &RpcErrorData, cx: &App) -> SharedString {
        error_text(
            self.host.read(cx).translator().read(cx),
            error,
            ErrorContext::Sync,
        )
    }

    pub(crate) fn execute(
        &self,
        method: &'static str,
        params: serde_json::Value,
        cx: &App,
    ) -> PortFuture<serde_json::Value> {
        self.host
            .read(cx)
            .port()
            .execute(AccountCommand::Sync { method, params })
    }

    fn fail(&mut self, error: &RpcErrorData, cx: &mut Context<Self>) {
        self.error = Some(self.error_text(error, cx));
        cx.notify();
    }

    /// 重拉范围树；有待处理项时一并拉列表，变更记录展开时一并拉记录。
    /// 未登录 / 未开启同步时清空；断线时保留旧数据只读。
    pub(crate) fn reload(&mut self, cx: &mut Context<Self>) {
        let (active, stale, pending_count) = {
            let controller = &self.host.read(cx).controller;
            let status = controller.sync_status();
            (
                controller.session().is_some() && status.enabled,
                controller.is_stale(),
                status.pending_count,
            )
        };
        self.load_gen += 1;
        if !active {
            self.scope = None;
            self.pending.clear();
            self.history.clear();
            self.pending_open = false;
            self.history_open = false;
            // 登出 / 关闭同步后旧错误不再相关，换账号重新登录时不能带着它。
            self.error = None;
            cx.notify();
            return;
        }
        if stale {
            return;
        }
        let generation = self.load_gen;
        let scope = self.execute(method::AGENT_SYNC_SCOPE, serde_json::json!({}), cx);
        let pending = (pending_count > 0)
            .then(|| self.execute(method::AGENT_SYNC_PENDING, serde_json::json!({}), cx));
        let history = self
            .history_open
            .then(|| self.execute(method::AGENT_SYNC_HISTORY, serde_json::json!({}), cx));
        cx.spawn(async move |this, cx| {
            let scope = scope.await;
            let pending = match pending {
                Some(future) => Some(future.await),
                None => None,
            };
            let history = match history {
                Some(future) => Some(future.await),
                None => None,
            };
            let Ok(()) = this.update(cx, |this, cx| {
                if this.load_gen != generation {
                    return;
                }
                this.apply_loaded(scope, pending, history, cx);
            }) else {
                // 账户视图或窗口已释放，结束回调，不再更新状态。
                return;
            };
        })
        .detach();
    }

    fn apply_loaded(
        &mut self,
        scope: Result<serde_json::Value, RpcErrorData>,
        pending: Option<Result<serde_json::Value, RpcErrorData>>,
        history: Option<Result<serde_json::Value, RpcErrorData>>,
        cx: &mut Context<Self>,
    ) {
        let mut failure = None;
        match scope.and_then(|value| {
            serde_json::from_value::<SyncScopeDto>(value).map_err(|_| malformed())
        }) {
            Ok(scope) => self.scope = Some(scope),
            Err(error) => failure = Some(error),
        }
        match pending {
            None => self.pending.clear(),
            Some(result) => match result.and_then(|value| {
                serde_json::from_value::<Vec<SyncPendingDto>>(value).map_err(|_| malformed())
            }) {
                Ok(list) => self.pending = list,
                Err(error) => failure = Some(error),
            },
        }
        let history_loaded = match history {
            None => {
                self.history.clear();
                false
            }
            Some(result) => match result.and_then(|value| {
                serde_json::from_value::<Vec<SyncHistoryEntryDto>>(value).map_err(|_| malformed())
            }) {
                Ok(list) => {
                    self.history = list;
                    true
                }
                Err(error) => {
                    failure = Some(error);
                    false
                }
            },
        };
        if history_loaded {
            self.start_history_ticker(cx);
        }
        if let Some(error) = failure {
            self.fail(&error, cx);
        } else {
            // 重拉整体成功：之前的失败（写操作或加载）已过时。
            self.error = None;
            cx.notify();
        }
    }

    /// 发起一次写操作；成功后重拉，失败显示在视图顶部。
    pub(crate) fn run(
        &mut self,
        method: &'static str,
        params: serde_json::Value,
        cx: &mut Context<Self>,
    ) {
        self.error = None;
        cx.notify();
        let future = self.execute(method, params, cx);
        cx.spawn(async move |this, cx| {
            let result = future.await;
            let Ok(()) = this.update(cx, |this, cx| match result {
                Ok(_) => this.reload(cx),
                Err(error) => this.fail(&error, cx),
            }) else {
                // 账户视图或窗口已释放，结束回调，不再更新状态。
                return;
            };
        })
        .detach();
    }

    /// 切换一组同步键（`synced` = 参与同步）；`prefer` 只在恢复同步时有意义。
    pub(crate) fn set_scope(
        &mut self,
        keys: Vec<String>,
        synced: bool,
        prefer: SyncPrefer,
        cx: &mut Context<Self>,
    ) {
        let params = serde_json::to_value(SyncLocalOnlyParams {
            keys,
            local_only: !synced,
            prefer,
        })
        .unwrap_or_default();
        self.run(method::AGENT_SYNC_SET_LOCAL_ONLY, params, cx);
    }

    /// 覆盖 / 恢复：先 `dryRun` 取变更清单，交给确认对话框。
    fn begin_bulk(&mut self, kind: BulkKind, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        cx.notify();
        let params = serde_json::to_value(SyncBulkParams { dry_run: true }).unwrap_or_default();
        let future = self.execute(kind.method(), params, cx);
        cx.spawn_in(window, async move |this, cx| {
            let result = future.await;
            let Ok(()) = this.update_in(cx, |this, window, cx| {
                match result.and_then(|value| {
                    serde_json::from_value::<fluxdown_protocol::SyncBulkPlanDto>(value)
                        .map_err(|_| malformed())
                }) {
                    Ok(plan) => {
                        let view = cx.entity();
                        window.defer(cx, move |window, cx| {
                            sync_dialogs::open_bulk_plan(&view, kind, plan, window, cx);
                        });
                    }
                    Err(error) => this.fail(&error, cx),
                }
            }) else {
                // 对话框或窗口已释放，停止回写异步结果。
                return;
            };
        })
        .detach();
    }

    pub(crate) fn apply_bulk(&mut self, kind: BulkKind, cx: &mut Context<Self>) {
        let params = serde_json::to_value(SyncBulkParams { dry_run: false }).unwrap_or_default();
        self.run(kind.method(), params, cx);
    }

    fn menu_action(&mut self, action: MenuAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            MenuAction::Bulk(kind) => self.begin_bulk(kind, window, cx),
            MenuAction::History => self.toggle_history(cx),
        }
    }

    /// 打开同步范围编辑器对话框。
    fn open_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.entity();
        // 编辑器构造时读本视图：推迟到本次 update 结束，否则重入读实体会 panic。
        window.defer(cx, move |window, cx| editor::open(&view, window, cx));
    }

    /// 摘要行副标题：按组汇总「N/M 组同步 · 部分同步 · 仅本机」；范围树未到时给说明文案。
    fn summary_text(&self, translator: &Translator) -> SharedString {
        let Some(scope) = &self.scope else {
            return t(translator, "syncScopeDesc");
        };
        let summary = scope_summary(&scope.groups);
        let total = summary.on + summary.mixed + summary.off;
        let mut parts = vec![t_with(
            translator,
            "syncScopeSummary",
            &[
                ("synced", summary.on.to_string().as_str()),
                ("total", total.to_string().as_str()),
            ],
        )];
        for (count, key) in [
            (summary.mixed, "syncScopeSummaryMixed"),
            (summary.off, "syncScopeSummaryLocal"),
        ] {
            if count > 0 {
                parts.push(t_with(
                    translator,
                    key,
                    &[("count", count.to_string().as_str())],
                ));
            }
        }
        SharedString::from(parts.join(" · "))
    }
}

// ───────────────────────── 渲染 ─────────────────────────

/// 小胶囊：caption 字号；中性用 muted 底，其余用语气色文字 + 10% 同色底。
pub(crate) fn pill(text: impl Into<SharedString>, tone: BadgeTone, cx: &App) -> Div {
    let theme = active_theme(cx);
    let tokens = theme.tokens();
    let extended = theme.extended();
    let caption = extended.caption;
    let (color, background) = match tone {
        BadgeTone::Neutral => (tokens.colors.muted_foreground, tokens.colors.muted),
        BadgeTone::Info => (extended.colors.info, extended.colors.info.opacity(0.1)),
        BadgeTone::Warning => (
            extended.colors.warning,
            extended.colors.warning.opacity(0.1),
        ),
        BadgeTone::Danger => (
            tokens.colors.destructive,
            tokens.colors.destructive.opacity(0.1),
        ),
    };
    div()
        .flex_none()
        .px(tokens.spacing.sm)
        .py(tokens.spacing.xxs)
        .rounded(theme.components().badge_radius)
        .bg(background)
        .text_size(caption.size)
        .line_height(caption.line_height)
        .text_color(color)
        .child(text.into())
}

fn badge_pill(badge: Badge, translator: &Translator, cx: &App) -> Div {
    pill(t(translator, badge.key), badge.tone, cx)
}

/// 列表行标题：单行省略，名称可能很长（订阅 / 插件 / Webhook 名）。
fn row_title(text: impl Into<SharedString>, cx: &App) -> Div {
    let tokens = active_theme(cx).tokens();
    div()
        .flex_1()
        .min_w_0()
        .truncate()
        .text_size(tokens.typography.sm.size)
        .line_height(tokens.typography.sm.line_height)
        .text_color(tokens.colors.foreground)
        .child(text.into())
}

fn chevron(expanded: bool, cx: &App) -> Icon {
    let extended = active_theme(cx).extended();
    Icon::new(if expanded {
        FluxIcon::ChevronDown
    } else {
        FluxIcon::ChevronRight
    })
    .size(extended.icon.sm)
    .text_color(extended.colors.text_tertiary)
}

impl SyncScopeView {
    fn more_menu(
        &self,
        translator: &Translator,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let extended = active_theme(cx).extended().clone();
        let view = cx.entity();
        let label = t(translator, "syncMoreActions");
        let entries = [
            (
                t(translator, "syncOverwriteCloud"),
                MenuAction::Bulk(BulkKind::OverwriteCloud),
            ),
            (
                t(translator, "syncRestoreFromCloud"),
                MenuAction::Bulk(BulkKind::RestoreFromCloud),
            ),
            (t(translator, "syncHistory"), MenuAction::History),
        ];
        Button::new("sync-more-actions")
            .ghost()
            .control_icon(cx)
            .tooltip(label)
            .child(Icon::new(FluxIcon::Ellipsis).size(extended.icon.md))
            .disabled(disabled)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                let mut menu = menu;
                for (label, action) in entries.clone() {
                    let view = view.clone();
                    menu = menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        view.update(cx, |this, cx| this.menu_action(action, window, cx));
                    }));
                }
                menu
            })
            .into_any_element()
    }

    /// 版本提示：其他设备版本更高 / 更低时给出的只读说明（无按钮）。
    fn version_notice(
        tokens: &SemanticThemeTokens,
        title: SharedString,
        desc: SharedString,
    ) -> AnyElement {
        h_flex()
            .w_full()
            .items_center()
            .gap(tokens.spacing.md)
            .px(tokens.spacing.md)
            .py(tokens.spacing.sm)
            .rounded(tokens.radius.md)
            .bg(tokens.colors.muted)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(tokens.spacing.xxs)
                    .child(
                        div()
                            .text_size(tokens.typography.sm.size)
                            .line_height(tokens.typography.sm.line_height)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tokens.colors.foreground)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(tokens.typography.xs.size)
                            .line_height(tokens.typography.xs.line_height)
                            .text_color(tokens.colors.muted_foreground)
                            .child(desc),
                    ),
            )
            .into_any_element()
    }

    /// 按状态里的 `newerAppVersion` / `outdatedDevices` 生成版本提示（最多两条）。
    fn version_notices(
        &self,
        translator: &Translator,
        status: &SyncStatusDto,
        cx: &App,
    ) -> Vec<AnyElement> {
        let tokens = active_theme(cx).tokens().clone();
        let mut notices = Vec::new();
        if let Some(version) = status.newer_app_version.as_deref() {
            notices.push(Self::version_notice(
                &tokens,
                t(translator, "syncVersionNewerTitle"),
                t_with(translator, "syncVersionNewerDesc", &[("version", version)]),
            ));
        }
        if !status.outdated_devices.is_empty() {
            let devices = outdated_devices_text(
                &status.outdated_devices,
                translator.text("syncVersionUnknown"),
            );
            notices.push(Self::version_notice(
                &tokens,
                t(translator, "syncVersionOutdatedTitle"),
                t_with(
                    translator,
                    "syncVersionOutdatedDesc",
                    &[("devices", devices.as_str())],
                ),
            ));
        }
        notices
    }
}

/// 版本偏低设备的列表文案：`名称 (版本)`，未上报版本的用 `unknown` 占位，逗号连接。
fn outdated_devices_text(devices: &[SyncOutdatedDeviceDto], unknown: &str) -> String {
    devices
        .iter()
        .map(|device| {
            let version = device
                .app_version
                .as_deref()
                .filter(|version| !version.is_empty())
                .unwrap_or(unknown);
            format!("{} ({version})", device.name)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

impl Render for SyncScopeView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let translator = self.host.read(cx).translator().read(cx).clone();
        let tokens = active_theme(cx).tokens().clone();
        let (disabled, pending_count, notices) = {
            let controller = &self.host.read(cx).controller;
            let status = controller.sync_status();
            let notices = if status.enabled {
                self.version_notices(&translator, status, cx)
            } else {
                Vec::new()
            };
            (controller.is_stale(), status.pending_count, notices)
        };
        let pending = (pending_count > 0)
            .then(|| self.pending_section(&translator, pending_count, disabled, cx));
        let history = self
            .history_open
            .then(|| self.history_section(&translator, disabled, cx));
        let more = self.more_menu(&translator, disabled, cx);
        let summary = h_flex()
            .w_full()
            .items_center()
            .gap(tokens.spacing.md)
            .child(row_icon(&tokens, FluxIcon::SlidersHorizontal, cx))
            .child(row_text(
                &tokens,
                t(&translator, "syncScopeEntryTitle"),
                self.summary_text(&translator),
            ))
            .child(
                button(
                    "sync-scope-manage",
                    t(&translator, "manage"),
                    ButtonVariant::Secondary,
                    cx,
                )
                .disabled(self.scope.is_none())
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.open_editor(window, cx);
                })),
            )
            .child(more);
        v_flex()
            .w_full()
            .gap(tokens.spacing.sm)
            .px(tokens.spacing.md)
            .py(tokens.spacing.sm)
            .children(notices)
            .when_some(self.error.clone(), |column, error| {
                column.child(ui::notice(NoticeTone::Danger, error, cx))
            })
            .child(summary)
            .when_some(pending, |column, pending| column.child(pending))
            .when_some(history, |column, history| column.child(history))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(name: &str, version: Option<&str>) -> SyncOutdatedDeviceDto {
        SyncOutdatedDeviceDto {
            name: name.to_owned(),
            app_version: version.map(str::to_owned),
        }
    }

    #[test]
    fn outdated_devices_join_with_version_or_unknown_label() {
        let devices = [
            device("办公室 PC", Some("0.8.1")),
            device("Pixel 8", None),
            device("iPad", Some("")),
        ];
        assert_eq!(
            outdated_devices_text(&devices, "未知版本"),
            "办公室 PC (0.8.1), Pixel 8 (未知版本), iPad (未知版本)"
        );
    }
}
