//! 通用「补填」对话框：逐字段输入（可遮蔽显示），提交由调用方异步执行并回报错误文案。
//!
//! 对话框本身不认识任何业务：字段名、文案、提交动作都由调用方给出；成功后自动关闭，
//! 失败时把调用方给出的（已本地化的）错误文案显示在表单下方并保持打开。

use std::{collections::BTreeMap, future::Future, pin::Pin, rc::Rc};

use fluxdown_ui_theme::active_theme;
use gpui::{
    App, AppContext as _, ClickEvent, Context, Entity, IntoElement, ParentElement, Render,
    SharedString, Styled, Window, prelude::FluentBuilder as _, px,
};
use gpui_component::{
    Disableable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};

use crate::{
    BusyExt as _, ControlExt as _, dialog_title, field_error, field_hint, form, form_field,
};

/// 提交结果：`Err` 为已本地化的错误文案。
pub type FillFuture = Pin<Box<dyn Future<Output = Result<(), SharedString>> + 'static>>;

/// 提交回调：收到非空字段的 `名称 -> 取值` 与触发它的附加动作（主按钮为 `None`）。
pub type FillSubmit =
    Rc<dyn Fn(BTreeMap<String, String>, Option<&'static str>, &mut App) -> FillFuture>;

/// 凭据字段名是否应遮蔽显示（密钥 / 口令 / Cookie 一类）；地址与名称明文显示。
#[must_use]
pub fn is_secret_field(name: &str) -> bool {
    let name = name.to_lowercase();
    ["secret", "password", "token", "cookie", "key", "auth"]
        .iter()
        .any(|word| name.contains(word))
}

/// 没有现成文案的字段名：下划线换空格，首字母大写（`sign_secret` → `Sign secret`）。
#[must_use]
pub fn humanize_field(name: &str) -> String {
    let spaced = name.replace('_', " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// 一个待补填字段。
pub struct FillField {
    /// 提交时使用的字段名。
    pub name: String,
    pub label: SharedString,
    /// 值遮蔽显示（带显示 / 隐藏切换）。
    pub secret: bool,
    /// 预填值（空串 = 不预填）。
    pub value: String,
}

/// 与主按钮并列的附加提交动作（同样带上已填的值）。
pub struct FillExtra {
    pub label: SharedString,
    /// 随提交回传给 [`FillSubmit`] 的动作标识。
    pub action: &'static str,
    /// 该字段非空时附加动作才可点。
    pub requires: String,
}

pub struct FillSpec {
    pub title: SharedString,
    /// 表单上方的说明（通常是待补填项的显示名）。
    pub hint: SharedString,
    pub fields: Vec<FillField>,
    pub cancel: SharedString,
    pub confirm: SharedString,
    pub extra: Option<FillExtra>,
    pub submit: FillSubmit,
}

struct FillDialog {
    hint: SharedString,
    fields: Vec<(FillField, Entity<InputState>)>,
    cancel: SharedString,
    confirm: SharedString,
    extra: Option<FillExtra>,
    submit: FillSubmit,
    busy: bool,
    error: Option<SharedString>,
}

/// 打开补填对话框，焦点落在第一个字段。
pub fn open_fill_dialog(spec: FillSpec, window: &mut Window, cx: &mut App) {
    let FillSpec {
        title,
        hint,
        fields,
        cancel,
        confirm,
        extra,
        submit,
    } = spec;
    let dialog = cx.new(|cx| {
        let fields: Vec<(FillField, Entity<InputState>)> = fields
            .into_iter()
            .map(|field| {
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .masked(field.secret)
                        .default_value(field.value.clone())
                });
                (field, input)
            })
            .collect();
        for (_, input) in &fields {
            cx.subscribe_in(
                input,
                window,
                |this: &mut FillDialog, _, event, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.submit(None, window, cx),
                    InputEvent::Change => cx.notify(),
                    _ => {}
                },
            )
            .detach();
        }
        FillDialog {
            hint,
            fields,
            cancel,
            confirm,
            extra,
            submit,
            busy: false,
            error: None,
        }
    });
    let first = dialog
        .read(cx)
        .fields
        .first()
        .map(|(_, input)| input.clone());
    window.open_dialog(cx, move |dialog_box, _, cx| {
        let dialog = dialog.clone();
        dialog_box
            .title(dialog_title(title.clone(), cx))
            .w(active_theme(cx).text_extent(440.))
            .on_ok(|_, _, _| false)
            .content(move |content, _, _| content.child(dialog.clone()))
    });
    if let Some(input) = first {
        input.update(cx, |input, cx| input.focus(window, cx));
    }
}

