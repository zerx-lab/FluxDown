//! 一键分享：把主题库里的自定义主题提交到 FluxCloud 主题市场（先待审，管理员批准后公开）。
//!
//! 流程：未登录 → 提示先登录并引导到账户页；已登录 → 取库内原文整理成 v2 主题文件
//! （[`prepare_share`]，含大小预检）→ 确认对话框 → `agent.cloudTheme.share`。错误按
//! `ErrorReason` 本地化（[`error_key`]），不展示原始错误串。

use std::collections::BTreeSet;

use fluxdown_protocol::{CloudThemeSubmissionDto, method};
use fluxdown_ui_components::{DialogIntent, dialog_footer, dialog_title, toast};
use fluxdown_ui_i18n::Translator;
use gpui::{App, AsyncApp, Entity, Global, SharedString, Window};
use gpui_component::WindowExt as _;
use serde_json::json;

use super::cloud_channel_dialog::parse;
use super::cloud_theme_dialog::error_key;
use crate::push_view::WindowAction;
use crate::store::SettingsStore;
use crate::theme_library::{library_text, prepare_share};

/// 正在提交的库内主题 id：同一主题同一时刻只允许一个提交在途。
#[derive(Default)]
struct SharesInFlight(BTreeSet<String>);

impl Global for SharesInFlight {}

/// 分享主题库里的 `id` 主题（`name` 为卡片展示名，`meta.name` 缺失时用它）。
pub(crate) fn start(
    id: SharedString,
    name: SharedString,
    store: Entity<SettingsStore>,
    translator: Translator,
    open_account: Option<WindowAction>,
    window: &mut Window,
    cx: &mut App,
) {
    if store.read(cx).session().is_none() {
        confirm_sign_in(&translator, open_account, window, cx);
        return;
    }
    let content = match library_text(store.read(cx).preferences(), &id)
        .ok_or(crate::theme_library::ShareError::Unreadable)
        .and_then(|text| prepare_share(text, &id, &name))
    {
        Ok(content) => content,
        Err(error) => {
            window.push_notification(
                toast::error(translator.text(error.i18n_key()).to_owned()),
                cx,
            );
            return;
        }
    };
    confirm_share(id, name, content, store, translator, window, cx);
}

/// 未登录：说明需要先登录，可跳转时主操作为「前往登录」。
fn confirm_sign_in(
    translator: &Translator,
    open_account: Option<WindowAction>,
    window: &mut Window,
    cx: &mut App,
) {
    let title = SharedString::from(translator.text("themeCloudShare").to_owned());
    let body = SharedString::from(translator.text("themeCloudShareSignIn").to_owned());
    let (cancel, confirm) = if open_account.is_some() {
        (
            Some(SharedString::from(translator.text("cancel").to_owned())),
            SharedString::from(translator.text("themeCloudGoSignIn").to_owned()),
        )
    } else {
        (
            None,
            SharedString::from(translator.text("close").to_owned()),
        )
    };
    window.open_alert_dialog(cx, move |alert, _, cx| {
        let open_account = open_account.clone();
        alert
            .title(dialog_title(title.clone(), cx))
            .description(body.clone())
            .footer(dialog_footer(
                cancel.clone(),
                confirm.clone(),
                DialogIntent::Confirm,
                cx,
            ))
            .on_ok(move |_, window, cx| {
                if let Some(open_account) = &open_account {
                    open_account(window, cx);
                }
                true
            })
    });
}

/// 提交前的确认：说明需审核才公开、以及会公开的内容。
fn confirm_share(
    id: SharedString,
    name: SharedString,
    content: String,
    store: Entity<SettingsStore>,
    translator: Translator,
    window: &mut Window,
    cx: &mut App,
) {
    let title =
        SharedString::from(translator.text_with("themeCloudShareTitle", &[("name", &name)]));
    let body = SharedString::from(translator.text("themeCloudShareConfirmBody").to_owned());
    let cancel = SharedString::from(translator.text("cancel").to_owned());
    let confirm = SharedString::from(translator.text("themeCloudShareConfirm").to_owned());
    window.open_alert_dialog(cx, move |alert, _, cx| {
        let (id, name, content) = (id.clone(), name.clone(), content.clone());
        let (store, translator) = (store.clone(), translator.clone());
        alert
            .title(dialog_title(title.clone(), cx))
            .description(body.clone())
            .footer(dialog_footer(
                Some(cancel.clone()),
                confirm.clone(),
                DialogIntent::Confirm,
                cx,
            ))
            .on_ok(move |_, window, cx| {
                submit(
                    id.clone(),
                    name.clone(),
                    content.clone(),
                    &store,
                    translator.clone(),
                    window,
                    cx,
                );
                true
            })
    });
}

/// 发 `agent.cloudTheme.share`；结果以提示反馈（对话框已关闭，窗口仍在时才能显示）。
fn submit(
    id: SharedString,
    name: SharedString,
    content: String,
    store: &Entity<SettingsStore>,
    translator: Translator,
    window: &mut Window,
    cx: &mut App,
) {
    if !cx
        .default_global::<SharesInFlight>()
        .0
        .insert(id.to_string())
    {
        window.push_notification(
            toast::info(translator.text("themeCloudShareInFlight").to_owned()),
            cx,
        );
        return;
    }
    let future = store.read(cx).raw_call(
        method::AGENT_CLOUD_THEME_SHARE,
        json!({ "content": content }),
    );
    let window_handle = window.window_handle();
    cx.spawn(async move |cx: &mut AsyncApp| {
        let result = future.await.and_then(parse::<CloudThemeSubmissionDto>);
        cx.update(|cx| {
            cx.default_global::<SharesInFlight>().0.remove(id.as_str());
        });
        let notification = match result {
            Ok(_) => {
                toast::success(translator.text_with("themeCloudShareSubmitted", &[("name", &name)]))
            }
            Err(error) => toast::error(translator.text(error_key(&error)).to_owned()),
        };
        let Ok(()) = window_handle.update(cx, move |_, window, cx| {
            window.push_notification(notification, cx);
        }) else {
            // 设置窗口已关闭，提示无处显示；提交结果以云端为准（「我的分享」可查）。
            return;
        };
    })
    .detach();
}
