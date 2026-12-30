//! Edit the daemon's single BT policy as one revision-checked change, never a sequence of
//! intermediate policies that an unattended import could observe.

use fluxdown_ui_components::{
    ButtonVariant, ControlExt as _, dialog_scroll_body, dialog_title, field_error, form, form_field,
};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::active_theme;
use gpui::{
    App, AppContext as _, ClickEvent, Context, Div, Entity, IntoElement, ParentElement, Render,
    SharedString, Styled, Window, px,
};
use gpui_component::{
    WindowExt as _, h_flex,
    input::{Input, InputState},
    switch::Switch,
    v_flex,
};
use serde::{Deserialize, Serialize};

use super::text;
use crate::store::SettingsStore;
use crate::store::drop_folder::{Action, RULE_KEY};
use crate::ui::{body_text, dialog_footer, meta_text, row_button};

const fn version() -> u32 {
    1
}

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Policy {
    #[serde(default = "version")]
    format_version: u32,
    enabled: bool,
    include_extensions: Vec<String>,
    exclude_extensions: Vec<String>,
    #[serde(rename = "minSizeMiB")]
    min_size_mib: u32,
    keep_subtitles: bool,
}

fn valid_extensions(list: &[String]) -> bool {
    list.len() <= 64
        && list.iter().all(|ext| {
            (1..=16).contains(&ext.len()) && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}

impl Policy {
    fn read(raw: &str) -> Result<Self, &'static str> {
        if raw.is_empty() {
            return Ok(Self::default());
        }
        let policy: Self = serde_json::from_str(raw).map_err(|_| "dropRuleReadOnly")?;
        (raw.trim_start().starts_with('{')
            && policy.format_version == version()
            && valid_extensions(&policy.include_extensions)
            && valid_extensions(&policy.exclude_extensions)
            && policy.min_size_mib <= 1_048_576)
            .then_some(policy)
            .ok_or("dropRuleReadOnly")
    }

    fn encode(
        enabled: bool,
        include: &str,
        exclude: &str,
        minimum: &str,
        keep_subtitles: bool,
    ) -> Result<String, &'static str> {
        let extensions = |value: &str| {
            let list: Vec<_> = value
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|s| !s.is_empty())
                .take(65)
                .map(str::to_owned)
                .collect();
            ((value.trim().is_empty() || !list.is_empty()) && valid_extensions(&list))
                .then_some(list)
                .ok_or("dropRuleInvalidExtensions")
        };
        let minimum = minimum.trim();
        let min_size_mib = minimum
            .parse::<u32>()
            .ok()
            .filter(|size| *size <= 1_048_576 && minimum.bytes().all(|b| b.is_ascii_digit()))
            .ok_or("dropRuleInvalidSize")?;
        serde_json::to_string(&Self {
            format_version: version(),
            enabled,
            include_extensions: extensions(include)?,
            exclude_extensions: extensions(exclude)?,
            min_size_mib,
            keep_subtitles,
        })
        .map_err(|_| "dropFolderCode_failed")
    }
}

pub(super) fn row(
    store: &Entity<SettingsStore>,
    translator: &Translator,
    enabled: bool,
    busy: bool,
    cx: &App,
) -> Div {
    let snapshot = store.read(cx);
    let policy = match Policy::read(snapshot.daemon_value(RULE_KEY).unwrap_or_default()) {
        Ok(policy) => policy,
        Err(key) => {
            return v_flex()
                .w_full()
                .child(body_text(cx).child(text(translator, "dropRuleTitle")))
                .child(field_error(text(translator, key), cx));
        }
    };
    let revision = snapshot.drop_rule_revision();
    let store = store.clone();
    let translator = translator.clone();
    let label = if enabled { "dropRuleOn" } else { "dropRuleOff" };
    h_flex()
        .w_full()
        .gap(active_theme(cx).tokens().spacing.sm)
        .child(
            body_text(cx)
                .flex_1()
                .min_w_0()
                .child(text(&translator, label)),
        )
        .child(
            row_button(
                "drop-rule-edit",
                text(&translator, "menuEdit"),
                ButtonVariant::Secondary,
                cx,
            )
            .disabled(busy)
            .on_click(move |_, window, cx| {
                open(&store, &translator, &policy, revision, window, cx)
            }),
        )
}

struct Editor {
    store: Entity<SettingsStore>,
    translator: Translator,
    revision: u64,
    request: u64,
    enabled: bool,
    keep: bool,
    include: Entity<InputState>,
    exclude: Entity<InputState>,
    minimum: Entity<InputState>,
    error: Option<&'static str>,
}

