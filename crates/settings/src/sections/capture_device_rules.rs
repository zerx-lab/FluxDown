use std::collections::{HashMap, HashSet};

use fluxdown_ui_components::{
    ButtonVariant, ControlExt as _, FluxIcon, dialog_title, field_error, form, form_field,
};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::active_theme;
use gpui::{
    Anchor, App, AppContext as _, ClickEvent, Context, Entity, IntoElement, ParentElement, Render,
    SharedString, Styled, Window, div, prelude::FluentBuilder as _,
};
use gpui_component::{
    Disableable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};

use super::SectionContext;
use crate::{
    store::SettingsStore,
    ui::{
        SettingsRow, SettingsSection, SettingsTab, body_text, dialog_footer, empty_state,
        meta_text, row_button, row_danger_button,
    },
};

use fluxdown_protocol::capture_link::{capture_device_rule as rule, capture_extension};

const PREF: &str = "download.capture_device_rules";

fn rules(store: &SettingsStore) -> &str {
    store
        .pref(PREF)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
}

#[derive(Clone)]
struct Existing {
    index: usize,
    line: String,
}

fn edit_rules(raw: &str, existing: Option<&Existing>, replacement: Option<&str>) -> Option<String> {
    let mut lines = raw.lines().collect::<Vec<_>>();
    if let Some(existing) = existing {
        if lines.get(existing.index) != Some(&existing.line.as_str()) {
            return None;
        }
        if let Some(replacement) = replacement {
            *lines.get_mut(existing.index)? = replacement;
        } else {
            lines.remove(existing.index);
        }
    } else {
        lines.push(replacement?);
    }
    Some(lines.join("\n"))
}

struct RuleDevice {
    target: String,
    label: String,
}

fn targets(store: &SettingsStore) -> Vec<RuleDevice> {
    let (cloud, links) = store.capture_devices();
    let current = store
        .session()
        .map(|session| session.device.device_id.as_str());
    let mut cloud_ids = HashSet::new();
    let mut choices = Vec::with_capacity(cloud.len() + links.len());
    for device in cloud {
        let id = device.device_id.as_str();
        if !device.is_current && Some(id) != current && !id.is_empty() && cloud_ids.insert(id) {
            choices.push((format!("cloud:{id}"), id, device.name.trim()));
        }
    }
    let mut link_ids = HashSet::new();
    for device in links {
        let id = device.fingerprint.as_str();
        if device.revoked || id.is_empty() || !link_ids.insert(id) {
            continue;
        }
        choices.push((format!("link:{id}"), id, device.name.trim()));
    }
    label_targets(choices)
}

fn abbreviate_name(name: &str) -> String {
    let mut chars = name.chars();
    let mut label: String = chars.by_ref().take(32).collect();
    if chars.next().is_some() {
        label.push('…');
    }
    label
}

fn id_suffix(id: &str, width: usize) -> &str {
    let start = id
        .char_indices()
        .rev()
        .nth(width - 1)
        .map_or(0, |(index, _)| index);
    &id[start..]
}

fn identifying_code<'a>(target: &'a str, id: &'a str, ids: &[&str]) -> &'a str {
    if ids.iter().filter(|other| **other == id).nth(1).is_some() {
        // The same ID can exist in both the cloud and pairing namespaces.
        return target;
    }
    let shared_suffix = ids
        .iter()
        .copied()
        .filter(|other| *other != id)
        .map(|other| {
            other
                .chars()
                .rev()
                .zip(id.chars().rev())
                .take_while(|(left, right)| left == right)
                .count()
        })
        .max()
        .unwrap_or_default();
    id_suffix(id, (shared_suffix + 1).max(6))
}

