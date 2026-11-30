//! 插件详情里的两个云同步开关：「在其他设备同步此插件」（`plugins.installed` 成员）与
//! 「同步其配置」（`plugins.settings` 成员）。
//!
//! 状态来自 `agent.sync.scope`（成员键 = `member_key(范围键, 插件 identity)`），写入走
//! `agent.sync.setLocalOnly`；重新打开同步时必须由用户选以哪一份为准（本机 / 云端）。

use std::rc::Rc;

use fluxdown_protocol::sync_collections::{PLUGIN_SETTINGS_SCOPE, PLUGINS_SCOPE, member_key};
use fluxdown_protocol::{SyncPrefer, SyncScopeDto, SyncScopeItemDto, SyncScopeItemState};
use fluxdown_ui_components::{ControlExt as _, dialog_title, field_hint};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::active_theme;
use gpui::{App, ParentElement, SharedString, Window};
use gpui_component::{
    WindowExt as _,
    button::{Button, ButtonVariants as _},
    dialog::DialogFooter,
};

/// 两个开关各自对应的同步集合。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SyncKind {
    Install,
    Settings,
}

impl SyncKind {
    pub(super) const ALL: [Self; 2] = [Self::Install, Self::Settings];

    fn scope(self) -> &'static str {
        match self {
            Self::Install => PLUGINS_SCOPE,
            Self::Settings => PLUGIN_SETTINGS_SCOPE,
        }
    }

    pub(super) fn label_key(self) -> &'static str {
        match self {
            Self::Install => "syncPluginSyncInstall",
            Self::Settings => "syncPluginSyncSettings",
        }
    }

    /// 该插件在此集合里的同步键。
    pub(super) fn member_key(self, identity: &str) -> String {
        member_key(self.scope(), identity)
    }
}

/// 一个开关的状态：当前是否同步；无法切换时给出原因文案键。
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SyncRow {
    pub synced: bool,
    pub blocked: Option<&'static str>,
}

/// 插件在两个集合里的同步状态；没有成员也没有集合项（未登录 / 未开启同步 / 本机不支持）的开关不显示。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct PluginSync {
    install: Option<SyncRow>,
    settings: Option<SyncRow>,
}

impl PluginSync {
    /// 成员项优先；插件还没有成员（例如设置尚未保存过）时回退所在集合的范围项，
    /// 让用户在首次上传前就能选择留在本机。「同步其配置」只在插件有可同步的设置项时出现。
    pub(super) fn from_scope(
        scope: &SyncScopeDto,
        identity: &str,
        syncable_settings: bool,
    ) -> Self {
        let row = |kind: SyncKind| {
            let key = kind.member_key(identity);
            let in_scope = |key: &str| {
                scope
                    .groups
                    .iter()
                    .find_map(|group| find(&group.items, key))
            };
            in_scope(&key)
                .or_else(|| in_scope(kind.scope()))
                .map(row_of)
        };
        Self {
            install: row(SyncKind::Install),
            settings: syncable_settings.then(|| row(SyncKind::Settings)).flatten(),
        }
    }

    pub(super) fn row(&self, kind: SyncKind) -> Option<&SyncRow> {
        match kind {
            SyncKind::Install => self.install.as_ref(),
            SyncKind::Settings => self.settings.as_ref(),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.install.is_none() && self.settings.is_none()
    }
}

fn find<'a>(items: &'a [SyncScopeItemDto], key: &str) -> Option<&'a SyncScopeItemDto> {
    items.iter().find_map(|item| {
        if item.key == key {
            Some(item)
        } else {
            find(&item.children, key)
        }
    })
}

fn row_of(item: &SyncScopeItemDto) -> SyncRow {
    let blocked = match item.state {
        SyncScopeItemState::Unsupported => Some(match item.reason.as_deref() {
            Some("needsAppUpdate") => "syncReasonNeedsAppUpdate",
            _ => "syncStateUnsupported",
        }),
        SyncScopeItemState::Unsyncable => Some(match item.reason.as_deref() {
            Some("localPackage") => "syncReasonLocalPackage",
            Some("devMode") => "syncReasonDevMode",
            _ => "syncStateUnsyncable",
        }),
        SyncScopeItemState::Synced
        | SyncScopeItemState::Dirty
        | SyncScopeItemState::Local
        | SyncScopeItemState::Pending
        | SyncScopeItemState::TooLarge => None,
    };
    SyncRow {
        synced: item.synced,
        blocked,
    }
}

/// 选择回调：用户选定取向后执行；对话框先关闭。
pub(super) type ChoosePrefer = Rc<dyn Fn(SyncPrefer, &mut Window, &mut App)>;

/// 重新打开同步：云端可能已有不同的值，让用户选以哪一份为准。
pub(super) fn open_prefer(
    translator: &Translator,
    choose: ChoosePrefer,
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
    window.open_dialog(cx, move |dialog, _, cx| {
        let desc = desc.clone();
        let (choose_cloud, choose_local) = (choose.clone(), choose.clone());
        dialog
            .title(dialog_title(title.clone(), cx))
            .w(active_theme(cx).text_extent(440.))
            .on_ok(|_, _, _| false)
            .content(move |content, _, cx| content.child(field_hint(desc.clone(), cx)))
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("plugin-sync-prefer-cancel")
                            .outline()
                            .control(cx)
                            .label(cancel.clone())
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("plugin-sync-prefer-cloud")
                            .outline()
                            .control(cx)
                            .label(cloud.clone())
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                choose_cloud(SyncPrefer::Cloud, window, cx);
                            }),
                    )
                    .child(
                        Button::new("plugin-sync-prefer-local")
                            .primary()
                            .control(cx)
                            .label(local.clone())
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                choose_local(SyncPrefer::Local, window, cx);
                            }),
                    ),
            )
    });
}

