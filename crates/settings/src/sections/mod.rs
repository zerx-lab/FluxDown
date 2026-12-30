//! 设置分区：每个模块产出一个 [`SettingPage`]。
//!
//! 页面闭包只捕获 `Entity<SettingsStore>` 与预先解析好的文案；
//! 所有键名、范围、枚举值以 `fluxdown_protocol` 目录为准。

pub(crate) mod about;
pub(crate) mod account;
pub(crate) mod api;
mod app_icon;
pub(crate) mod appearance;
mod aria2_options;
mod auto_quantity;
mod backdrop;
pub(crate) mod bt;
mod bt_guard;
mod bt_guard_add_dialog;
mod bt_guard_bans;
mod bt_guard_client_rule_dialog;
mod bt_guard_client_rules;
mod bt_guard_events;
pub(crate) mod capture;
mod capture_device_rules;
pub(crate) mod categories;
pub(crate) mod category_dialog;
pub(crate) mod cloud_channel_dialog;
pub(crate) mod cloud_dialogs;
pub(crate) mod cloud_push;
mod cloud_theme_dialog;
mod cloud_theme_share;
pub(crate) mod doctor;
mod drop_folder;
pub(crate) mod ed2k;
mod ed2k_probe;
pub(crate) mod extensions;
pub(crate) mod files;
mod font_family;
pub(crate) mod general;
mod icon_pack;
mod layout;
pub(crate) mod notify;
pub(crate) mod proxy;
pub(crate) mod proxy_rule_dialog;
pub(crate) mod proxy_rules;
pub(crate) mod rate_limit;
mod retention;
pub(crate) mod shortcuts;
pub(crate) mod site_auth;
mod site_request_headers;
mod site_user_agent_rules;
pub(crate) mod sites;
mod sound;
pub(crate) mod speed;
pub(crate) mod subscription;
mod sync_mark;
pub(crate) mod tasks;
pub(crate) mod user_agent;
mod user_agent_presets_dialog;
pub(crate) mod webhook;
pub(crate) mod webhook_dialog;
mod webhook_sync;

use fluxdown_protocol::{DaemonConfigKind, daemon_config_field};
use fluxdown_ui_i18n::Translator;
use gpui::{App, Entity, SharedString, Window};
use gpui_component::Icon;

use crate::push_view::WindowAction;
use crate::search::SettingsTarget;
use crate::store::SettingsStore;
use crate::ui::{Control, NavGroup, SettingsPage, SettingsRow, SettingsSection, SettingsTab};

/// 切换到设置窗口内的另一页。
pub(crate) type Navigate = std::rc::Rc<dyn Fn(&SettingsTarget, &mut Window, &mut App)>;

/// 分区构建上下文：存储实体 + 当前语言的翻译快照 + 宿主动作。
pub(crate) struct SectionContext<'a> {
    pub store: &'a Entity<SettingsStore>,
    pub translator: &'a Translator,
    /// 打开独立更新窗口；搜索索引等无宿主场景为 `None`。
    pub open_update_prompt: Option<crate::version_button::VersionHostAction>,
    /// 跳转到账户页（登录）；账户页未注入或搜索索引等无宿主场景为 `None`。
    pub open_account: Option<WindowAction>,
    /// 页内跳转（子页入口行）；搜索索引等无宿主场景为 `None`。
    pub navigate: Option<Navigate>,
}

