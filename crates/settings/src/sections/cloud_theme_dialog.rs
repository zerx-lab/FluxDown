//! 云端主题：浏览 FluxCloud 主题市场并一键安装，以及「我的分享」的审核状态。
//!
//! 全部请求经 agent 的 `agent.cloudTheme.*`（本 crate 不直连云端）。安装 = 读取主题原文后走本机
//! 主题库的导入路径（`parse_import` + `store_import`），主题库仍只存 agent 偏好；库里已有逐字相同的
//! 原文时不重复写入，只提示「已安装」。分享流程见 `cloud_theme_share`。

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Display;

use fluxdown_protocol::{
    ApplicationErrorCode, CloudThemeContentDto, CloudThemeDto, CloudThemeListDto,
    CloudThemeMineDto, CloudThemeReviewStatus, CloudThemeSubmissionDto, ErrorReason, RpcErrorData,
    method,
};
use fluxdown_ui_components::{
    ButtonVariant, ControlExt as _, FluxIcon, card, dialog_scroll_body, dialog_title, field_error,
    loading_button, segmented_tabs, toast, toast::ToastTone,
};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::{ColorTokens, ThemeDocument, ThemeMode, active_theme};
use gpui::{
    AnyElement, App, AppContext as _, AsyncApp, ClickEvent, Context, Entity, FontWeight, Global,
    IntoElement, ParentElement, Render, SharedString, Styled, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{
    WindowExt as _, h_flex,
    input::{Input, InputEvent, InputState},
    notification::Notification,
    v_flex,
};
use serde_json::json;

use super::appearance::theme_preview;
use super::cloud_channel_dialog::parse;
use crate::model::cloud_theme::{ModeFilter, ThemeModes, market_view, preview_targets};
use crate::push_view::WindowAction;
use crate::store::SettingsStore;
use crate::theme_library::{
    installed_id, parse_import, preview_colors, store_import, theme_available_in,
};
use crate::ui::{body_text, empty_state, meta_text, row_button, tone_chip};

const DIALOG_WIDTH: f32 = 680.;
const LIST_MAX_HEIGHT: f32 = 460.;
/// 市场行里单张配色预览的尺寸（宽度随字号缩放，与外观页主题卡片一致）。
const PREVIEW_WIDTH: f32 = 168.;
const PREVIEW_HEIGHT: f32 = 64.;
/// 同时在途的原文读取数（云端按 IP 限频，不一次性打满）。
const PREVIEW_CONCURRENCY: usize = 4;

/// 打开云端主题浏览对话框（「主题市场」与「我的分享」两个标签）。
pub(crate) fn open(
    store: Entity<SettingsStore>,
    translator: Translator,
    open_account: Option<WindowAction>,
    window: &mut Window,
    cx: &mut App,
) {
    let title = SharedString::from(translator.text("themeCloud").to_owned());
    let view = cx.new(|cx| CloudThemeBrowser::new(store, translator, open_account, window, cx));
    window.open_dialog(cx, move |dialog, _, cx| {
        let view = view.clone();
        dialog
            .title(dialog_title(title.clone(), cx))
            .w(active_theme(cx).text_extent(DIALOG_WIDTH))
            .content(move |content, _, _| content.min_h_0().child(view.clone()))
    });
}

/// 云端主题请求失败的本地化文案键：按错误原因、再按错误码归类，不透传服务端 message。
pub(super) fn error_key(error: &RpcErrorData) -> &'static str {
    match error.reason {
        Some(ErrorReason::CloudThemeInvalid) => "themeCloudErrorInvalid",
        Some(ErrorReason::CloudThemeUnchanged) => "themeCloudErrorUnchanged",
        Some(ErrorReason::CloudThemePendingLimit) => "themeCloudErrorPendingLimit",
        Some(ErrorReason::CloudThemeNameTaken) => "themeCloudErrorNameTaken",
        Some(ErrorReason::CloudThemeTooSimilar) => "themeCloudErrorTooSimilar",
        Some(ErrorReason::RateLimited) => "accountErrorRateLimited",
        Some(ErrorReason::SessionExpired) => "errReasonSessionExpired",
        Some(ErrorReason::CloudUnreachable) => "themeCloudErrorUnreachable",
        _ => match error.code {
            ApplicationErrorCode::Unauthorized => "errReasonSessionExpired",
            ApplicationErrorCode::NotFound => "themeCloudErrorNotFound",
            ApplicationErrorCode::Unavailable | ApplicationErrorCode::Timeout => {
                "themeCloudErrorUnreachable"
            }
            _ => "themeCloudErrorFailed",
        },
    }
}

/// 本进程里已拉取过原文的云端主题：云端主题 id → 该修订的原文与配色预览。
///
/// 列表只带 SHA-256，不带原文：市场列表载入后逐个拉取原文生成预览，安装时也记下原文。
/// 本 crate 没有哈希依赖，「已安装」只能拿原文与主题库逐字比较；之后的列表按 (id, 哈希)
/// 命中缓存再对照主题库——库里删掉该主题后标记随之消失。
#[derive(Default)]
struct FetchedContents(BTreeMap<String, Fetched>);

impl Global for FetchedContents {}

