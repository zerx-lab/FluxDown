//! 同步范围编辑器（对话框）：左侧分组导航（每组带同步状态徽标），右侧所选组的项、集合策略与成员；
//! 顶部搜索跨组过滤。范围数据与全部写操作都在 [`SyncScopeView`]，编辑器只保存选中 / 展开 / 搜索。

use std::borrow::Cow;
use std::collections::HashSet;

use fluxdown_protocol::sync_collections::RSS_SOURCES_SCOPE;
use fluxdown_protocol::{
    SyncCollectionPolicyDto, SyncCollectionPolicyParams, SyncDeletes, SyncIncoming, SyncPrefer,
    SyncScopeGroupDto, SyncScopeItemDto, SyncScopeItemKind, method,
};
use fluxdown_ui_components::{ControlExt as _, FluxIcon, dialog_title, field_hint};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::active_theme;
use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement as _, Styled, Subscription, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{Disableable as _, Icon, WindowExt as _, h_flex, switch::Switch, v_flex};

use super::{SyncScopeView, badge_pill, chevron, row_title};
use crate::dialogs::sync as sync_dialogs;
use crate::sync_scope::{
    Toggle, filter_items, find_item, group_label_key, item_label, keys_to_set,
    offers_credentials_sync, state_badge, toggle_badge, toggle_state, toggle_target, toggleable,
};
use crate::t;
use crate::ui::{self, NoticeTone};

/// 对话框宽度（随界面缩放 / 字号放大）。
const DIALOG_WIDTH: f32 = 760.;
/// 编辑器高度：导航与详情各自在区内滚动，对话框不随组内项数跳动。
const EDITOR_HEIGHT: f32 = 440.;
/// 左侧分组导航宽度。
const NAV_WIDTH: f32 = 200.;

/// 打开同步范围编辑器；每次打开新建编辑器，选中 / 展开 / 搜索都从默认开始。
pub(super) fn open(view: &Entity<SyncScopeView>, window: &mut Window, cx: &mut App) {
    let title = view.read(cx).text("syncScopeTitle", cx);
    let editor = cx.new(|cx| SyncScopeEditor::new(view.clone(), window, cx));
    window.open_dialog(cx, move |dialog, _, cx| {
        let editor = editor.clone();
        dialog
            .title(dialog_title(title.clone(), cx))
            .w(active_theme(cx).text_extent(DIALOG_WIDTH))
            .content(move |content, _, _| content.min_h_0().child(editor.clone()))
    });
}

/// 开关作用的目标：整组（组内顶层项）或单个项（只含它自己的键）。
#[derive(Clone, Debug)]
enum Target {
    Group(String),
    Item(String),
}

/// 集合下的一个策略开关：文案、当前值与写回策略的函数。
struct PolicySwitch {
    label: SharedString,
    /// 标签下的说明；多数开关一行标签即可。
    description: Option<SharedString>,
    checked: bool,
    /// 由关到开前要先让用户确认风险；确认前不写回策略。
    confirm_enable: bool,
    apply: fn(&mut SyncCollectionPolicyDto, bool),
}

/// 集合的策略开关；只有 agent 下发了策略的集合（RSS / Webhook / 插件）才有。
fn policy_switches(item: &SyncScopeItemDto, translator: &Translator) -> Vec<PolicySwitch> {
    let Some(policy) = item.policy else {
        return Vec::new();
    };
    let mut switches = vec![
        PolicySwitch {
            label: t(translator, "syncPolicyIncomingAsk"),
            description: None,
            checked: policy.incoming == SyncIncoming::Ask,
            confirm_enable: false,
            apply: |policy, value| {
                policy.incoming = if value {
                    SyncIncoming::Ask
                } else {
                    SyncIncoming::Auto
                };
            },
        },
        PolicySwitch {
            label: t(translator, "syncPolicyDeletesKeep"),
            description: None,
            checked: policy.deletes == SyncDeletes::Keep,
            confirm_enable: false,
            apply: |policy, value| {
                policy.deletes = if value {
                    SyncDeletes::Keep
                } else {
                    SyncDeletes::Follow
                };
            },
        },
    ];
    if item.key == RSS_SOURCES_SCOPE {
        switches.push(PolicySwitch {
            label: t(translator, "syncPolicyRssAutoDownload"),
            description: None,
            checked: policy.rss_auto_download,
            confirm_enable: false,
            apply: |policy, value| policy.rss_auto_download = value,
        });
    }
    if offers_credentials_sync(&item.key) {
        switches.push(PolicySwitch {
            label: t(translator, "syncPolicyCredentials"),
            description: Some(t(translator, "syncPolicyCredentialsDesc")),
            checked: policy.sync_credentials,
            confirm_enable: true,
            apply: |policy, value| policy.sync_credentials = value,
        });
    }
    switches
}