impl SectionContext<'_> {
    /// 翻译文案；键缺失时回退为键名。
    pub(crate) fn t(&self, key: &str) -> SharedString {
        SharedString::from(self.translator.text(key).to_owned())
    }

    #[must_use]
    pub(crate) fn store(&self) -> Entity<SettingsStore> {
        self.store.clone()
    }

    // ───────────────────────── daemon 字段 ─────────────────────────

    pub(crate) fn daemon_switch(&self, key: &'static str) -> Control {
        let get = self.store();
        let set = self.store();
        self.synced(
            key,
            Control::switch(
                move |cx: &App| get.read(cx).daemon_bool(key),
                move |value, cx: &mut App| {
                    set.update(cx, |store, cx| store.set_daemon_bool(key, value, cx));
                },
            ),
        )
    }

    pub(crate) fn daemon_number(&self, key: &'static str) -> Control {
        self.daemon_number_with(key, 1.0)
    }

    pub(crate) fn daemon_number_with(&self, key: &'static str, step: f64) -> Control {
        let get = self.store();
        let set = self.store();
        let (min, max, float) = match daemon_config_field(key).map(|field| field.kind) {
            Some(DaemonConfigKind::Integer { min, max }) => (min as f64, max as f64, false),
            Some(DaemonConfigKind::Float { min }) => (min, f64::MAX, true),
            _ => (f64::MIN, f64::MAX, false),
        };
        self.synced(
            key,
            Control::number(
                min,
                max,
                step,
                move |cx: &App| {
                    if float {
                        get.read(cx).daemon_f64(key)
                    } else {
                        get.read(cx).daemon_i64(key) as f64
                    }
                },
                move |value, cx: &mut App| {
                    set.update(cx, |store, cx| {
                        if float {
                            store.set_daemon_f64(key, value, cx);
                        } else {
                            store.set_daemon_i64(key, value.round() as i64, cx);
                        }
                    });
                },
            ),
        )
    }

    pub(crate) fn daemon_input(&self, key: &'static str) -> Control {
        self.daemon_text_input(key, false)
    }

    pub(crate) fn daemon_secret_input(&self, key: &'static str) -> Control {
        self.daemon_text_input(key, true)
    }

    fn daemon_text_input(&self, key: &'static str, secret: bool) -> Control {
        let get = self.store();
        let set = self.store();
        self.synced(
            key,
            Control::text_input(
                secret,
                move |cx: &App| SharedString::from(get.read(cx).daemon_str(key)),
                move |value: SharedString, cx: &mut App| {
                    set.update(cx, |store, cx| store.set_daemon(key, value.to_string(), cx));
                },
            ),
        )
    }

    /// 枚举下拉：`options` 为 `(wire 值, 文案)`。
    pub(crate) fn daemon_dropdown(
        &self,
        key: &'static str,
        options: Vec<(SharedString, SharedString)>,
    ) -> Control {
        let get = self.store();
        let set = self.store();
        self.synced(
            key,
            Control::dropdown(
                options,
                move |cx: &App| SharedString::from(get.read(cx).daemon_str(key)),
                move |value: SharedString, cx: &mut App| {
                    set.update(cx, |store, cx| store.set_daemon(key, value.to_string(), cx));
                },
            ),
        )
    }

    /// 由协议目录的枚举值生成下拉，文案键为 `{prefix}{Value}`（首字母大写驼峰）。
    pub(crate) fn daemon_enum_dropdown(&self, key: &'static str, label_prefix: &str) -> Control {
        let values: &[&str] = match daemon_config_field(key).map(|field| field.kind) {
            Some(DaemonConfigKind::Enum(values)) => values,
            _ => &[],
        };
        let options = values
            .iter()
            .map(|value| {
                (
                    SharedString::from(*value),
                    self.t(&format!("{label_prefix}{}", camel(value))),
                )
            })
            .collect();
        self.daemon_dropdown(key, options)
    }

    // ───────────────────────── 偏好字段 ─────────────────────────

    pub(crate) fn pref_switch(&self, key: &'static str, default: bool) -> Control {
        let get = self.store();
        let set = self.store();
        self.synced(
            key,
            Control::switch(
                move |cx: &App| get.read(cx).pref_bool(key, default),
                move |value, cx: &mut App| {
                    set.update(cx, |store, cx| store.set_pref_bool(key, value, cx));
                },
            ),
        )
    }

    pub(crate) fn pref_input(&self, key: &'static str, default: &'static str) -> Control {
        let get = self.store();
        let set = self.store();
        self.synced(
            key,
            Control::input(
                move |cx: &App| SharedString::from(get.read(cx).pref_str(key, default)),
                move |value: SharedString, cx: &mut App| {
                    set.update(cx, |store, cx| {
                        store.set_pref_str(key, value.to_string(), cx)
                    });
                },
            ),
        )
    }

    pub(crate) fn pref_dropdown(
        &self,
        key: &'static str,
        default: &'static str,
        options: Vec<(SharedString, SharedString)>,
    ) -> Control {
        let get = self.store();
        let set = self.store();
        self.synced(
            key,
            Control::dropdown(
                options,
                move |cx: &App| SharedString::from(get.read(cx).pref_str(key, default)),
                move |value: SharedString, cx: &mut App| {
                    set.update(cx, |store, cx| {
                        store.set_pref_str(key, value.to_string(), cx)
                    });
                },
            ),
        )
    }

    // ───────────────────────── 条目 ─────────────────────────

    /// 可缺省的文案：键不存在时为 `None`。
    fn optional(&self, key: &str) -> Option<SharedString> {
        let text = self.translator.text(key);
        (text != key).then(|| SharedString::from(text.to_owned()))
    }

    /// 带占位符的文案。
    pub(crate) fn t_with(&self, key: &str, values: &[(&str, &str)]) -> SharedString {
        SharedString::from(self.translator.text_with(key, values))
    }

    /// 带 `{n}` 占位符的文案。
    pub(crate) fn t_count(&self, key: &str, count: usize) -> SharedString {
        self.t_with(key, &[("n", &count.to_string())])
    }

    /// 标准设置行。文案键按 `name` 约定：标题 `set{name}`，可缺省的说明 `…Desc`、
    /// 补充说明 `…Help`、搜索同义词 `…Keywords`。
    pub(crate) fn setting(&self, name: &str, control: Control) -> SettingsRow {
        self.describe(name, SettingsRow::new(SharedString::default(), control))
    }

    /// 给自渲染行补上与 [`Self::setting`] 相同约定的文案（搜索与直达靠它定位）。
    pub(crate) fn describe(&self, name: &str, mut row: SettingsRow) -> SettingsRow {
        row.title = self.t(&format!("set{name}"));
        if let Some(text) = self.optional(&format!("set{name}Desc")) {
            row = row.description(text);
        }
        if let Some(text) = self.optional(&format!("set{name}Help")) {
            row = row.help(text);
        }
        row.keywords(self.optional(&format!("set{name}Keywords")))
    }

    /// 带标题的分组：标题 `setSec{name}`，可缺省的说明 `…Desc`。
    pub(crate) fn section(&self, name: &str) -> SettingsSection {
        let section = SettingsSection::new().title(self.t(&format!("setSec{name}")));
        match self.optional(&format!("setSec{name}Desc")) {
            Some(text) => section.subtitle(text),
            None => section,
        }
    }

    /// 分类页：标题 `setPage{name}`，可缺省的搜索同义词 `…Keywords`。
    pub(crate) fn page(
        &self,
        key: &'static str,
        group: NavGroup,
        name: &str,
        icon: impl Into<Icon>,
    ) -> SettingsPage {
        SettingsPage::new(key, group, self.t(&format!("setPage{name}")), icon).keywords(
            self.optional(&format!("setPage{name}Keywords"))
                .unwrap_or_default(),
        )
    }

    /// 子页：标题 `setSub{name}Title`，缺省时与入口行同名（`setSub{name}`）。
    pub(crate) fn subtab(&self, id: &'static str, name: &str) -> SettingsTab {
        let title = self
            .optional(&format!("setSub{name}Title"))
            .unwrap_or_else(|| self.t(&format!("setSub{name}")));
        SettingsTab::new(id, title)
    }

    /// 子页入口行：右侧显示当前值，整行点击进入 `page` 的子页 `tab`。
    pub(crate) fn subpage(
        &self,
        page: &'static str,
        tab: &'static str,
        name: &str,
        value: impl Into<SharedString>,
    ) -> SettingsRow {
        let navigate = self.navigate.clone();
        let target = SettingsTarget::tab(page, tab);
        let row = SettingsRow::new(
            self.t(&format!("setSub{name}")),
            Control::link(value, move |window, cx| {
                if let Some(navigate) = &navigate {
                    navigate(&target, window, cx);
                }
            }),
        )
        .subpage();
        match self.optional(&format!("setSub{name}Desc")) {
            Some(text) => row.description(text),
            None => row,
        }
    }

    /// 从属行未展开的原因：主项 `name` 尚未开启。
    pub(crate) fn needs_on(&self, name: &str) -> SharedString {
        self.t_with("setNeedsOn", &[("name", &self.t(&format!("set{name}")))])
    }

    /// 从属行未展开的原因：主项 `name` 须先选为某值。
    pub(crate) fn needs_value(&self, name: &str, value: &str) -> SharedString {
        let title = self.t(&format!("set{name}"));
        self.t_with("setNeedsValue", &[("name", &title), ("value", value)])
    }

    /// 「已开启 / 未开启」。
    pub(crate) fn on_off(&self, on: bool) -> SharedString {
        self.t(if on { "setValueOn" } else { "setValueOff" })
    }
}

/// `delete_files` → `DeleteFiles`；`or` → `Or`。
pub(crate) fn camel(value: &str) -> String {
    value
        .split('_')
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect()
}