impl FetchedContents {
    fn get(&self, theme: &CloudThemeDto) -> Option<&Fetched> {
        self.0
            .get(&theme.id)
            .filter(|fetched| fetched.sha256 == theme.content_sha256)
    }

    fn text(&self, theme: &CloudThemeDto) -> Option<&str> {
        self.get(theme).map(|fetched| fetched.text.as_str())
    }
}

/// 一个云端主题修订的原文与预览色。
struct Fetched {
    sha256: String,
    text: String,
    /// 主题可放进的各模式的预览色（暗色在前）；原文无法解析时为空。
    previews: Vec<(ThemeMode, ColorTokens)>,
}

impl Fetched {
    /// 解析原文生成预览；纯计算，可在后台线程执行。
    fn new(sha256: String, text: String) -> Self {
        let previews = ThemeDocument::parse(&text).map_or_else(
            |_| Vec::new(),
            |(document, _)| {
                [ThemeMode::Dark, ThemeMode::Light]
                    .into_iter()
                    .filter(|mode| theme_available_in(&document, *mode))
                    .map(|mode| (mode, preview_colors(&document, mode)))
                    .collect()
            },
        );
        Self {
            sha256,
            text,
            previews,
        }
    }

    fn modes(&self) -> ThemeModes {
        ThemeModes::Known {
            dark: self.previews.iter().any(|(mode, _)| mode.is_dark()),
            light: self.previews.iter().any(|(mode, _)| !mode.is_dark()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Market,
    Mine,
}

impl Tab {
    const ALL: [Self; 2] = [Self::Market, Self::Mine];

    fn label_key(self) -> &'static str {
        match self {
            Self::Market => "themeCloudTabMarket",
            Self::Mine => "themeCloudTabMine",
        }
    }

    fn hint_key(self) -> &'static str {
        match self {
            Self::Market => "themeCloudHintMarket",
            Self::Mine => "themeCloudHintMine",
        }
    }
}

/// 一次云端读取的状态。渲染只读它；写入只发生在发起 / 完成回调里。
struct Remote<T> {
    data: Option<T>,
    loading: bool,
    /// 最近一次失败的文案键；成功后清除。已有数据时失败保留旧数据。
    error: Option<&'static str>,
    /// 最近一次请求的令牌：旧响应直接丢弃。
    request: u64,
}

impl<T> Default for Remote<T> {
    fn default() -> Self {
        Self {
            data: None,
            loading: false,
            error: None,
            request: 0,
        }
    }
}

impl<T> Remote<T> {
    /// 发起新请求，返回其令牌。
    fn begin(&mut self) -> u64 {
        self.request = self.request.wrapping_add(1);
        self.loading = true;
        self.request
    }

    /// 写入响应；令牌已过期（有更新的请求）时丢弃并返回 `false`。
    fn finish(&mut self, token: u64, result: Result<T, &'static str>) -> bool {
        if token != self.request {
            return false;
        }
        self.loading = false;
        match result {
            Ok(data) => {
                self.data = Some(data);
                self.error = None;
            }
            Err(key) => self.error = Some(key),
        }
        true
    }
}

struct CloudThemeBrowser {
    store: Entity<SettingsStore>,
    translator: Translator,
    open_account: Option<WindowAction>,
    tab: Tab,
    market: Remote<Vec<CloudThemeDto>>,
    mine: Remote<CloudThemeMineDto>,
    /// 正在安装的云端主题 id；同一时刻只允许一个安装在途。
    installing: Option<String>,
    /// 等待读取原文（生成预览、判定明暗）的云端主题 id，按列表顺序。
    preview_queue: VecDeque<String>,
    /// 原文读取在途的云端主题 id（最多 [`PREVIEW_CONCURRENCY`] 个）。
    previewing: BTreeSet<String>,
    /// 本次列表载入后原文读取失败的云端主题 id；刷新列表时清空重试。
    preview_failed: BTreeSet<String>,
    query: Entity<InputState>,
    /// 搜索框当前文本（随输入更新）。
    query_text: String,
    mode_filter: ModeFilter,
    /// 已点「加载全部」：不再只显示首屏。
    show_all: bool,
    _subscriptions: Vec<Subscription>,
}

impl CloudThemeBrowser {
    fn new(
        store: Entity<SettingsStore>,
        translator: Translator,
        open_account: Option<WindowAction>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let placeholder =
            SharedString::from(translator.text("themeCloudSearchPlaceholder").to_owned());
        let query = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let query_events =
            cx.subscribe_in(&query, window, |this, input, event: &InputEvent, _, cx| {
                if let InputEvent::Change = event {
                    this.query_text = input.read(cx).value().to_string();
                    this.request_previews(cx);
                    cx.notify();
                }
            });
        // 偏好变化（安装完成、其他设备同步、删除主题）时「已安装」标记随之更新。
        let store_events = cx.observe(&store, |_, _, cx| cx.notify());
        let mut browser = Self {
            store,
            translator,
            open_account,
            tab: Tab::Market,
            market: Remote::default(),
            mine: Remote::default(),
            installing: None,
            preview_queue: VecDeque::new(),
            previewing: BTreeSet::new(),
            preview_failed: BTreeSet::new(),
            query,
            query_text: String::new(),
            mode_filter: ModeFilter::All,
            show_all: false,
            _subscriptions: vec![query_events, store_events],
        };
        browser.load_market(cx);
        browser
    }