fn label_targets(choices: Vec<(String, &str, &str)>) -> Vec<RuleDevice> {
    let ids: Vec<_> = choices.iter().map(|(_, id, _)| *id).collect();
    let shortened: Vec<_> = choices
        .iter()
        .map(|(_, _, name)| abbreviate_name(name))
        .collect();
    let mut counts = HashMap::new();
    for name in &shortened {
        *counts.entry(name.as_str()).or_insert(0) += 1;
    }
    let mut qualified = HashSet::new();
    choices
        .into_iter()
        .zip(&shortened)
        .map(|((target, id, _), name)| {
            let label = if !name.is_empty() && counts[name.as_str()] == 1 {
                name.clone()
            } else {
                let code = identifying_code(&target, id, &ids);
                // Put the identifier first so it remains visible in narrow rows.
                let rest = if name.is_empty() {
                    String::new()
                } else {
                    format!(" · {name}")
                };
                let mut label = format!("{code}{rest}");
                let mut ordinal = 2;
                while counts.contains_key(label.as_str()) || !qualified.insert(label.clone()) {
                    label = format!("{code}-{ordinal}{rest}");
                    ordinal += 1;
                }
                label
            };
            RuleDevice { target, label }
        })
        .collect()
}

/// 有效规则条数。
pub(super) fn count(store: &SettingsStore) -> usize {
    rules(store)
        .lines()
        .filter(|line| rule(line).is_some())
        .count()
}

pub(super) fn tab(ctx: &SectionContext, id: &'static str, cx: &App) -> SettingsTab {
    let store = ctx.store();
    let translator = ctx.translator.clone();
    let has_devices = !targets(ctx.store.read(cx)).is_empty();
    let tab = ctx.subtab(id, "DeviceRules").section(list_section(ctx));
    if !has_devices {
        return tab;
    }
    tab.action(move |cx| {
        let store = store.clone();
        let translator = translator.clone();
        let state = store.read(cx);
        let disabled = state.is_read_only() || state.preference_pending(PREF);
        row_button(
            "capture-rule-add",
            translator.text("captureDeviceRuleAdd").to_owned(),
            ButtonVariant::Primary,
            cx,
        )
        .disabled(disabled)
        .on_click(move |_, window, cx| {
            open_editor(store.clone(), translator.clone(), None, window, cx)
        })
        .into_any_element()
    })
}

fn list_section(ctx: &SectionContext) -> SettingsSection {
    let store = ctx.store();
    let translator = ctx.translator.clone();
    let empty_title = ctx.t("setRulesEmpty");
    let empty_desc = ctx.t("setDeviceRulesEmptyDesc");
    SettingsSection::new()
        .subtitle(ctx.t("setSubDeviceRulesNote"))
        .row(
            SettingsRow::custom(move |disabled, _, _, cx: &mut App| {
                let gap = active_theme(cx).tokens().spacing.sm;
                let state = store.read(cx);
                let choices = targets(state);
                let disabled = disabled || state.is_read_only() || state.preference_pending(PREF);
                let mut column = v_flex().w_full().gap(gap);
                for (index, line) in rules(state).lines().enumerate() {
                    let Some((suffix, target)) = rule(line) else {
                        continue;
                    };
                    let label = choices
                        .iter()
                        .find(|choice| choice.target == target)
                        .map_or_else(
                            || {
                                translator
                                    .text("captureRoutingDeviceUnavailable")
                                    .to_owned()
                            },
                            |choice| choice.label.clone(),
                        );
                    let existing = Existing {
                        index,
                        line: line.to_owned(),
                    };
                    let edit_item = existing.clone();
                    let edit_store = store.clone();
                    let edit_translator = translator.clone();
                    let delete_store = store.clone();
                    column = column.child(
                        h_flex()
                            .w_full()
                            .gap(gap)
                            .items_center()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(body_text(cx).truncate().child(suffix.to_owned()))
                                    .child(meta_text(cx).truncate().child(label)),
                            )
                            .child(
                                row_button(
                                    ("capture-rule-edit", index),
                                    translator.text("captureDeviceRuleEdit").to_owned(),
                                    ButtonVariant::Secondary,
                                    cx,
                                )
                                .disabled(disabled)
                                .on_click(move |_, window, cx| {
                                    open_editor(
                                        edit_store.clone(),
                                        edit_translator.clone(),
                                        Some(edit_item.clone()),
                                        window,
                                        cx,
                                    )
                                }),
                            )
                            .child(
                                row_danger_button(
                                    ("capture-rule-delete", index),
                                    translator.text("delete").to_owned(),
                                    cx,
                                )
                                .disabled(disabled)
                                .on_click(move |_, _, cx| {
                                    delete_store.update(cx, |store, cx| {
                                        if let Some(raw) =
                                            edit_rules(rules(store), Some(&existing), None)
                                        {
                                            store.set_pref_str(PREF, raw, cx);
                                        }
                                    });
                                }),
                            ),
                    );
                }
                let no_devices = choices.is_empty().then(|| {
                    SharedString::from(translator.text("captureDeviceRuleNoDevices").to_owned())
                });
                if count(store.read(cx)) == 0 {
                    return empty_state(
                        FluxIcon::HardDrive,
                        empty_title.clone(),
                        no_devices.unwrap_or_else(|| empty_desc.clone()),
                        cx,
                    )
                    .into_any_element();
                }
                column
                    .children(no_devices.map(|text| meta_text(cx).child(text)))
                    .into_any_element()
            })
            .keywords([
                ctx.t("setSubDeviceRules"),
                ctx.t("captureDeviceRuleExtension"),
            ]),
        )
}