#[cfg(test)]
mod tests {
    use fluxdown_protocol::{SyncScopeGroupDto, SyncScopeItemKind};

    use super::*;

    fn member(
        key: String,
        synced: bool,
        state: SyncScopeItemState,
        reason: Option<&str>,
    ) -> SyncScopeItemDto {
        SyncScopeItemDto {
            key,
            kind: SyncScopeItemKind::Member,
            synced,
            state,
            reason: reason.map(str::to_owned),
            ..SyncScopeItemDto::default()
        }
    }

    fn scope_with(items: Vec<SyncScopeItemDto>) -> SyncScopeDto {
        SyncScopeDto {
            groups: vec![SyncScopeGroupDto {
                id: "plugins".to_owned(),
                items: vec![SyncScopeItemDto {
                    key: PLUGINS_SCOPE.to_owned(),
                    kind: SyncScopeItemKind::Collection,
                    children: items,
                    ..SyncScopeItemDto::default()
                }],
            }],
        }
    }

    #[test]
    fn rows_resolve_by_member_key_of_each_scope() {
        let identity = "alice@bili";
        let scope = scope_with(vec![
            member(
                SyncKind::Install.member_key(identity),
                true,
                SyncScopeItemState::Synced,
                None,
            ),
            member(
                SyncKind::Settings.member_key(identity),
                false,
                SyncScopeItemState::Local,
                None,
            ),
            member(
                SyncKind::Install.member_key("bob@other"),
                true,
                SyncScopeItemState::Synced,
                None,
            ),
        ]);
        let sync = PluginSync::from_scope(&scope, identity, true);
        assert_eq!(
            sync.row(SyncKind::Install),
            Some(&SyncRow {
                synced: true,
                blocked: None
            })
        );
        assert_eq!(
            sync.row(SyncKind::Settings),
            Some(&SyncRow {
                synced: false,
                blocked: None
            })
        );
        // 没有成员、集合里也没有该范围项：不显示开关。
        let empty = PluginSync::from_scope(&scope_with(Vec::new()), identity, true);
        assert!(empty.row(SyncKind::Settings).is_none());
    }

    #[test]
    fn missing_member_falls_back_to_the_collection_item() {
        let collection = |key: &str| SyncScopeItemDto {
            key: key.to_owned(),
            kind: SyncScopeItemKind::Collection,
            synced: true,
            ..SyncScopeItemDto::default()
        };
        let scope = SyncScopeDto {
            groups: vec![SyncScopeGroupDto {
                id: "plugins".to_owned(),
                items: vec![collection(PLUGINS_SCOPE), collection(PLUGIN_SETTINGS_SCOPE)],
            }],
        };
        let both = PluginSync::from_scope(&scope, "carol@none", true);
        assert_eq!(
            both.row(SyncKind::Install).map(|row| row.synced),
            Some(true)
        );
        assert_eq!(
            both.row(SyncKind::Settings).map(|row| row.synced),
            Some(true)
        );
        // 插件没有可同步的设置项：不显示「同步其配置」。
        let install_only = PluginSync::from_scope(&scope, "carol@none", false);
        assert!(install_only.row(SyncKind::Install).is_some());
        assert!(install_only.row(SyncKind::Settings).is_none());
    }

    #[test]
    fn unsyncable_and_unsupported_members_explain_why() {
        let identity = "alice@bili";
        let cases = [
            (
                SyncScopeItemState::Unsyncable,
                Some("localPackage"),
                "syncReasonLocalPackage",
            ),
            (
                SyncScopeItemState::Unsyncable,
                Some("devMode"),
                "syncReasonDevMode",
            ),
            (SyncScopeItemState::Unsyncable, None, "syncStateUnsyncable"),
            (
                SyncScopeItemState::Unsupported,
                Some("needsAppUpdate"),
                "syncReasonNeedsAppUpdate",
            ),
            (
                SyncScopeItemState::Unsupported,
                Some("featureMissing"),
                "syncStateUnsupported",
            ),
        ];
        for (state, reason, expected) in cases {
            let scope = scope_with(vec![member(
                SyncKind::Install.member_key(identity),
                false,
                state,
                reason,
            )]);
            let sync = PluginSync::from_scope(&scope, identity, true);
            assert_eq!(
                sync.row(SyncKind::Install).and_then(|row| row.blocked),
                Some(expected)
            );
        }
    }

    #[test]
    fn every_label_and_reason_key_exists_in_the_baseline() {
        let baseline: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(include_str!("../../../../assets/i18n/en.json"))
                .unwrap_or_default();
        assert!(!baseline.is_empty(), "en.json must be a JSON object");
        for key in [
            "syncPluginSyncInstall",
            "syncPluginSyncSettings",
            "syncReasonLocalPackage",
            "syncReasonDevMode",
            "syncReasonNeedsAppUpdate",
            "syncStateUnsupported",
            "syncStateUnsyncable",
            "syncPreferTitle",
            "syncPreferDesc",
            "syncPreferCloud",
            "syncPreferLocal",
            "cloudSyncTitle",
        ] {
            assert!(baseline.contains_key(key), "missing i18n key {key}");
        }
    }
}