    fn t(&self, key: &str) -> SharedString {
        SharedString::from(self.translator.text(key).to_owned())
    }

    // ───────────────────────── 加载 ─────────────────────────

    fn load_market(&mut self, cx: &mut Context<Self>) {
        let token = self.market.begin();
        // 刷新列表即重试此前读取失败的原文。
        self.preview_failed.clear();
        let future = self
            .store
            .read(cx)
            .raw_call(method::AGENT_CLOUD_THEME_LIST, json!({}));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = future
                .await
                .and_then(parse::<CloudThemeListDto>)
                .map(|list| list.themes)
                .map_err(|error| error_key(&error));
            let Ok(()) = this.update(cx, |this, cx| {
                if this.market.finish(token, result) {
                    this.request_previews(cx);
                    cx.notify();
                }
            }) else {
                // 对话框已关闭，结束回调，不再更新状态。
                return;
            };
        })
        .detach();
    }

    /// 把当前筛选下需要原文（生成预览、判定明暗）且尚未读到的主题排入队列，按并发上限读取；
    /// 结果进 [`FetchedContents`]。队列按当前筛选重建，筛选变化后不再需要的主题不再读取。
    fn request_previews(&mut self, cx: &mut Context<Self>) {
        let Some(themes) = &self.market.data else {
            return;
        };
        let fetched = cx.try_global::<FetchedContents>();
        let queue: VecDeque<String> =
            preview_targets(themes, &self.query_text, self.mode_filter, self.show_all)
                .into_iter()
                .filter(|theme| {
                    !self.previewing.contains(&theme.id)
                        && !self.preview_failed.contains(&theme.id)
                        && fetched.and_then(|fetched| fetched.get(theme)).is_none()
                })
                .map(|theme| theme.id.clone())
                .collect();
        self.preview_queue = queue;
        self.pump_previews(cx);
    }

    fn pump_previews(&mut self, cx: &mut Context<Self>) {
        while self.previewing.len() < PREVIEW_CONCURRENCY {
            let Some(id) = self.preview_queue.pop_front() else {
                break;
            };
            self.fetch_preview(id, cx);
        }
    }

    fn fetch_preview(&mut self, id: String, cx: &mut Context<Self>) {
        let future = self
            .store
            .read(cx)
            .raw_call(method::AGENT_CLOUD_THEME_GET, json!({ "themeId": id }));
        self.previewing.insert(id.clone());
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            let fetched = match future.await.and_then(parse::<CloudThemeContentDto>) {
                Ok(CloudThemeContentDto { theme, content }) => Some(
                    cx.background_spawn(async move { Fetched::new(theme.content_sha256, content) })
                        .await,
                ),
                // 记为失败：该行不显示预览、明暗筛选时计入「读取失败」，刷新列表再试。
                Err(_) => None,
            };
            let failed = fetched.is_none();
            if let Some(fetched) = fetched {
                cx.update(|cx| {
                    cx.default_global::<FetchedContents>()
                        .0
                        .insert(id.clone(), fetched);
                });
            }
            let Ok(()) = this.update(cx, |this, cx| {
                this.previewing.remove(&id);
                if failed {
                    this.preview_failed.insert(id);
                }
                this.pump_previews(cx);
                cx.notify();
            }) else {
                // 对话框已关闭，结束回调；已拉到的原文留在缓存里供下次打开使用。
                return;
            };
        })
        .detach();
    }

    fn set_mode_filter(&mut self, mode: ModeFilter, cx: &mut Context<Self>) {
        if self.mode_filter == mode {
            return;
        }
        self.mode_filter = mode;
        self.request_previews(cx);
        cx.notify();
    }

    fn load_all(&mut self, cx: &mut Context<Self>) {
        self.show_all = true;
        self.request_previews(cx);
        cx.notify();
    }

    /// 主题可放进的明暗模式；原文未读到时按读取状态返回未知。
    fn theme_modes(&self, theme: &CloudThemeDto, cx: &App) -> ThemeModes {
        match cx
            .try_global::<FetchedContents>()
            .and_then(|fetched| fetched.get(theme))
        {
            Some(fetched) => fetched.modes(),
            None if self.preview_failed.contains(&theme.id) => ThemeModes::Failed,
            None => ThemeModes::Loading,
        }
    }

    fn load_mine(&mut self, cx: &mut Context<Self>) {
        let token = self.mine.begin();
        let future = self
            .store
            .read(cx)
            .raw_call(method::AGENT_CLOUD_THEME_MINE, json!({}));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = future
                .await
                .and_then(parse::<CloudThemeMineDto>)
                .map_err(|error| error_key(&error));
            let Ok(()) = this.update(cx, |this, cx| {
                if this.mine.finish(token, result) {
                    cx.notify();
                }
            }) else {
                // 对话框已关闭，结束回调，不再更新状态。
                return;
            };
        })
        .detach();
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        match self.tab {
            Tab::Market => self.load_market(cx),
            Tab::Mine => self.load_mine(cx),
        }
    }

    fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        // 「我的分享」的审核状态随时会变：每次进入都重新读取。
        if tab == Tab::Mine {
            self.load_mine(cx);
        }
        cx.notify();
    }

    fn loading(&self) -> bool {
        match self.tab {
            Tab::Market => self.market.loading,
            Tab::Mine => self.mine.loading,
        }
    }

    // ───────────────────────── 安装 ─────────────────────────

    /// 主题库里是否已有该云端主题当前修订的原文（见 [`FetchedContents`]）。
    fn is_installed(&self, theme: &CloudThemeDto, cx: &App) -> bool {
        cx.try_global::<FetchedContents>()
            .and_then(|fetched| fetched.text(theme))
            .is_some_and(|text| installed_id(self.store.read(cx).preferences(), text).is_some())
    }

    /// 读取原文并安装；对话框中途关闭也会完成安装并提示。
    fn install(&mut self, theme: &CloudThemeDto, window: &mut Window, cx: &mut Context<Self>) {
        if self.installing.is_some() {
            return;
        }
        self.installing = Some(theme.id.clone());
        let future = self.store.read(cx).raw_call(
            method::AGENT_CLOUD_THEME_GET,
            json!({ "themeId": theme.id }),
        );
        let store = self.store.clone();
        let translator = self.translator.clone();
        let window_handle = window.window_handle();
        cx.notify();
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            let result = future.await.and_then(parse::<CloudThemeContentDto>);
            let notification = cx.update(|cx| complete_install(&store, &translator, result, cx));
            let Ok(()) = window_handle.update(cx, move |_, window, cx| {
                window.push_notification(notification, cx);
            }) else {
                // 设置窗口已关闭，提示无处显示；安装结果已写入主题库。
                return;
            };
            let Ok(()) = this.update(cx, |this, cx| {
                this.installing = None;
                cx.notify();
            }) else {
                // 对话框已关闭，结束回调，不再更新状态。
                return;
            };
        })
        .detach();
    }

    // ───────────────────────── 渲染 ─────────────────────────

    fn toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = active_theme(cx).tokens().clone();
        let view = cx.entity();
        let selected = Tab::ALL
            .iter()
            .position(|tab| *tab == self.tab)
            .unwrap_or_default();
        let tabs = segmented_tabs(
            "cloud-theme-tabs",
            Tab::ALL.map(|tab| self.t(tab.label_key())),
            selected,
            move |index, _, cx| {
                let Some(tab) = Tab::ALL.get(index).copied() else {
                    return;
                };
                view.update(cx, |this, cx| this.set_tab(tab, cx));
            },
            cx,
        );
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap(tokens.spacing.sm)
            .child(tabs)
            .child(
                loading_button(
                    "cloud-theme-refresh",
                    self.t("themeCloudRefresh"),
                    ButtonVariant::Secondary,
                    self.loading(),
                    cx,
                )
                .flex_shrink_0()
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reload(cx))),
            )
            .into_any_element()
    }

    fn loading_line(&self, cx: &App) -> AnyElement {
        meta_text(cx)
            .py(active_theme(cx).tokens().spacing.lg)
            .child(self.t("themeCloudLoading"))
            .into_any_element()
    }

    fn failure(&self, key: &'static str, id: &'static str, cx: &mut Context<Self>) -> AnyElement {
        let tokens = active_theme(cx).tokens().clone();
        v_flex()
            .w_full()
            .items_center()
            .gap(tokens.spacing.sm)
            .py(tokens.spacing.lg)
            .child(meta_text(cx).text_center().child(self.t(key)))
            .child(
                row_button(id, self.t("themeCloudRetry"), ButtonVariant::Secondary, cx)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reload(cx))),
            )
            .into_any_element()
    }

    /// 市场列表与「加载全部」按钮的剩余总数（已全部显示时为 `None`）。
    fn market_body(&self, cx: &mut Context<Self>) -> (AnyElement, Option<usize>) {
        let tokens = active_theme(cx).tokens().clone();
        let Some(themes) = &self.market.data else {
            let body = match self.market.error {
                Some(key) if !self.market.loading => self.failure(key, "cloud-theme-retry", cx),
                _ => self.loading_line(cx),
            };
            return (body, None);
        };
        if themes.is_empty() {
            let body = empty_state(
                FluxIcon::Palette,
                self.t("themeCloudEmpty"),
                self.t("themeCloudEmptyDesc"),
                cx,
            )
            .into_any_element();
            return (body, None);
        }
        let view = market_view(
            themes,
            &self.query_text,
            self.mode_filter,
            self.show_all,
            |theme| self.theme_modes(theme, cx),
        );
        let stale = self
            .market
            .error
            .filter(|_| !self.market.loading)
            .map(|key| self.t(key));
        let count_line = |key: &str, count: usize| {
            (count > 0).then(|| {
                SharedString::from(
                    self.translator
                        .text_with(key, &[("count", &count.to_string())]),
                )
            })
        };
        let detecting = count_line("themeCloudDetecting", view.detecting);
        let failed = count_line("themeCloudDetectFailed", view.failed);
        let no_match = view.matching == 0 && view.detecting == 0;
        let load_all = (view.matching > view.shown.len()).then_some(view.matching);
        let body = v_flex()
            .w_full()
            .gap(tokens.spacing.sm)
            .when_some(stale, |list, key| list.child(field_error(key, cx)))
            .when(no_match, |list| {
                list.child(
                    meta_text(cx)
                        .py(tokens.spacing.lg)
                        .text_center()
                        .child(self.t("themeCloudNoMatch")),
                )
            })
            .children(
                view.shown
                    .iter()
                    .enumerate()
                    .map(|(index, theme)| self.market_row(index, theme, cx)),
            )
            .when_some(detecting, |list, text| {
                list.child(meta_text(cx).child(text))
            })
            .when_some(failed, |list, text| list.child(meta_text(cx).child(text)))
            .into_any_element();
        (body, load_all)
    }

    /// 搜索框与明暗筛选（仅主题市场，列表非空时显示）。
    fn market_filters(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.tab != Tab::Market || self.market.data.as_ref().is_none_or(Vec::is_empty) {
            return None;
        }
        let tokens = active_theme(cx).tokens().clone();
        let view = cx.entity();
        let selected = ModeFilter::ALL
            .iter()
            .position(|mode| *mode == self.mode_filter)
            .unwrap_or_default();
        let modes = segmented_tabs(
            "cloud-theme-mode",
            ModeFilter::ALL.map(|mode| self.t(mode.label_key())),
            selected,
            move |index, _, cx| {
                let Some(mode) = ModeFilter::ALL.get(index).copied() else {
                    return;
                };
                view.update(cx, |this, cx| this.set_mode_filter(mode, cx));
            },
            cx,
        );
        Some(
            h_flex()
                .w_full()
                .items_center()
                .gap(tokens.spacing.sm)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&self.query).control(cx).w_full().cleanable(true)),
                )
                .child(div().flex_none().child(modes))
                .into_any_element(),
        )
    }

    fn market_row(
        &self,
        index: usize,
        theme: &CloudThemeDto,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = active_theme(cx);
        let tokens = active.tokens().clone();
        let success = active.extended().colors.success;
        let installing = self.installing.as_deref() == Some(theme.id.as_str());
        let action = if self.is_installed(theme, cx) {
            tone_chip(success, self.t("themeCloudInstalledBadge"), cx).into_any_element()
        } else {
            let target = theme.clone();
            loading_button(
                ("cloud-theme-install", index),
                self.t("themeCloudInstall"),
                ButtonVariant::Secondary,
                installing,
                cx,
            )
            .disabled(self.installing.is_some())
            .flex_shrink_0()
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.install(&target, window, cx);
            }))
            .into_any_element()
        };
        let description = theme
            .description
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(|text| SharedString::from(text.to_owned()));
        let version = theme
            .version
            .as_deref()
            .map(version_label)
            .filter(|text| !text.is_empty());
        let byline = self.byline(theme);
        let previews = self.preview_strip(theme, cx);
        card(cx)
            .p(tokens.spacing.md)
            .child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap(tokens.spacing.md)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(tokens.spacing.xxs)
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .gap(tokens.spacing.xs)
                                    .child(
                                        body_text(cx)
                                            .min_w_0()
                                            .truncate()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(theme.name.clone()),
                                    )
                                    .when_some(version, |row, version| {
                                        row.child(meta_text(cx).flex_none().child(version))
                                    }),
                            )
                            .when(!byline.is_empty(), |column| {
                                column.child(meta_text(cx).truncate().child(byline))
                            })
                            .when_some(description, |column, description| {
                                column
                                    .child(meta_text(cx).min_w_0().line_clamp(2).child(description))
                            })
                            .when_some(previews, |column, previews| column.child(previews)),
                    )
                    .child(action),
            )
            .into_any_element()
    }

    /// 主题按自身配色生成的预览（各可用模式一张，暗色在前）；原文等待读取或读取中显示同尺寸
    /// 占位，读取失败或原文无法解析时不显示。
    fn preview_strip(&self, theme: &CloudThemeDto, cx: &App) -> Option<AnyElement> {
        let active = active_theme(cx);
        let tokens = active.tokens();
        let width = active.text_extent(PREVIEW_WIDTH);
        let height = px(PREVIEW_HEIGHT);
        let strip = h_flex()
            .w_full()
            .flex_wrap()
            .gap(tokens.spacing.xs)
            .mt(tokens.spacing.xs);
        let pending = self.previewing.contains(&theme.id) || self.preview_queue.contains(&theme.id);
        match cx
            .try_global::<FetchedContents>()
            .and_then(|fetched| fetched.get(theme))
        {
            Some(fetched) if !fetched.previews.is_empty() => Some(
                strip
                    .children(fetched.previews.iter().map(|(_, colors)| {
                        div()
                            .w(width)
                            .flex_none()
                            .child(theme_preview(*colors, tokens, height))
                    }))
                    .into_any_element(),
            ),
            Some(_) => None,
            None if pending => Some(
                strip
                    .child(
                        div()
                            .w(width)
                            .h(height)
                            .flex_none()
                            .rounded(tokens.radius.md)
                            .border_1()
                            .border_color(tokens.colors.border)
                            .bg(tokens.colors.background),
                    )
                    .into_any_element(),
            ),
            None => None,
        }
    }

    /// 「作者 · 更新日期」一行；缺哪项就省略哪项。
    fn byline(&self, theme: &CloudThemeDto) -> String {
        let mut parts = Vec::new();
        let author = theme.author.trim();
        if !author.is_empty() {
            parts.push(
                self.translator
                    .text_with("themeCloudByAuthor", &[("author", author)]),
            );
        }
        let date = local_date(&theme.updated_at);
        if !date.is_empty() {
            parts.push(date);
        }
        parts.join(" · ")
    }

    fn mine_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = active_theme(cx).tokens().clone();
        let Some(mine) = &self.mine.data else {
            return match self.mine.error {
                Some(key) if !self.mine.loading => self.failure(key, "cloud-theme-mine-retry", cx),
                _ => self.loading_line(cx),
            };
        };
        if !mine.signed_in {
            return self.sign_in_prompt(cx);
        }
        if mine.submissions.is_empty() {
            return empty_state(
                FluxIcon::CloudUpload,
                self.t("themeCloudMineEmpty"),
                self.t("themeCloudMineEmptyDesc"),
                cx,
            )
            .into_any_element();
        }
        let stale = self
            .mine
            .error
            .filter(|_| !self.mine.loading)
            .map(|key| self.t(key));
        v_flex()
            .w_full()
            .gap(tokens.spacing.sm)
            .when_some(stale, |list, key| list.child(field_error(key, cx)))
            .children(
                mine.submissions
                    .iter()
                    .map(|item| self.submission_row(item, cx)),
            )
            .into_any_element()
    }

    fn sign_in_prompt(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = active_theme(cx).tokens().clone();
        v_flex()
            .w_full()
            .items_center()
            .gap(tokens.spacing.sm)
            .py(tokens.spacing.lg)
            .child(
                meta_text(cx)
                    .text_center()
                    .child(self.t("themeCloudLoginRequired")),
            )
            .when(self.open_account.is_some(), |column| {
                column.child(
                    row_button(
                        "cloud-theme-sign-in",
                        self.t("themeCloudGoSignIn"),
                        ButtonVariant::Primary,
                        cx,
                    )
                    .on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| {
                            let Some(open_account) = this.open_account.clone() else {
                                return;
                            };
                            window.close_dialog(cx);
                            open_account(window, cx);
                        },
                    )),
                )
            })
            .into_any_element()
    }

    fn submission_row(&self, item: &CloudThemeSubmissionDto, cx: &App) -> AnyElement {
        let active = active_theme(cx);
        let tokens = active.tokens().clone();
        let extended = active.extended();
        let (color, status_key) = match item.status {
            CloudThemeReviewStatus::Pending => (extended.colors.warning, "themeCloudStatusPending"),
            CloudThemeReviewStatus::Approved => {
                (extended.colors.success, "themeCloudStatusApproved")
            }
            CloudThemeReviewStatus::Rejected => {
                (tokens.colors.destructive, "themeCloudStatusRejected")
            }
        };
        let note_key = if item.status == CloudThemeReviewStatus::Rejected {
            "themeCloudRejectNote"
        } else {
            "themeCloudReviewNote"
        };
        let note = item
            .review_note
            .as_deref()
            .map(str::trim)
            .filter(|note| !note.is_empty())
            .map(|note| SharedString::from(self.translator.text_with(note_key, &[("note", note)])));
        let mut facts = vec![self.translator.text_with(
            "themeCloudRevision",
            &[("revision", &item.revision.to_string())],
        )];
        let date = local_date(&item.created_at);
        if !date.is_empty() {
            facts.push(
                self.translator
                    .text_with("themeCloudSubmittedOn", &[("date", &date)]),
            );
        }
        card(cx)
            .p(tokens.spacing.md)
            .child(
                v_flex()
                    .w_full()
                    .gap(tokens.spacing.xxs)
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap(tokens.spacing.xs)
                            .child(
                                body_text(cx)
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(item.name.clone()),
                            )
                            .child(tone_chip(color, self.t(status_key), cx))
                            .when(item.listed, |row| {
                                row.child(tone_chip(
                                    extended.colors.success,
                                    self.t("themeCloudListed"),
                                    cx,
                                ))
                            }),
                    )
                    .child(meta_text(cx).truncate().child(facts.join(" · ")))
                    .when_some(note, |column, note| {
                        column.child(meta_text(cx).min_w_0().line_clamp(3).child(note))
                    }),
            )
            .into_any_element()
    }
}