/// 只含一个集合的分组（RSS / Webhook）：组即集合，详情直接列策略与成员。
fn single_collection(group: &SyncScopeGroupDto) -> bool {
    group.items.len() == 1 && group.items[0].kind == SyncScopeItemKind::Collection
}

// ───────────────────────── 写操作（数据在 SyncScopeView） ─────────────────────────

impl SyncScopeView {
    /// 目标上点击开关要提交的 `(同步键, 是否参与同步)`；没有可切换的键为 `None`。
    ///
    /// 只看目标本身的顶层项：单个项只翻转自己的键，整组只翻转组内顶层项（与 Web 一致），
    /// 不替成员写下显式选择。
    fn toggle_request(&self, target: &Target) -> Option<(Vec<String>, bool)> {
        let scope = self.scope.as_ref()?;
        let items: &[SyncScopeItemDto] = match target {
            Target::Group(id) => &scope.groups.iter().find(|group| group.id == *id)?.items,
            Target::Item(key) => std::slice::from_ref(
                scope
                    .groups
                    .iter()
                    .find_map(|group| find_item(&group.items, key))?,
            ),
        };
        let synced = toggle_target(toggle_state(items)?);
        let keys = keys_to_set(items, synced);
        (!keys.is_empty()).then_some((keys, synced))
    }

    /// 点击开关：部分同步先全部打开；重新打开同步时先让用户选以哪一份为准。
    fn toggle_target(&mut self, target: &Target, window: &mut Window, cx: &mut Context<Self>) {
        let Some((keys, synced)) = self.toggle_request(target) else {
            return;
        };
        if synced {
            // 对话框会读本视图取文案：推迟到本次 update 结束，否则重入读实体会 panic。
            let view = cx.entity();
            window.defer(cx, move |window, cx| {
                sync_dialogs::open_prefer(&view, keys, window, cx);
            });
        } else {
            self.set_scope(keys, false, SyncPrefer::Cloud, cx);
        }
    }

    pub(crate) fn set_policy(
        &mut self,
        collection: &str,
        value: bool,
        apply: fn(&mut SyncCollectionPolicyDto, bool),
        cx: &mut Context<Self>,
    ) {
        let Some(mut policy) = self.scope.as_ref().and_then(|scope| {
            scope
                .groups
                .iter()
                .find_map(|group| find_item(&group.items, collection))
                .and_then(|item| item.policy)
        }) else {
            return;
        };
        apply(&mut policy, value);
        let params = serde_json::to_value(SyncCollectionPolicyParams {
            collection: collection.to_owned(),
            policy,
        })
        .unwrap_or_default();
        self.run(method::AGENT_SYNC_SET_COLLECTION_POLICY, params, cx);
    }
}

// ───────────────────────── 编辑器视图 ─────────────────────────

pub(super) struct SyncScopeEditor {
    view: Entity<SyncScopeView>,
    search: Entity<InputState>,
    /// 选中的分组 id；不在当前（过滤后）列表里时回退第一组。
    selected: Option<String>,
    /// 展开的集合（集合范围键）。
    expanded: HashSet<String>,
    _subscriptions: Vec<Subscription>,
}

/// 详情行渲染共用的上下文。
struct RowContext<'a> {
    translator: &'a Translator,
    /// 搜索中：集合一律展开。
    searching: bool,
    disabled: bool,
}

