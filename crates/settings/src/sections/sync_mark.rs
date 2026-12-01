//! 设置行的云同步标记：同步中显示云图标、本机专属显示斜线云，点击切换该键（与同步页同源，
//! 走 `agent.sync.setLocalOnly`）。重新加入同步时先问以哪一份为准。

use std::rc::Rc;

use fluxdown_protocol::SyncPrefer;
use fluxdown_ui_components::{ControlExt as _, dialog_title, field_hint};
use fluxdown_ui_theme::active_theme;
use gpui::{App, Entity, ParentElement as _, SharedString, Window};
use gpui_component::{
    WindowExt as _,
    button::{Button, ButtonVariants as _},
    dialog::DialogFooter,
};

use super::SectionContext;
use crate::store::{SettingsStore, catalog_key};
use crate::ui::{Control, SyncMark};

impl SectionContext<'_> {
    /// 键对应的行内云同步标记；键不在同步目录内时为 `None`。`key` 是设置行用的键
    /// （偏好键，或 daemon 的 `storage_key`）。
    fn sync_mark(&self, key: &str) -> Option<SyncMark> {
        let catalog = catalog_key(key)?;
        let state = self.store();
        let toggle = self.store();
        let translator = self.translator.clone();
        Some(SyncMark {
            state: Rc::new(move |cx: &App| state.read(cx).sync_key_state(catalog)),
            toggle: Rc::new(move |synced, window, cx| {
                if synced {
                    toggle.update(cx, |store, cx| {
                        store.set_sync_local_only(catalog, true, SyncPrefer::Cloud, cx);
                    });
                } else {
                    open_prefer(&toggle, catalog, &translator, window, cx);
                }
            }),
            on_hint: self.t("syncRowToggleOn"),
            off_hint: self.t("syncRowToggleOff"),
        })
    }

    /// 给控件挂上行内云同步标记；不在同步目录内的键原样返回。
    pub(crate) fn synced(&self, key: &str, control: Control) -> Control {
        match self.sync_mark(key) {
            Some(mark) => control.synced(mark),
            None => control,
        }
    }
}

/// 重新加入同步：云端可能已有不同的值，让用户选以哪一份为准。
fn open_prefer(
    store: &Entity<SettingsStore>,
    key: &'static str,
    translator: &fluxdown_ui_i18n::Translator,
    window: &mut Window,
    cx: &mut App,
) {
    let text = |key: &str| SharedString::from(translator.text(key).to_owned());
    let (title, desc, cancel, cloud, local) = (
        text("syncPreferTitle"),
        text("syncPreferDesc"),
        text("cancel"),
        text("syncPreferCloud"),
        text("syncPreferLocal"),
    );
    let store = store.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        let desc = desc.clone();
        let (cloud_store, local_store) = (store.clone(), store.clone());
        dialog
            .title(dialog_title(title.clone(), cx))
            .w(active_theme(cx).text_extent(440.))
            .on_ok(|_, _, _| false)
            .content(move |content, _, cx| content.child(field_hint(desc.clone(), cx)))
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("settings-sync-prefer-cancel")
                            .outline()
                            .control(cx)
                            .label(cancel.clone())
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("settings-sync-prefer-cloud")
                            .outline()
                            .control(cx)
                            .label(cloud.clone())
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                cloud_store.update(cx, |store, cx| {
                                    store.set_sync_local_only(key, false, SyncPrefer::Cloud, cx);
                                });
                            }),
                    )
                    .child(
                        Button::new("settings-sync-prefer-local")
                            .primary()
                            .control(cx)
                            .label(local.clone())
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                local_store.update(cx, |store, cx| {
                                    store.set_sync_local_only(key, false, SyncPrefer::Local, cx);
                                });
                            }),
                    ),
            )
    });
}