impl Render for CloudThemeBrowser {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = active_theme(cx).tokens().clone();
        let (body, load_all) = match self.tab {
            Tab::Market => self.market_body(cx),
            Tab::Mine => (self.mine_body(cx), None),
        };
        let load_all = load_all.map(|count| {
            row_button(
                "cloud-theme-load-all",
                SharedString::from(
                    self.translator
                        .text_with("themeCloudLoadAll", &[("count", &count.to_string())]),
                ),
                ButtonVariant::Link,
                cx,
            )
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.load_all(cx)))
        });
        v_flex()
            .w_full()
            .min_h_0()
            .gap(tokens.spacing.md)
            .child(self.toolbar(cx))
            .child(meta_text(cx).child(self.t(self.tab.hint_key())))
            .children(self.market_filters(cx))
            .child(dialog_scroll_body(
                "cloud-theme-list",
                Some(px(LIST_MAX_HEIGHT)),
                body,
                cx,
            ))
            .when_some(load_all, |column, button| {
                column.child(h_flex().w_full().justify_start().child(button))
            })
    }
}

/// 把拉到的原文装入主题库并生成提示：库里已有逐字相同的原文时只提示「已安装」，不重复写入。
fn complete_install(
    store: &Entity<SettingsStore>,
    translator: &Translator,
    result: Result<CloudThemeContentDto, RpcErrorData>,
    cx: &mut App,
) -> Notification {
    let CloudThemeContentDto { theme, content } = match result {
        Ok(content) => content,
        Err(error) => return toast::error(translator.text(error_key(&error)).to_owned()),
    };
    let name = theme.name.as_str();
    let remember = |cx: &mut App, content: String| {
        cx.default_global::<FetchedContents>().0.insert(
            theme.id.clone(),
            Fetched::new(theme.content_sha256.clone(), content),
        );
    };
    if installed_id(store.read(cx).preferences(), &content).is_some() {
        remember(cx, content);
        return toast::info(translator.text_with("themeCloudAlreadyInstalled", &[("name", name)]));
    }
    let fits_mode = ThemeDocument::parse(&content)
        .is_ok_and(|(document, _)| theme_available_in(&document, active_theme(cx).mode()));
    let remembered = content.clone();
    let stored = parse_import(content)
        .and_then(|parsed| store.update(cx, |store, cx| store_import(parsed, store, cx)));
    match stored {
        Ok(_) => {
            remember(cx, remembered);
            cx.refresh_windows();
            let key = if fits_mode {
                "themeCloudInstalled"
            } else {
                "themeCloudInstalledOtherMode"
            };
            toast::success(translator.text_with(key, &[("name", name)]))
        }
        Err(error) => toast::titled(
            ToastTone::Error,
            translator.text("themeImportError").to_owned(),
            translator.text(error.i18n_key()).to_owned(),
        ),
    }
}