struct Editor {
    store: Entity<SettingsStore>,
    translator: Translator,
    existing: Option<Existing>,
    suffix: Entity<InputState>,
    target: Option<String>,
}

fn open_editor(
    store: Entity<SettingsStore>,
    translator: Translator,
    existing: Option<Existing>,
    window: &mut Window,
    cx: &mut App,
) {
    let title = SharedString::from(translator.text(if existing.is_some() {
        "captureDeviceRuleEdit"
    } else {
        "captureDeviceRuleAdd"
    }));
    let view = cx.new(|cx| {
        let (suffix, target) = existing
            .as_ref()
            .and_then(|existing| rule(&existing.line))
            .map_or(("", None), |(suffix, target)| {
                (suffix, Some(target.to_owned()))
            });
        let suffix = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(suffix.to_owned())
                .placeholder("jpg, png, webp")
        });
        cx.subscribe(&suffix, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        Editor {
            store,
            translator,
            existing,
            suffix,
            target,
        }
    });
    let input = view.read(cx).suffix.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        let view = view.clone();
        dialog
            .title(dialog_title(title.clone(), cx))
            .w(active_theme(cx).text_extent(480.))
            .content(move |content, _, _| content.child(view.clone()))
    });
    input.update(cx, |input, cx| input.focus(window, cx));
}

impl Render for Editor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let text = |key| SharedString::from(self.translator.text(key));
        let state = self.store.read(cx);
        let current = self.target.clone();
        let choices = targets(state);
        let label = current
            .as_ref()
            .and_then(|target| choices.iter().find(|choice| &choice.target == target))
            .map_or_else(
                || {
                    text(if current.is_some() {
                        "captureRoutingDeviceUnavailable"
                    } else {
                        "captureDeviceRuleTarget"
                    })
                },
                |choice| choice.label.clone().into(),
            );
        let disabled = state.is_read_only() || state.preference_pending(PREF);
        let target_available = current
            .as_ref()
            .is_some_and(|target| choices.iter().any(|choice| &choice.target == target));
        let suffix = self.suffix.read(cx).value();
        let valid = suffix
            .split(',')
            .all(|value| capture_extension(value).is_some());
        let show_error = !suffix.trim().is_empty() && !valid;
        let view = cx.weak_entity();
        let theme = active_theme(cx);
        let menu_max_h = (theme.density().nav_row * 8.).min(window.viewport_size().height * 0.5);
        let gap = theme.tokens().spacing.md;
        let no_devices = choices.is_empty();
        let picker = Button::new("capture-rule-target")
            .outline()
            .control(cx)
            .w_full()
            .label(label)
            .dropdown_caret(true)
            .disabled(disabled || no_devices)
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                choices
                    .iter()
                    .fold(menu.scrollable(true).max_h(menu_max_h), |menu, choice| {
                        let checked = current.as_ref() == Some(&choice.target);
                        let id = choice.target.clone();
                        let view = view.clone();
                        menu.item(
                            PopupMenuItem::new(choice.label.clone())
                                .checked(checked)
                                .on_click(move |_, _, cx| {
                                    if let Some(view) = view.upgrade() {
                                        view.update(cx, |this, cx| {
                                            this.target = Some(id.clone());
                                            cx.notify();
                                        });
                                    }
                                }),
                        )
                    })
            });
        div()
            .flex()
            .flex_col()
            .w_full()
            .gap(gap)
            .child(
                form(cx)
                    .child(form_field(
                        text("captureDeviceRuleExtension"),
                        Input::new(&self.suffix)
                            .control(cx)
                            .w_full()
                            .disabled(disabled),
                        None,
                        cx,
                    ))
                    .when(show_error, |form| {
                        form.child(field_error(text("captureDeviceRuleExtensionInvalid"), cx))
                    })
                    .child(form_field(
                        text("captureDeviceRuleTarget"),
                        picker,
                        no_devices.then(|| text("captureDeviceRuleNoDevices")),
                        cx,
                    )),
            )
            .child(dialog_footer(
                None,
                [
                    Button::new("capture-rule-cancel")
                        .outline()
                        .control(cx)
                        .label(text("cancel"))
                        .on_click(|_, window, cx| window.close_dialog(cx))
                        .into_any_element(),
                    Button::new("capture-rule-save")
                        .primary()
                        .control(cx)
                        .label(text("confirm"))
                        .disabled(disabled || !valid || !target_available)
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| this.save(window, cx)),
                        )
                        .into_any_element(),
                ],
                cx,
            ))
    }
}