fn open(
    store: &Entity<SettingsStore>,
    translator: &Translator,
    policy: &Policy,
    revision: u64,
    window: &mut Window,
    cx: &mut App,
) {
    let title = text(translator, "dropRuleTitle");
    let request = store.read(cx).drop_folder.request;
    let view = cx.new(|cx| {
        let mut input =
            |value: String| cx.new(|cx| InputState::new(window, cx).default_value(value));
        Editor {
            store: store.clone(),
            translator: translator.clone(),
            revision,
            request,
            enabled: policy.enabled,
            keep: policy.keep_subtitles,
            include: input(policy.include_extensions.join(", ")),
            exclude: input(policy.exclude_extensions.join(", ")),
            minimum: input(policy.min_size_mib.to_string()),
            error: None,
        }
    });
    let focus = view.read(cx).include.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        let view = view.clone();
        dialog
            .title(dialog_title(title.clone(), cx))
            .w(active_theme(cx).text_extent(520.))
            .content(move |content, _, _| content.min_h_0().child(view.clone()))
    });
    focus.update(cx, |input, cx| input.focus(window, cx));
}

impl Editor {
    fn t(&self, key: &str) -> SharedString {
        text(&self.translator, key)
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let policy = match Policy::encode(
            self.enabled,
            &self.include.read(cx).value(),
            &self.exclude.read(cx).value(),
            &self.minimum.read(cx).value(),
            self.keep,
        ) {
            Ok(policy) => policy,
            Err(key) => {
                self.error = Some(key);
                cx.notify();
                return;
            }
        };
        let action = Action::Rules {
            revision: self.revision,
            policy,
        };
        self.store.update(cx, |store, cx| {
            store.request_drop_folder(action, self.request, cx);
        });
        window.close_dialog(cx);
    }

    fn toggle(&self, key: &'static str, keep: bool, cx: &mut Context<Self>) -> Div {
        h_flex()
            .w_full()
            .gap(active_theme(cx).tokens().spacing.sm)
            .child(body_text(cx).flex_1().min_w_0().child(self.t(key)))
            .child(
                Switch::new(key)
                    .checked(if keep { self.keep } else { self.enabled })
                    .on_click(cx.listener(move |this, value: &bool, _, cx| {
                        if keep {
                            this.keep = *value;
                        } else {
                            this.enabled = *value;
                        }
                        cx.notify();
                    })),
            )
    }
}

impl Render for Editor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let spacing = active_theme(cx).tokens().spacing;
        let mut body = form(cx)
            .child(self.toggle("dropRuleEnable", false, cx))
            .child(meta_text(cx).child(self.t("dropRuleHint")));
        for (key, input) in [
            ("dropRuleInclude", &self.include),
            ("dropRuleExclude", &self.exclude),
            ("dropRuleSize", &self.minimum),
        ] {
            body = body.child(form_field(
                self.t(key),
                Input::new(input).control(cx).w_full(),
                None,
                cx,
            ));
        }
        body = body.child(self.toggle("dropRuleKeep", true, cx));
        if let Some(error) = self.error {
            body = body.child(field_error(self.t(error), cx));
        }
        let cancel = row_button(
            "drop-rule-cancel",
            self.t("cancel"),
            ButtonVariant::Secondary,
            cx,
        )
        .on_click(|_, window, cx| window.close_dialog(cx));
        let save = row_button(
            "drop-rule-save",
            self.t("dropRuleSave"),
            ButtonVariant::Primary,
            cx,
        )
        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.submit(window, cx)));
        v_flex()
            .w_full()
            .min_h_0()
            .gap(spacing.lg)
            .child(dialog_scroll_body(
                "drop-rule-body",
                Some(px(480.)),
                body,
                cx,
            ))
            .child(dialog_footer(
                None,
                [cancel.into_any_element(), save.into_any_element()],
                cx,
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::Policy;

    #[test]
    fn zero_match_edit_preserves_exclusions_and_subtitles_when_reopened() {
        let fresh = Policy::read("").unwrap();
        assert!(!fresh.enabled);
        let first = Policy::encode(true, "mkv", "exe, bin", "64", true).unwrap();
        let current = Policy::read(&first).unwrap();
        let updated = Policy::encode(
            current.enabled,
            "mkv, MP4",
            &current.exclude_extensions.join(","),
            "0",
            current.keep_subtitles,
        )
        .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&updated).unwrap(),
            serde_json::json!({
                "formatVersion": 1, "enabled": true, "includeExtensions": ["mkv", "MP4"],
                "excludeExtensions": ["exe", "bin"], "minSizeMiB": 0, "keepSubtitles": true,
            })
        );
    }

    #[test]
    fn invalid_filters_never_silently_become_unrestricted() {
        for invalid in [
            ", ,",
            ".mp4",
            "*.mkv",
            "中文",
            "12345678901234567",
            &"avi,".repeat(65),
        ] {
            assert!(Policy::encode(true, invalid, "", "0", false).is_err());
        }
        for invalid in ["", "-1", "1.5", "1048577", "+2"] {
            assert!(Policy::encode(true, "", "", invalid, false).is_err());
        }
        assert!(Policy::encode(true, "", "", "1048576", false).is_ok());
    }

    #[test]
    fn unreadable_saved_policies_are_read_only_not_empty_drafts() {
        let future = r#"{"formatVersion":2,"enabled":true,"includeExtensions":["mkv"],"excludeExtensions":[],"minSizeMiB":0,"keepSubtitles":true}"#;
        for raw in ["{", "{\"enabled\":true}", future] {
            assert!(matches!(Policy::read(raw), Err("dropRuleReadOnly")));
        }
    }
}