/// 作者填的版本号：以数字开头时加 `v` 前缀（`1.2.0` → `v1.2.0`），其余原样。
fn version_label(version: &str) -> String {
    let version = version.trim();
    if version.starts_with(|ch: char| ch.is_ascii_digit()) {
        format!("v{version}")
    } else {
        version.to_owned()
    }
}

/// RFC 3339 → 本地时区 `YYYY-MM-DD`；无法解析返回空串。
fn local_date(value: &str) -> String {
    local_date_in(value, &chrono::Local)
}

fn local_date_in<Tz>(value: &str, zone: &Tz) -> String
where
    Tz: chrono::TimeZone,
    Tz::Offset: Display,
{
    chrono::DateTime::parse_from_rfc3339(value).map_or_else(
        |_| String::new(),
        |time| time.with_timezone(zone).format("%Y-%m-%d").to_string(),
    )
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    fn error(code: ApplicationErrorCode, reason: Option<ErrorReason>) -> RpcErrorData {
        let data = RpcErrorData::new(code, false);
        match reason {
            Some(reason) => data.with_reason(reason),
            None => data,
        }
    }

    #[test]
    fn cloud_theme_errors_map_to_dedicated_messages() {
        use ApplicationErrorCode as Code;
        let key = |code, reason| error_key(&error(code, reason));
        assert_eq!(
            key(Code::InvalidArgument, Some(ErrorReason::CloudThemeInvalid)),
            "themeCloudErrorInvalid"
        );
        assert_eq!(
            key(Code::Conflict, Some(ErrorReason::CloudThemeUnchanged)),
            "themeCloudErrorUnchanged"
        );
        assert_eq!(
            key(Code::Conflict, Some(ErrorReason::CloudThemePendingLimit)),
            "themeCloudErrorPendingLimit"
        );
        assert_eq!(
            key(Code::Conflict, Some(ErrorReason::CloudThemeNameTaken)),
            "themeCloudErrorNameTaken"
        );
        assert_eq!(
            key(Code::Conflict, Some(ErrorReason::CloudThemeTooSimilar)),
            "themeCloudErrorTooSimilar"
        );
        // 限流的错误码是 Unavailable，原因优先于错误码。
        assert_eq!(
            key(Code::Unavailable, Some(ErrorReason::RateLimited)),
            "accountErrorRateLimited"
        );
        assert_eq!(
            key(Code::Unauthorized, Some(ErrorReason::SessionExpired)),
            "errReasonSessionExpired"
        );
        assert_eq!(key(Code::Unauthorized, None), "errReasonSessionExpired");
        assert_eq!(
            key(Code::Unavailable, Some(ErrorReason::CloudUnreachable)),
            "themeCloudErrorUnreachable"
        );
        assert_eq!(key(Code::Unavailable, None), "themeCloudErrorUnreachable");
        assert_eq!(key(Code::Timeout, None), "themeCloudErrorUnreachable");
        assert_eq!(key(Code::NotFound, None), "themeCloudErrorNotFound");
        // 其余（含未识别的原因）回退通用文案，不展示原始错误。
        assert_eq!(key(Code::Internal, None), "themeCloudErrorFailed");
        assert_eq!(
            key(Code::Internal, Some(ErrorReason::Unknown)),
            "themeCloudErrorFailed"
        );
    }

    #[test]
    fn every_user_facing_key_exists_in_both_baselines() -> Result<(), serde_json::Error> {
        const KEYS: &[&str] = &[
            "themeCloud",
            "themeCloudTabMarket",
            "themeCloudTabMine",
            "themeCloudHintMarket",
            "themeCloudHintMine",
            "themeCloudRefresh",
            "themeCloudLoading",
            "themeCloudRetry",
            "themeCloudEmpty",
            "themeCloudEmptyDesc",
            "themeCloudInstall",
            "themeCloudSearchPlaceholder",
            "themeCloudFilterAll",
            "themeModeDark",
            "themeModeLight",
            "themeCloudNoMatch",
            "themeCloudLoadAll",
            "themeCloudDetecting",
            "themeCloudDetectFailed",
            "themeCloudInstalledBadge",
            "themeCloudInstalled",
            "themeCloudInstalledOtherMode",
            "themeCloudAlreadyInstalled",
            "themeCloudByAuthor",
            "themeCloudMineEmpty",
            "themeCloudMineEmptyDesc",
            "themeCloudLoginRequired",
            "themeCloudGoSignIn",
            "themeCloudRevision",
            "themeCloudSubmittedOn",
            "themeCloudStatusPending",
            "themeCloudStatusApproved",
            "themeCloudStatusRejected",
            "themeCloudListed",
            "themeCloudRejectNote",
            "themeCloudReviewNote",
            "themeCloudErrorInvalid",
            "themeCloudErrorUnchanged",
            "themeCloudErrorPendingLimit",
            "themeCloudErrorNameTaken",
            "themeCloudErrorTooSimilar",
            "themeCloudErrorUnreachable",
            "themeCloudErrorNotFound",
            "themeCloudErrorFailed",
            "themeCloudShare",
            "themeCloudShareTitle",
            "themeCloudShareConfirm",
            "themeCloudShareConfirmBody",
            "themeCloudShareSignIn",
            "themeCloudShareSubmitted",
            "themeCloudShareInFlight",
            "themeShareUnreadable",
            "themeImportError",
            "themeImportTooLarge",
            "accountErrorRateLimited",
            "errReasonSessionExpired",
        ];
        for (name, json) in [
            ("en", include_str!("../../../../assets/i18n/en.json")),
            ("zh", include_str!("../../../../assets/i18n/zh.json")),
        ] {
            let catalog: Value = serde_json::from_str(json)?;
            for key in KEYS {
                assert!(
                    catalog[key].as_str().is_some_and(|text| !text.is_empty()),
                    "{name}.json is missing {key}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn stale_responses_are_discarded_and_failures_keep_old_data() {
        let mut remote = Remote::<Vec<u8>>::default();
        let first = remote.begin();
        let second = remote.begin();
        assert!(!remote.finish(first, Ok(vec![1])), "superseded request");
        assert!(remote.loading && remote.data.is_none());

        assert!(remote.finish(second, Ok(vec![2])));
        assert!(!remote.loading);
        assert_eq!(remote.data.as_deref(), Some([2].as_slice()));

        // 刷新失败：保留上一份数据并记下失败原因；成功后清除。
        let third = remote.begin();
        assert!(remote.finish(third, Err("themeCloudErrorUnreachable")));
        assert_eq!(remote.data.as_deref(), Some([2].as_slice()));
        assert_eq!(remote.error, Some("themeCloudErrorUnreachable"));
        let fourth = remote.begin();
        assert!(remote.finish(fourth, Ok(vec![3])));
        assert_eq!(remote.error, None);
    }

    #[test]
    fn fetched_content_only_matches_the_same_revision() {
        let theme = |sha: &str| CloudThemeDto {
            id: "k3x9".to_owned(),
            name: "Nord".to_owned(),
            author: "alice".to_owned(),
            description: None,
            tags: Vec::new(),
            revision: 1,
            version: None,
            content_sha256: sha.to_owned(),
            updated_at: String::new(),
        };
        let mut fetched = FetchedContents::default();
        fetched.0.insert(
            "k3x9".to_owned(),
            Fetched::new("aaa".to_owned(), "{}".to_owned()),
        );
        assert_eq!(fetched.text(&theme("aaa")), Some("{}"));
        // 云端发布了新修订（哈希变化）：旧缓存不再代表它。
        assert_eq!(fetched.text(&theme("bbb")), None);
    }

    #[test]
    fn version_labels_gain_a_prefix_only_for_numeric_versions() {
        assert_eq!(version_label("1.2.0"), "v1.2.0");
        assert_eq!(version_label("  2 "), "v2");
        assert_eq!(version_label("beta"), "beta");
        assert_eq!(version_label("v1.0"), "v1.0");
        assert_eq!(version_label("  "), "");
    }

    #[test]
    fn dates_are_shown_in_the_local_zone_and_blank_when_unparseable() {
        let Some(zone) = chrono::FixedOffset::east_opt(8 * 3600) else {
            panic!("+08:00 is a valid offset");
        };
        assert_eq!(
            local_date_in("2026-11-30T20:00:00Z", &zone),
            "2026-12-01",
            "UTC evening is already the next day at +08:00"
        );
        assert_eq!(
            local_date_in("2026-11-30T08:00:00+08:00", &zone),
            "2026-11-30"
        );
        assert_eq!(local_date_in("not a date", &zone), "");
        assert_eq!(local_date_in("", &zone), "");
    }
}
