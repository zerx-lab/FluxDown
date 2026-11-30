//! 范围树：分组 / 项 / 成员的行渲染，以及开关、集合策略、展开的动作。

use std::borrow::Cow;

use fluxdown_protocol::sync_collections::RSS_SOURCES_SCOPE;
use fluxdown_protocol::{
    SyncCollectionPolicyDto, SyncCollectionPolicyParams, SyncDeletes, SyncIncoming, SyncPrefer,
    SyncScopeGroupDto, SyncScopeItemDto, SyncScopeItemKind, method,
};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::active_theme;
use gpui::{
    AnyElement, ClickEvent, Context, InteractiveElement as _, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement as _, Styled, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_component::{Disableable as _, h_flex, switch::Switch, v_flex};

use super::{SyncScopeView, badge_pill, chevron, row_title};
use crate::dialogs::sync as sync_dialogs;
use crate::sync_scope::{
    Toggle, filter_items, find_item, group_label_key, item_label, keys_to_set, state_badge,
    toggle_state, toggle_target, toggleable,
};
use crate::t;

/// 开关作用的目标：整组（组内顶层项）或单个项（只含它自己的键）。
#[derive(Clone, Debug)]
pub(super) enum Target {
    Group(String),
    Item(String),
}

fn group_key(id: &str) -> String {
    format!("group:{id}")
}

/// 一行树渲染共用的上下文。
pub(super) struct RowContext<'a> {
    translator: &'a Translator,
    /// 搜索中：分组与集合一律展开。
    searching: bool,
    disabled: bool,
}