impl SyncScopeEditor {
    fn new(view: Entity<SyncScopeView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let translator = view.read(cx).host.read(cx).translator().clone();
        let placeholder = translator.read(cx).text("syncScopeSearch").to_owned();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let subscriptions = vec![
            cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            // 范围树重拉、断线只读、错误变化都经同步视图通知。
            cx.observe(&view, |_, _, cx| cx.notify()),
            cx.observe_in(
                &translator,
                window,
                |this: &mut Self, translator, window, cx| {
                    let placeholder = translator.read(cx).text("syncScopeSearch").to_owned();
                    this.search.update(cx, |input, cx| {
                        input.set_placeholder(placeholder, window, cx)
                    });
                    cx.notify();
                },
            ),
        ];
        Self {
            view,
            search,
            selected: None,
            expanded: HashSet::new(),
            _subscriptions: subscriptions,
        }
    }

    fn select(&mut self, id: String, cx: &mut Context<Self>) {
        self.selected = Some(id);
        cx.notify();
    }

    fn toggle_expanded(&mut self, key: String, cx: &mut Context<Self>) {
        if !self.expanded.remove(&key) {
            self.expanded.insert(key);
        }
        cx.notify();
    }

    fn switch(
        &self,
        id: impl Into<gpui::ElementId>,
        checked: bool,
        disabled: bool,
        target: Target,
        cx: &Context<Self>,
    ) -> Switch {
        Switch::new(id)
            .checked(checked)
            .disabled(disabled)
            .on_click(cx.listener(move |this, _: &bool, window, cx| {
                this.view
                    .update(cx, |view, cx| view.toggle_target(&target, window, cx));
            }))
    }

    /// 左侧一组：标题（单行省略）+ 三态徽标；选中行用导航选中底色。
    fn nav_row(
        &self,
        index: usize,
        group: &SyncScopeGroupDto,
        label: SharedString,
        selected: bool,
        translator: &Translator,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let extended = theme.extended().clone();
        let id = group.id.clone();
        let badge = toggle_state(&group.items).map(toggle_badge);
        h_flex()
            .id(("sync-scope-nav", index))
            .w_full()
            .items_center()
            .gap(tokens.spacing.sm)
            .px(tokens.spacing.sm)
            .py(tokens.spacing.xs)
            .rounded(tokens.radius.md)
            .cursor_pointer()
            .when(selected, |row| row.bg(extended.colors.nav_selected))
            .when(!selected, |row| {
                row.hover(|style| style.bg(extended.colors.nav_hover))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(tokens.typography.sm.size)
                    .line_height(tokens.typography.sm.line_height)
                    .when(selected, |text| {
                        text.font_weight(FontWeight::MEDIUM)
                            .text_color(extended.colors.nav_selected_foreground)
                    })
                    .when(!selected, |text| text.text_color(tokens.colors.foreground))
                    .child(label),
            )
            .when_some(badge, |row, badge| {
                row.child(badge_pill(badge, translator, cx))
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.select(id.clone(), cx);
            }))
            .into_any_element()
    }