impl Editor {
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let suffix = self.suffix.read(cx).value();
        let Some(extensions) = suffix
            .split(',')
            .map(capture_extension)
            .collect::<Option<Vec<_>>>()
        else {
            return;
        };
        let Some(target) = self.target.as_deref() else {
            return;
        };
        let state = self.store.read(cx);
        if state.is_read_only()
            || state.preference_pending(PREF)
            || !targets(state).iter().any(|choice| choice.target == target)
        {
            return;
        }
        let replacement = format!("{}={target}", extensions.join(",").to_ascii_lowercase());
        if let Some(raw) = edit_rules(rules(state), self.existing.as_ref(), Some(&replacement)) {
            self.store
                .update(cx, |store, cx| store.set_pref_str(PREF, raw, cx));
        }
        window.close_dialog(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{Existing, abbreviate_name, edit_rules, label_targets, rule};

    #[test]
    fn rules_are_edited_in_place_without_reordering_or_dropping_other_lines() {
        let raw = "invalid\n .APK = cloud:one \napk=link:two";
        let existing = Existing {
            index: 1,
            line: " .APK = cloud:one ".to_owned(),
        };
        assert_eq!(rule(&existing.line), Some((".APK", "cloud:one")));
        assert_eq!(rule("..apk=cloud:one"), None);
        assert_eq!(rule("exe=link:"), None);
        assert_eq!(
            edit_rules(raw, Some(&existing), Some("apk=cloud:three")).as_deref(),
            Some("invalid\napk=cloud:three\napk=link:two")
        );
        assert_eq!(
            edit_rules(raw, Some(&existing), None).as_deref(),
            Some("invalid\napk=link:two")
        );
        assert_eq!(edit_rules("apk=link:two", Some(&existing), None), None);
    }

    #[test]
    fn device_labels_disambiguate_colliding_abbreviations_and_short_ids() {
        let prefix = "行💻".repeat(16);
        let lab = format!("{prefix} Lab");
        let home = format!("{prefix} Home");
        let base = format!("{prefix}…");
        assert_eq!(abbreviate_name(&lab), base);
        assert_eq!(abbreviate_name(&home), base);

        let devices = label_targets(vec![
            ("cloud:first123456".to_owned(), "first123456", &lab),
            ("link:second123456".to_owned(), "second123456", &home),
            ("link:another000000".to_owned(), "another000000", ""),
            ("cloud:tablet".to_owned(), "tablet", "Tablet"),
        ]);
        assert_eq!(devices[0].label, format!("t123456 · {base}"));
        assert_eq!(devices[1].label, format!("d123456 · {base}"));
        assert_eq!(devices[2].label, "000000");
        assert_eq!(devices[3].label, "Tablet");

        let same_id = label_targets(vec![
            ("cloud:abc123".to_owned(), "abc123", "Laptop"),
            ("link:abc123".to_owned(), "abc123", "Laptop"),
        ]);
        assert_eq!(same_id[0].label, "cloud:abc123 · Laptop");
        assert_eq!(same_id[1].label, "link:abc123 · Laptop");
    }
}