impl FillDialog {
    /// 非空字段的取值（去首尾空白）；全部为空时不可提交。
    fn values(&self, cx: &App) -> BTreeMap<String, String> {
        self.fields
            .iter()
            .filter_map(|(field, input)| {
                let value = input.read(cx).value().trim().to_owned();
                (!value.is_empty()).then(|| (field.name.clone(), value))
            })
            .collect()
    }

    fn can_submit_extra(&self, extra: &FillExtra, cx: &App) -> bool {
        !self.busy && self.values(cx).contains_key(&extra.requires)
    }

    fn submit(
        &mut self,
        action: Option<&'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let values = self.values(cx);
        if self.busy || values.is_empty() {
            return;
        }
        if let Some(action) = action
            && !self
                .extra
                .as_ref()
                .is_some_and(|extra| extra.action == action && values.contains_key(&extra.requires))
        {
            return;
        }
        self.busy = true;
        self.error = None;
        cx.notify();
        let future = (self.submit)(values, action, cx);
        cx.spawn_in(window, async move |this, cx| {
            let result = future.await;
            let Ok(()) = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(()) => window.close_dialog(cx),
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            }) else {
                // 对话框或窗口已释放，停止回写异步结果。
                return;
            };
        })
        .detach();
    }
}

impl Render for FillDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = active_theme(cx).tokens().clone();
        let can_submit = !self.busy && !self.values(cx).is_empty();
        let fields: Vec<_> = self
            .fields
            .iter()
            .map(|(field, input)| {
                let control = Input::new(input).control(cx).w_full();
                let control = if field.secret {
                    control.mask_toggle()
                } else {
                    control
                };
                form_field(field.label.clone(), control, None, cx)
            })
            .collect();
        v_flex()
            .w_full()
            .gap(tokens.spacing.lg)
            .child(field_hint(self.hint.clone(), cx))
            .child(form(cx).children(fields))
            .when_some(self.error.clone(), |column, error| {
                column.child(field_error(error, cx))
            })
            .child(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        Button::new("fill-dialog-cancel")
                            .outline()
                            .label(self.cancel.clone())
                            .control(cx)
                            .disabled(self.busy)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .when_some(self.extra.as_ref(), |row, extra| {
                        let action = extra.action;
                        row.child(
                            Button::new("fill-dialog-extra")
                                .outline()
                                .label(extra.label.clone())
                                .control(cx)
                                .disabled(!self.can_submit_extra(extra, cx))
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.submit(Some(action), window, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("fill-dialog-submit")
                            .primary()
                            .label(self.confirm.clone())
                            .control(cx)
                            .busy(self.busy)
                            .disabled(!can_submit)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.submit(None, window, cx);
                            })),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_fields_are_masked_and_urls_are_not() {
        for name in ["cookies", "sign_secret", "authToken", "api_key", "password"] {
            assert!(is_secret_field(name), "{name}");
        }
        for name in ["url", "address", "name", "headers", "proxy_url"] {
            assert!(!is_secret_field(name), "{name}");
        }
    }

    #[test]
    fn field_names_humanize_without_translations() {
        assert_eq!(humanize_field("sign_secret"), "Sign secret");
        assert_eq!(humanize_field("url"), "Url");
        assert_eq!(humanize_field(""), "");
    }
}