    fn policy_row(
        &self,
        id: usize,
        depth: usize,
        collection: &str,
        switch: PolicySwitch,
        disabled: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let tokens = active_theme(cx).tokens().clone();
        let collection = collection.to_owned();
        let apply = switch.apply;
        let confirm_enable = switch.confirm_enable;
        h_flex()
            .w_full()
            .items_center()
            .gap(tokens.spacing.md)
            .py(tokens.spacing.xs)
            .pl(tokens.spacing.lg * depth as f32)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(tokens.spacing.xs)
                    .child(
                        div()
                            .text_size(tokens.typography.xs.size)
                            .line_height(tokens.typography.xs.line_height)
                            .text_color(tokens.colors.muted_foreground)
                            .child(switch.label),
                    )
                    .when_some(switch.description, |column, description| {
                        column.child(field_hint(description, cx))
                    }),
            )
            .child(
                Switch::new(("sync-policy-switch", id))
                    .checked(switch.checked)
                    .disabled(disabled)
                    .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                        let checked = *checked;
                        if checked && confirm_enable {
                            sync_dialogs::open_credentials_confirm(
                                &this.view,
                                collection.clone(),
                                window,
                                cx,
                            );
                            return;
                        }
                        this.view.update(cx, |view, cx| {
                            view.set_policy(&collection, checked, apply, cx);
                        });
                    })),
            )
            .into_any_element()
    }

    /// 集合展开后的内容：策略开关，再列成员。
    fn collection_body(
        &self,
        item: &SyncScopeItemDto,
        depth: usize,
        row: &RowContext<'_>,
        ids: &mut usize,
        out: &mut Vec<AnyElement>,
        cx: &Context<Self>,
    ) {
        for switch in policy_switches(item, row.translator) {
            out.push(self.policy_row(
                *ids,
                depth,
                &item.key,
                switch,
                row.disabled || !toggleable(item),
                cx,
            ));
            *ids += 1;
        }
        for child in &item.children {
            self.item_rows(child, depth, row, ids, out, cx);
        }
    }

    /// 一个范围项（设置键 / 集合 / 成员）一行；集合展开后列出策略开关与成员。
    fn item_rows(
        &self,
        item: &SyncScopeItemDto,
        depth: usize,
        row: &RowContext<'_>,
        ids: &mut usize,
        out: &mut Vec<AnyElement>,
        cx: &Context<Self>,
    ) {
        let id = *ids;
        *ids += 1;
        let is_collection = item.kind == SyncScopeItemKind::Collection;
        let expanded = is_collection && (row.searching || self.expanded.contains(&item.key));
        out.push(self.item_row(item, id, depth, expanded, row, cx));
        if expanded {
            self.collection_body(item, depth + 1, row, ids, out, cx);
        }
    }

    fn item_row(
        &self,
        item: &SyncScopeItemDto,
        id: usize,
        depth: usize,
        expanded: bool,
        row: &RowContext<'_>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let tokens = active_theme(cx).tokens().clone();
        let extended = active_theme(cx).extended().clone();
        let is_collection = item.kind == SyncScopeItemKind::Collection;
        let label = item_label(row.translator, item);
        let badge = state_badge(item.state, item.reason.as_deref());

        let left = h_flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(tokens.spacing.sm)
            .child(if is_collection {
                chevron(expanded, cx).into_any_element()
            } else {
                div().size(extended.icon.sm).flex_none().into_any_element()
            })
            .child(row_title(label, cx));
        let left = if is_collection {
            let key = item.key.clone();
            left.id(("sync-item-expand", id))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.toggle_expanded(key.clone(), cx);
                }))
                .into_any_element()
        } else {
            left.into_any_element()
        };
        h_flex()
            .w_full()
            .items_center()
            .gap(tokens.spacing.md)
            .py(tokens.spacing.xs)
            .pl(tokens.spacing.lg * depth as f32)
            .child(left)
            .when_some(badge, |row_el, badge| {
                row_el.child(badge_pill(badge, row.translator, cx))
            })
            .when(toggleable(item), |row_el| {
                row_el.child(self.switch(
                    ("sync-scope-switch", id),
                    item.synced,
                    row.disabled,
                    Target::Item(item.key.clone()),
                    cx,
                ))
            })
            .into_any_element()
    }

    /// 右侧详情：组标题 + 三态徽标 + 整组开关，其下为组内各项（可滚动）。
    fn detail(
        &self,
        full: &SyncScopeGroupDto,
        label: SharedString,
        items: &[SyncScopeItemDto],
        row: &RowContext<'_>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let extended = theme.extended().clone();
        let state = toggle_state(&full.items);
        let mut ids = 0usize;
        let mut rows = Vec::new();
        if single_collection(full) {
            for item in items {
                self.collection_body(item, 0, row, &mut ids, &mut rows, cx);
            }
        } else {
            for item in items {
                self.item_rows(item, 0, row, &mut ids, &mut rows, cx);
            }
        }
        // 滚动条叠在滚动区右缘：内容右侧留出滚动条通道，避免压住开关。
        let gutter = tokens.spacing.lg;
        let header = h_flex()
            .w_full()
            .flex_none()
            .items_center()
            .gap(tokens.spacing.md)
            .pb(tokens.spacing.sm)
            // 与下方滚动区同宽的右侧留白：整组开关与各项开关对齐成一列。
            .pr(gutter)
            .border_b(extended.stroke.thin)
            .border_color(extended.colors.hairline)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(tokens.typography.md.size)
                    .line_height(tokens.typography.md.line_height)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tokens.colors.foreground)
                    .child(label),
            )
            .when_some(state, |header, state| {
                header
                    .child(badge_pill(toggle_badge(state), row.translator, cx))
                    .child(self.switch(
                        "sync-scope-group-switch",
                        state == Toggle::On,
                        row.disabled,
                        Target::Group(full.id.clone()),
                        cx,
                    ))
            });
        v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap(tokens.spacing.xs)
            .child(header)
            .child(
                v_flex()
                    .id("sync-scope-detail")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scrollbar()
                    .child(v_flex().w_full().pr(gutter).children(rows)),
            )
            .into_any_element()
    }
}

