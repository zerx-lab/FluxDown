//! Webhook 端点的云同步呈现：「已同步」徽标，以及其他设备新增、本机缺凭据的端点草稿
//! （占位行 + 补填表单）。数据来自 agent，补填提交即 `agent.sync.acceptPending`。

use std::rc::Rc;

use fluxdown_protocol::sync_collections::{WEBHOOK_ENDPOINTS_SCOPE, member_key};
use fluxdown_protocol::{SyncPendingDto, SyncScopeItemState};
use fluxdown_ui_components::{
    ButtonVariant, FillField, FillFuture, FillSpec, FillSubmit, humanize_field, is_secret_field,
    open_fill_dialog, tooltip_view,
};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::active_theme;
use gpui::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement as _, ParentElement,
    SharedString, StatefulInteractiveElement as _, Styled, div, prelude::FluentBuilder as _,
};
use gpui_component::{h_flex, v_flex};
use serde_json::Value;

use crate::store::{SettingsStore, rpc_error_text};
use crate::ui::{body_text, meta_text, row_button};

/// 端点在同步范围树里的成员键。
pub(super) fn endpoint_key(endpoint_id: &str) -> String {
    member_key(WEBHOOK_ENDPOINTS_SCOPE, endpoint_id)
}

/// 端点名旁的「已同步」徽标：端点正参与云同步时显示；悬停提示最近一次改动它的设备。
pub(super) fn synced_badge(
    store: &SettingsStore,
    translator: &Translator,
    endpoint_id: &str,
    cx: &App,
) -> Option<AnyElement> {
    let member = store.sync_member(&endpoint_key(endpoint_id))?;
    if !member.synced
        || !matches!(
            member.state,
            SyncScopeItemState::Synced | SyncScopeItemState::Dirty
        )
    {
        return None;
    }
    let theme = active_theme(cx);
    let info = theme.extended().colors.info;
    let caption = theme.extended().caption;
    let spacing = theme.tokens().spacing;
    let label = SharedString::from(translator.text("syncBadgeSynced").to_owned());
    let from = member.last_device.as_deref().map(|device| {
        SharedString::from(translator.text_with("syncPendingFrom", &[("device", device)]))
    });
    Some(
        div()
            .id(SharedString::from(format!("webhook-synced-{endpoint_id}")))
            .flex_none()
            .px(spacing.sm)
            .py(spacing.xxs)
            .rounded(theme.components().badge_radius)
            .bg(info.opacity(0.1))
            .text_size(caption.size)
            .line_height(caption.line_height)
            .text_color(info)
            .when_some(from, |badge, from| {
                badge.tooltip(move |window, cx| tooltip_view(from.clone(), window, cx))
            })
            .child(label)
            .into_any_element(),
    )
}

/// 草稿占位行：名称 + 「来自其他设备，补填后才能使用」+ 补填按钮。
pub(super) fn draft_row(
    store: &Entity<SettingsStore>,
    translator: &Translator,
    draft: &SyncPendingDto,
    disabled: bool,
    cx: &App,
) -> AnyElement {
    let tokens = active_theme(cx).tokens();
    let hint = match draft.source_device.as_deref() {
        Some(device) => format!(
            "{} · {}",
            translator.text("syncDraftRowHint"),
            translator.text_with("syncPendingFrom", &[("device", device)])
        ),
        None => translator.text("syncDraftRowHint").to_owned(),
    };
    let fill_store = store.clone();
    let fill_translator = translator.clone();
    let fill_draft = draft.clone();
    h_flex()
        .id(SharedString::from(format!("webhook-draft-{}", draft.id)))
        .w_full()
        .items_center()
        .gap(tokens.spacing.sm)
        .px(tokens.spacing.sm)
        .py(tokens.spacing.xs)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(tokens.spacing.xxs)
                .child(body_text(cx).child(SharedString::from(draft.label.clone())))
                .child(meta_text(cx).child(SharedString::from(hint))),
        )
        .child(
            row_button(
                SharedString::from(format!("webhook-draft-fill-{}", draft.id)),
                translator.text("syncPendingFill").to_owned(),
                ButtonVariant::Primary,
                cx,
            )
            .disabled(disabled)
            .on_click(move |_, window, cx| {
                open_fill(
                    fill_store.clone(),
                    &fill_translator,
                    &fill_draft,
                    window,
                    cx,
                );
            }),
        )
        .into_any_element()
}

/// 补填表单里的请求头字段名；提交前规整成 agent 接受的 JSON 对象文本。
const HEADERS_FIELD: &str = "headers";

/// 预填值：字符串原样，JSON 对象（共享的请求头）转成文本，其余为空。
fn prefill_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Object(_) => value.to_string(),
        _ => String::new(),
    }
}