/// 集合下的一个策略开关：文案、当前值与写回策略的函数。
struct PolicySwitch {
    label: SharedString,
    checked: bool,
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
            checked: policy.incoming == SyncIncoming::Ask,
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
            checked: policy.deletes == SyncDeletes::Keep,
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
            checked: policy.rss_auto_download,
            apply: |policy, value| policy.rss_auto_download = value,
        });
    }
    switches
}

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

    fn set_policy(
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

    fn toggle_expanded(&mut self, key: String, cx: &mut Context<Self>) {
        if !self.expanded.remove(&key) {
            self.expanded.insert(key);
        }
        cx.notify();
    }

    fn switch(
        &self,
        id: usize,
        checked: bool,
        disabled: bool,
        target: Target,
        cx: &mut Context<Self>,
    ) -> Switch {
        Switch::new(("sync-scope-switch", id))
            .checked(checked)
            .disabled(disabled)
            .on_click(cx.listener(move |this, _: &bool, window, cx| {
                this.toggle_target(&target, window, cx);
            }))
    }

    fn policy_row(
        &self,
        id: usize,
        depth: usize,
        collection: &str,
        switch: PolicySwitch,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tokens = active_theme(cx).tokens().clone();
        let collection = collection.to_owned();
        let apply = switch.apply;
        h_flex()
            .w_full()
            .items_center()
            .gap(tokens.spacing.md)
            .py(tokens.spacing.xxs)
            .pl(tokens.spacing.lg * depth as f32)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(tokens.typography.xs.size)
                    .line_height(tokens.typography.xs.line_height)
                    .text_color(tokens.colors.muted_foreground)
                    .child(switch.label),
            )
            .child(
                Switch::new(("sync-policy-switch", id))
                    .checked(switch.checked)
                    .disabled(disabled)
                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                        this.set_policy(&collection, *checked, apply, cx);
                    })),
            )
            .into_any_element()
    }

    /// 一个范围项（设置键 / 集合 / 成员）一行；集合展开后列出策略开关与成员。
    fn item_rows(
        &self,
        item: &SyncScopeItemDto,
        depth: usize,
        row: &RowContext<'_>,
        ids: &mut usize,
        out: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        let id = *ids;
        *ids += 1;
        let is_collection = item.kind == SyncScopeItemKind::Collection;
        let expanded = is_collection && (row.searching || self.expanded.contains(&item.key));
        out.push(self.item_row(item, id, depth, expanded, row, cx));
        if !expanded {
            return;
        }
        for switch in policy_switches(item, row.translator) {
            out.push(self.policy_row(*ids, depth + 1, &item.key, switch, row.disabled, cx));
            *ids += 1;
        }
        for child in &item.children {
            self.item_rows(child, depth + 1, row, ids, out, cx);
        }
    }

    fn item_row(
        &self,
        item: &SyncScopeItemDto,
        id: usize,
        depth: usize,
        expanded: bool,
        row: &RowContext<'_>,
        cx: &mut Context<Self>,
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
            .py(tokens.spacing.xxs)
            .pl(tokens.spacing.lg * depth as f32)
            .child(left)
            .when_some(badge, |row_el, badge| {
                row_el.child(badge_pill(badge, row.translator, cx))
            })
            .when(toggleable(item), |row_el| {
                row_el.child(self.switch(
                    id,
                    item.synced,
                    row.disabled,
                    Target::Item(item.key.clone()),
                    cx,
                ))
            })
            .into_any_element()
    }

    /// 分组行：展开箭头 + 标题（部分同步时带「部分」说明）+ 汇总开关。
    fn group_row(
        &self,
        group: &SyncScopeGroupDto,
        label: SharedString,
        id: usize,
        row: &RowContext<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tokens = active_theme(cx).tokens().clone();
        let extended = active_theme(cx).extended().clone();
        let key = group_key(&group.id);
        let expanded = row.searching || self.expanded.contains(&key);
        let state = toggle_state(&group.items);
        let left = h_flex()
            .id(("sync-group-expand", id))
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(tokens.spacing.sm)
            .cursor_pointer()
            .child(chevron(expanded, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_size(tokens.typography.sm.size)
                            .line_height(tokens.typography.sm.line_height)
                            .text_color(tokens.colors.foreground)
                            .child(label),
                    )
                    .when(state == Some(Toggle::Mixed), |column| {
                        column.child(
                            div()
                                .text_size(tokens.typography.xs.size)
                                .line_height(tokens.typography.xs.line_height)
                                .text_color(extended.colors.text_tertiary)
                                .child(t(row.translator, "syncScopeMixed")),
                        )
                    }),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.toggle_expanded(key.clone(), cx);
            }));
        h_flex()
            .w_full()
            .items_center()
            .gap(tokens.spacing.md)
            .py(tokens.spacing.xs)
            .child(left)
            .when_some(state, |header, state| {
                header.child(self.switch(
                    id,
                    state == Toggle::On,
                    row.disabled,
                    Target::Group(group.id.clone()),
                    cx,
                ))
            })
            .into_any_element()
    }

    pub(super) fn tree(
        &self,
        translator: &Translator,
        query: &str,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(scope) = &self.scope else {
            return Vec::new();
        };
        let searching = !query.trim().is_empty();
        let needle = query.trim().to_lowercase();
        let row = RowContext {
            translator,
            searching,
            disabled,
        };
        let label = |item: &SyncScopeItemDto| item_label(translator, item);
        let mut ids = 0usize;
        let mut out = Vec::new();
        for group in &scope.groups {
            let group_label = t(translator, group_label_key(&group.id));
            let items: Cow<'_, [SyncScopeItemDto]> =
                if !searching || group_label.to_lowercase().contains(&needle) {
                    Cow::Borrowed(group.items.as_slice())
                } else {
                    Cow::Owned(filter_items(&group.items, query, &label))
                };
            if items.is_empty() {
                continue;
            }
            // 只含一个集合的分组（RSS / Webhook）：集合行即分组行。
            if group.items.len() == 1 && group.items[0].kind == SyncScopeItemKind::Collection {
                for item in items.iter() {
                    self.item_rows(item, 0, &row, &mut ids, &mut out, cx);
                }
                continue;
            }
            let id = ids;
            ids += 1;
            out.push(self.group_row(group, group_label, id, &row, cx));
            if searching || self.expanded.contains(&group_key(&group.id)) {
                for item in items.iter() {
                    self.item_rows(item, 1, &row, &mut ids, &mut out, cx);
                }
            }
        }
        out
    }
}