impl Render for SyncScopeEditor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cx: &Context<Self> = cx;
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let extended = theme.extended().clone();
        let height = theme.text_extent(EDITOR_HEIGHT);
        let nav_width = theme.text_extent(NAV_WIDTH);
        let view = self.view.read(cx);
        let translator = view.host.read(cx).translator().read(cx).clone();
        let disabled = view.host.read(cx).controller.is_stale();
        let error = view.error.clone();
        let query = self.search.read(cx).value().to_string();
        let searching = !query.trim().is_empty();
        let needle = query.trim().to_lowercase();
        let row = RowContext {
            translator: &translator,
            searching,
            disabled,
        };
        let label = |item: &SyncScopeItemDto| item_label(&translator, item);

        // 过滤后的分组：(完整组, 标题, 命中的项)。命中组名保留整组。
        let groups: Vec<(
            &SyncScopeGroupDto,
            SharedString,
            Cow<'_, [SyncScopeItemDto]>,
        )> = view
            .scope
            .iter()
            .flat_map(|scope| scope.groups.iter())
            .filter_map(|group| {
                let group_label = t(&translator, group_label_key(&group.id));
                let items: Cow<'_, [SyncScopeItemDto]> =
                    if !searching || group_label.to_lowercase().contains(&needle) {
                        Cow::Borrowed(group.items.as_slice())
                    } else {
                        Cow::Owned(filter_items(&group.items, &query, &label))
                    };
                (!items.is_empty()).then_some((group, group_label, items))
            })
            .collect();
        let current = self
            .selected
            .as_deref()
            .and_then(|id| groups.iter().position(|(group, ..)| group.id == id))
            .unwrap_or(0);

        let body = if view.scope.is_none() {
            div().flex_1().into_any_element()
        } else if let Some((full, group_label, items)) = groups.get(current) {
            let nav: Vec<AnyElement> = groups
                .iter()
                .enumerate()
                .map(|(index, (group, group_label, _))| {
                    self.nav_row(
                        index,
                        group,
                        group_label.clone(),
                        index == current,
                        &translator,
                        cx,
                    )
                })
                .collect();
            h_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .items_stretch()
                .gap(tokens.spacing.md)
                .child(
                    v_flex()
                        .id("sync-scope-nav-list")
                        .flex_none()
                        .w(nav_width)
                        .min_h_0()
                        .gap(tokens.spacing.xxs)
                        .pr(tokens.spacing.lg)
                        .border_r(extended.stroke.thin)
                        .border_color(extended.colors.hairline)
                        .overflow_y_scrollbar()
                        .children(nav),
                )
                .child(self.detail(full, group_label.clone(), items, &row, cx))
                .into_any_element()
        } else {
            div()
                .flex_1()
                .w_full()
                .flex()
                .justify_center()
                .pt(tokens.spacing.xl)
                .text_size(tokens.typography.sm.size)
                .line_height(tokens.typography.sm.line_height)
                .text_color(tokens.colors.muted_foreground)
                .child(t(&translator, "syncScopeNoMatch"))
                .into_any_element()
        };

        v_flex()
            .w_full()
            .h(height)
            .min_h_0()
            .gap(tokens.spacing.md)
            .child(field_hint(t(&translator, "syncScopeDesc"), cx))
            .when_some(error, |column, error| {
                column.child(ui::notice(NoticeTone::Danger, error, cx))
            })
            .child(
                div().w_full().flex_none().child(
                    Input::new(&self.search)
                        .control(cx)
                        .w_full()
                        .cleanable(true)
                        .prefix(
                            Icon::new(FluxIcon::Search)
                                .size(extended.icon.md)
                                .text_color(extended.colors.text_tertiary),
                        ),
                ),
            )
            .child(body)
    }
}