/// 请求头输入 → JSON 对象文本。接受 `Name: Value` 行，或字符串值的 JSON 对象；
/// 名称为空 / 缺冒号 / 重名（不分大小写）/ 非字符串值 / 没有任何请求头返回 `None`。
fn headers_to_json(input: &str) -> Option<String> {
    let input = input.trim();
    let mut headers = serde_json::Map::new();
    if input.starts_with('{') {
        let Value::Object(object) = serde_json::from_str::<Value>(input).ok()? else {
            return None;
        };
        for (name, value) in object {
            let name = name.trim().to_owned();
            let value = value.as_str()?.trim().to_owned();
            insert_header(&mut headers, name, value)?;
        }
    } else {
        for line in input.lines().filter(|line| !line.trim().is_empty()) {
            let (name, value) = line.split_once(':')?;
            insert_header(
                &mut headers,
                name.trim().to_owned(),
                value.trim().to_owned(),
            )?;
        }
    }
    if headers.is_empty() {
        return None;
    }
    serde_json::to_string(&Value::Object(headers)).ok()
}

fn insert_header(
    headers: &mut serde_json::Map<String, Value>,
    name: String,
    value: String,
) -> Option<()> {
    if name.is_empty()
        || headers
            .keys()
            .any(|existing| existing.eq_ignore_ascii_case(&name))
    {
        return None;
    }
    headers.insert(name, Value::String(value));
    Some(())
}

/// 凭据字段的显示名：Webhook 表单里已有的文案，其余由字段名推导。
fn field_label(translator: &Translator, name: &str) -> SharedString {
    let key = match name {
        "url" => Some("webhookFieldUrl"),
        "headers" => Some("webhookFieldHeaders"),
        "sign_secret" => Some("webhookFieldSign"),
        _ => None,
    };
    match key {
        Some(key) => SharedString::from(translator.text(key).to_owned()),
        None => SharedString::from(humanize_field(name)),
    }
}

/// 打开补填表单：字段 = 待补填项缺的凭据；已有的共享值预填。
fn open_fill(
    store: Entity<SettingsStore>,
    translator: &Translator,
    draft: &SyncPendingDto,
    window: &mut gpui::Window,
    cx: &mut App,
) {
    let text = |key: &str| SharedString::from(translator.text(key).to_owned());
    let headers_invalid = SharedString::from(translator.text("webhookHeadersInvalid").to_owned());
    let fields = draft
        .missing_fields
        .iter()
        .map(|name| FillField {
            name: name.clone(),
            label: field_label(translator, name),
            secret: is_secret_field(name),
            value: draft
                .fields
                .get(name)
                .map(prefill_value)
                .unwrap_or_default(),
        })
        .collect();
    let id = draft.id.clone();
    let submit_translator = translator.clone();
    let submit: FillSubmit = Rc::new(move |mut values, action, cx| -> FillFuture {
        if let Some(raw) = values.get_mut(HEADERS_FIELD) {
            let Some(json) = headers_to_json(raw) else {
                let error = headers_invalid.clone();
                return Box::pin(async move { Err(error) });
            };
            *raw = json;
        }
        let future = store.read(cx).accept_sync_pending(&id, &values, action);
        let translator = submit_translator.clone();
        Box::pin(async move {
            future.await.map(|_| ()).map_err(|error| {
                let text = rpc_error_text(&translator, &error);
                match (&error.reason, &error.field) {
                    (Some(fluxdown_protocol::ErrorReason::SyncCredentialRequired), Some(name)) => {
                        SharedString::from(format!("{text} ({})", field_label(&translator, name)))
                    }
                    _ => SharedString::from(text),
                }
            })
        })
    });
    open_fill_dialog(
        FillSpec {
            title: text("syncPendingCredentials"),
            hint: SharedString::from(draft.label.clone()),
            fields,
            cancel: text("cancel"),
            confirm: text("confirm"),
            extra: None,
            submit,
        },
        window,
        cx,
    );
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{headers_to_json, prefill_value};

    fn parsed(input: &str) -> Option<Value> {
        headers_to_json(input).and_then(|text| serde_json::from_str(&text).ok())
    }

    #[test]
    fn header_lines_become_a_json_object() {
        assert_eq!(
            parsed("Authorization: Bearer x\n\nX-Token:  a:b "),
            Some(json!({ "Authorization": "Bearer x", "X-Token": "a:b" }))
        );
        assert_eq!(parsed(r#"{"A":" 1 "}"#), Some(json!({ "A": "1" })));
    }

    #[test]
    fn invalid_headers_are_rejected() {
        for input in [
            "",
            "   ",
            "no colon",
            ": value",
            "A: 1\na: 2",
            r#"{"A":1}"#,
            r#"["A"]"#,
            "{broken",
        ] {
            assert_eq!(headers_to_json(input), None, "{input:?}");
        }
    }

    #[test]
    fn shared_object_prefills_as_json_text() {
        assert_eq!(prefill_value(&json!({ "A": "1" })), r#"{"A":"1"}"#);
        assert_eq!(prefill_value(&json!("A: 1")), "A: 1");
        assert_eq!(prefill_value(&json!(3)), "");
    }
}
