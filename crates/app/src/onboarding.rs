//! 首次安装引导的装配：什么时候出现、选择写到哪里，以及收尾时怎样交接给主界面。
//!
//! 引导盖在主窗口里，用户走完或跳过之前主界面不渲染；期间会操作主界面的全局命令按 [`is_active`]
//! 挡住。是否待显示由 agent 记在偏好里，见 [`fluxdown_protocol::onboarding`]。

use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

use directories::UserDirs;
use fluxdown_protocol::{
    browser_extension::BrowserKind,
    capture_link::OpenAssociation,
    onboarding::{ONBOARDING_DONE, ONBOARDING_PREF_KEY, onboarding_pending},
};
use fluxdown_ui_components::toast;
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_onboarding::{
    BrowserTarget, OnboardingEvent, OnboardingHost, OnboardingView, PrivacySetting,
};
use fluxdown_ui_settings::SettingsStore;
use fluxdown_ui_shell::ShellView;
use fluxdown_ui_theme::{
    AccentScheme, BuiltinThemeId, COLOR_SCHEME_KEY, CUSTOM_COLOR_KEY, DARK_THEME_KEY,
    LIGHT_THEME_KEY, THEME_MODE_KEY, ThemeMode, ThemePreference,
};
use gpui::{
    App, AppContext as _, Bounds, Context, Entity, IntoElement, ParentElement as _, Pixels, Render,
    Styled as _, Subscription, WeakEntity, Window, div,
};
use gpui_component::WindowExt as _;

use crate::app::Desktop;

/// 引导里「设为默认」管的两种关联；`ed2k://` 只在设置里提供。
const LINKS: [OpenAssociation; 2] = [OpenAssociation::Magnet, OpenAssociation::Torrent];
const ANALYTICS_PREF: &str = "analytics_enabled";
const CDN_NETWORK_KEY: &str = "cdn_crowd_enabled";
const SAVE_DIR_KEY: &str = "default_save_dir";

/// 引导正盖在主窗口上：主界面看不见，会操作它的全局命令一律不执行。
pub(crate) fn is_active(cx: &App) -> bool {
    Desktop::global(cx)
        .main_view
        .as_ref()
        .and_then(WeakEntity::upgrade)
        .is_some_and(|view| view.read(cx).guide.is_some())
}

/// 主窗口的内容：主界面；引导还没走完时先盖上引导。
pub(crate) struct MainView {
    shell: Entity<ShellView>,
    translator: Entity<Translator>,
    settings: Entity<SettingsStore>,
    guide: Option<Guide>,
    /// 本窗口已走完引导：偏好写回失败时也不再重来一遍。
    dismissed: bool,
    /// 上次看到的设置可写状态；断线后恢复时据此补写「已完成」。
    writable: bool,
    _settings: Subscription,
}

struct Guide {
    view: Entity<OnboardingView>,
    /// 用户已走完，正在播收尾动画：主界面要在引导之下布局好。
    closing: bool,
    _events: Subscription,
}

impl MainView {
    pub(crate) fn new(
        shell: Entity<ShellView>,
        translator: Entity<Translator>,
        settings: Entity<SettingsStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            shell,
            translator,
            guide: None,
            dismissed: false,
            writable: !settings.read(cx).is_read_only(),
            _settings: cx.observe_in(&settings, window, Self::on_settings_changed),
            settings,
        };
        this.begin_if_pending(window, cx);
        this
    }

    fn on_settings_changed(
        &mut self,
        _: Entity<SettingsStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let writable = !self.settings.read(cx).is_read_only();
        let regained = writable && !self.writable;
        self.writable = writable;
        if self.dismissed && regained {
            self.record_done(cx);
        }
        if let Some(guide) = &self.guide {
            // 开关显示的是设置里的值：写入失败回滚、在设置窗口里改动都要跟着变。
            guide.view.update(cx, |_, cx| cx.notify());
            self.show_feedback(window, cx);
        } else {
            // 主窗口可能早于首个快照打开。
            self.begin_if_pending(window, cx);
        }
    }

    /// 记下引导已走完；断线时写不进去，等重连再补，否则下次启动又会出现。
    fn record_done(&self, cx: &mut Context<Self>) {
        self.settings.update(cx, |store, cx| {
            if !store.is_read_only() && onboarding_pending(store.preferences()) {
                store.set_pref_str(ONBOARDING_PREF_KEY, ONBOARDING_DONE, cx);
            }
        });
    }

    fn begin_if_pending(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dismissed || !onboarding_pending(self.settings.read(cx).preferences()) {
            return;
        }
        let host = Rc::new(Host {
            settings: self.settings.clone(),
            shell: self.shell.downgrade(),
        });
        let translator = self.translator.clone();
        let view = cx.new(|cx| OnboardingView::new(translator, host, window, cx));
        self.guide = Some(Guide {
            _events: cx.subscribe(&view, Self::on_guide_event),
            view,
            closing: false,
        });
        // 默认程序与浏览器要问系统，趁开场动画先探测。
        self.settings.update(cx, |store, cx| {
            store.load_integration(cx);
            store.load_browser_extensions(cx);
        });
        cx.notify();
    }

    fn on_guide_event(
        &mut self,
        _: Entity<OnboardingView>,
        event: &OnboardingEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            OnboardingEvent::Completed => {
                self.dismissed = true;
                if let Some(guide) = &mut self.guide {
                    guide.closing = true;
                }
                self.record_done(cx);
            }
            OnboardingEvent::Revealing => {
                self.shell.update(cx, |shell, cx| shell.play_entrance(cx));
            }
            OnboardingEvent::Finished => self.guide = None,
        }
        cx.notify();
    }

    /// 写设置失败与装扩展的提示平时只在设置窗口里显示；引导期间在主窗口弹出。
    fn show_feedback(&self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.settings.read(cx);
        let translator = self.translator.read(cx);
        let notification = match (store.last_error(), store.last_notice()) {
            (Some(error), _) => toast::error(translator.text(error.kind.i18n_key()).to_owned()),
            (None, Some(notice)) => toast::info(translator.text(notice).to_owned()),
            (None, None) => return,
        };
        self.settings
            .update(cx, |store, cx| store.clear_feedback(cx));
        window.push_notification(notification, cx);
    }
}

impl Render for MainView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let shell = self
            .guide
            .as_ref()
            .is_none_or(|guide| guide.closing)
            .then(|| self.shell.clone());
        div()
            .relative()
            .size_full()
            .children(shell)
            .children(self.guide.as_ref().map(|guide| guide.view.clone()))
    }
}

/// 把引导里的选择写进设置；与设置页写的是同一批键。
struct Host {
    settings: Entity<SettingsStore>,
    shell: WeakEntity<ShellView>,
}

impl OnboardingHost for Host {
    fn select_theme(&self, theme: BuiltinThemeId, cx: &mut App) {
        let appearance = theme.appearance();
        let system: ThemeMode = cx.window_appearance().into();
        let (slot, fixed) = if appearance.is_dark() {
            (DARK_THEME_KEY, ThemePreference::Dark)
        } else {
            (LIGHT_THEME_KEY, ThemePreference::Light)
        };
        // 所选主题与系统此刻的明暗一致时继续跟随系统，不一致才固定。
        let mode = if appearance == system {
            ThemePreference::System
        } else {
            fixed
        };
        self.settings.update(cx, |store, cx| {
            store.set_pref_str(slot, theme.pref_value(), cx);
            let default = ThemePreference::default().wire_name();
            if store.pref_str(THEME_MODE_KEY, default) != mode.wire_name() {
                store.set_pref_str(THEME_MODE_KEY, mode.wire_name(), cx);
            }
        });
    }

    fn select_accent(&self, scheme: AccentScheme, argb: u32, cx: &mut App) {
        self.settings.update(cx, |store, cx| {
            store.set_pref_str(COLOR_SCHEME_KEY, scheme.wire_name(), cx);
            if scheme == AccentScheme::Custom {
                store.set_pref_i64(CUSTOM_COLOR_KEY, i64::from(argb), cx);
            }
        });
    }

    fn browsers(&self, cx: &App) -> Vec<BrowserTarget> {
        self.settings
            .read(cx)
            .browser_extensions()
            .into_iter()
            .flat_map(|status| &status.browsers)
            .filter(|entry| entry.browser_installed)
            .map(|entry| BrowserTarget {
                kind: entry.browser,
                installed: entry.extension_version.is_some(),
            })
            .collect()
    }

    fn install_extension(&self, browser: BrowserKind, cx: &mut App) {
        self.settings
            .update(cx, |store, cx| store.install_browser_extension(browser, cx));
    }

    fn links_supported(&self, cx: &App) -> bool {
        let store = self.settings.read(cx);
        LINKS.iter().any(|link| store.association_supported(*link))
    }

    fn opens_links(&self, cx: &App) -> bool {
        let store = self.settings.read(cx);
        LINKS
            .iter()
            .filter(|link| store.association_supported(**link))
            .all(|link| store.association_enabled(*link))
    }

    fn set_opens_links(&self, enabled: bool, cx: &mut App) {
        self.settings.update(cx, |store, cx| {
            for link in LINKS {
                if store.association_supported(link) {
                    store.set_association(link, enabled, cx);
                }
            }
        });
    }

    fn downloads_dir(&self) -> Option<PathBuf> {
        let dirs = UserDirs::new()?;
        // 与引擎同一规则：系统没有答案（最小化 Linux 缺 `user-dirs.dirs`）时退回 `~/Downloads`。
        Some(
            dirs.download_dir()
                .map_or_else(|| dirs.home_dir().join("Downloads"), Path::to_path_buf),
        )
    }

    fn desktop_dir(&self) -> Option<PathBuf> {
        UserDirs::new()?.desktop_dir().map(Path::to_path_buf)
    }

    fn save_dir(&self, cx: &App) -> Option<PathBuf> {
        let dir = self.settings.read(cx).daemon_str(SAVE_DIR_KEY);
        let dir = dir.trim();
        (!dir.is_empty()).then(|| PathBuf::from(dir))
    }

    fn set_save_dir(&self, dir: &Path, cx: &mut App) {
        let dir = dir.display().to_string();
        self.settings
            .update(cx, |store, cx| store.set_daemon(SAVE_DIR_KEY, dir, cx));
    }

    fn privacy(&self, setting: PrivacySetting, cx: &App) -> bool {
        let store = self.settings.read(cx);
        match setting {
            PrivacySetting::Analytics => store.pref_bool(ANALYTICS_PREF, true),
            PrivacySetting::CdnNetwork => store.daemon_bool(CDN_NETWORK_KEY),
        }
    }

    fn set_privacy(&self, setting: PrivacySetting, enabled: bool, cx: &mut App) {
        self.settings.update(cx, |store, cx| match setting {
            PrivacySetting::Analytics => store.set_pref_bool(ANALYTICS_PREF, enabled, cx),
            PrivacySetting::CdnNetwork => store.set_daemon_bool(CDN_NETWORK_KEY, enabled, cx),
        });
    }

    fn shell_regions(&self, cx: &App) -> Vec<Bounds<Pixels>> {
        self.shell
            .upgrade()
            .map(|shell| shell.read(cx).region_bounds(cx))
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use fluxdown_protocol::{AgentSnapshot, onboarding::ONBOARDING_PENDING};
    use fluxdown_ui_i18n::I18nCatalog;
    use fluxdown_ui_settings::{PortFuture, SettingsPort};
    use fluxdown_ui_shell::ShellChrome;
    use gpui::{TestApp, TestAppWindow};
    use gpui_component::Root;
    use serde_json::{Value, json};

    use super::*;

    /// 记下全部 RPC；系统集成与浏览器状态给出固定答案，其余一律成功。
    #[derive(Default)]
    struct Agent(Mutex<Vec<(&'static str, Value)>>);

    impl SettingsPort for Agent {
        fn call(&self, method: &'static str, params: Value) -> PortFuture<Value> {
            use fluxdown_protocol::method as m;

            self.0.lock().expect("call log").push((method, params));
            let result = match method {
                m::AGENT_PLATFORM_INTEGRATION_GET => json!({
                    "autostartSupported": true,
                    "autostartEnabled": false,
                    "fileAssociationSupported": true,
                    "torrentAssociated": false,
                    "urlProtocolSupported": true,
                    "urlProtocols": { "magnet": false },
                    "desktopExecutable": "",
                }),
                m::AGENT_PLATFORM_BROWSER_EXTENSION_STATUS => json!({
                    "browsers": [
                        { "browser": "chrome", "browserInstalled": true },
                        { "browser": "edge", "browserInstalled": false },
                    ],
                }),
                _ => Value::Null,
            };
            Box::pin(async move { Ok(result) })
        }
    }

    struct Fixture {
        app: TestApp,
        agent: Arc<Agent>,
        settings: Entity<SettingsStore>,
        view: Entity<MainView>,
        window: TestAppWindow<Root>,
    }

    fn snapshot(onboarding: Option<&str>) -> AgentSnapshot {
        let mut snapshot = AgentSnapshot {
            daemon_connected: true,
            ..AgentSnapshot::default()
        };
        if let Some(state) = onboarding {
            snapshot
                .preferences
                .values
                .insert(ONBOARDING_PREF_KEY.to_owned(), state.into());
        }
        snapshot
    }

    /// 打开主窗口；`first` 是窗口打开前已经收到的快照。
    fn open(first: Option<AgentSnapshot>) -> Fixture {
        let mut app = TestApp::new();
        app.update(|cx| {
            gpui_component::init(cx);
            fluxdown_ui_theme::init(cx);
        });
        let agent = Arc::new(Agent::default());
        let settings = app.new_entity(|_| SettingsStore::new(agent.clone()));
        if let Some(first) = first {
            app.update_entity(&settings, |store, cx| store.replace_snapshot(&first, cx));
        }
        let store = settings.clone();
        let mut view = None;
        let window = app.open_window(|window, cx| {
            let catalog = I18nCatalog::load_embedded().expect("embedded translations");
            let translator = cx.new(|_| catalog.translator("en"));
            let chrome = ShellChrome {
                widgets: Vec::new(),
                catalog: Vec::new(),
                on_layout_change: Rc::new(|_, _| {}),
            };
            let shell =
                cx.new(|cx| ShellView::new(translator.clone(), Vec::new(), Vec::new(), chrome, cx));
            let main = cx.new(|cx| MainView::new(shell, translator, store, window, cx));
            view = Some(main.clone());
            Root::new(main, window, cx)
        });
        app.run_until_parked();
        Fixture {
            app,
            agent,
            settings,
            view: view.expect("the window builds its content"),
            window,
        }
    }

    impl Fixture {
        fn is_guiding(&self) -> bool {
            self.app
                .read_entity(&self.view, |view, _| view.guide.is_some())
        }

        fn emit(&mut self, event: OnboardingEvent) {
            self.app.update_entity(&self.view, |view, cx| {
                let guide = view.guide.as_ref().expect("the guide is showing");
                guide.view.update(cx, |_, cx| cx.emit(event));
            });
            self.app.run_until_parked();
        }

        fn host(&self) -> Host {
            Host {
                settings: self.settings.clone(),
                shell: self
                    .app
                    .read_entity(&self.view, |view, _| view.shell.downgrade()),
            }
        }

        fn pref(&self, key: &str) -> Option<Value> {
            self.app
                .read_entity(&self.settings, |store, _| store.pref(key).cloned())
        }
    }

    #[test]
    fn only_a_pending_guide_is_shown() {
        assert!(!open(Some(snapshot(None))).is_guiding());
        assert!(!open(Some(snapshot(Some(ONBOARDING_DONE)))).is_guiding());
        assert!(open(Some(snapshot(Some(ONBOARDING_PENDING)))).is_guiding());
    }

    #[test]
    fn the_guide_starts_when_the_first_snapshot_arrives_after_the_window() {
        let mut fixture = open(None);
        assert!(!fixture.is_guiding());
        let first = snapshot(Some(ONBOARDING_PENDING));
        fixture.app.update_entity(&fixture.settings, |store, cx| {
            store.replace_snapshot(&first, cx);
        });
        fixture.app.run_until_parked();
        assert!(fixture.is_guiding());
    }

    #[test]
    fn a_finished_guide_is_recorded_and_never_returns() {
        let mut fixture = open(Some(snapshot(Some(ONBOARDING_PENDING))));
        fixture.emit(OnboardingEvent::Completed);
        assert_eq!(
            fixture.pref(ONBOARDING_PREF_KEY),
            Some(ONBOARDING_DONE.into())
        );
        assert!(fixture.is_guiding(), "the finale still covers the window");
        fixture.emit(OnboardingEvent::Revealing);
        fixture.emit(OnboardingEvent::Finished);
        assert!(!fixture.is_guiding());

        // 写回失败后重连，快照里仍是「待显示」。
        let stale = snapshot(Some(ONBOARDING_PENDING));
        fixture.app.update_entity(&fixture.settings, |store, cx| {
            store.replace_snapshot(&stale, cx);
        });
        fixture.app.run_until_parked();
        assert!(!fixture.is_guiding());
    }

    #[test]
    fn a_guide_finished_offline_is_recorded_after_reconnecting() {
        let mut fixture = open(Some(snapshot(Some(ONBOARDING_PENDING))));
        fixture.app.update_entity(&fixture.settings, |store, cx| {
            store.mark_stale(cx);
        });
        fixture.app.run_until_parked();
        fixture.emit(OnboardingEvent::Completed);
        fixture.emit(OnboardingEvent::Finished);
        assert_eq!(
            fixture.pref(ONBOARDING_PREF_KEY),
            Some(ONBOARDING_PENDING.into())
        );
        let again = snapshot(Some(ONBOARDING_PENDING));
        fixture.app.update_entity(&fixture.settings, |store, cx| {
            store.replace_snapshot(&again, cx);
        });
        fixture.app.run_until_parked();
        assert!(!fixture.is_guiding());
        assert_eq!(
            fixture.pref(ONBOARDING_PREF_KEY),
            Some(ONBOARDING_DONE.into())
        );
    }

    #[test]
    fn a_finished_guide_leaves_nothing_behind() {
        let mut fixture = open(Some(snapshot(Some(ONBOARDING_PENDING))));
        let guide = fixture.app.read_entity(&fixture.view, |view, _| {
            let guide = view.guide.as_ref().expect("the guide is showing");
            guide.view.downgrade()
        });
        fixture.window.draw();
        fixture.emit(OnboardingEvent::Completed);
        fixture.emit(OnboardingEvent::Finished);
        fixture.window.draw();
        assert!(guide.upgrade().is_none());
    }

    #[test]
    fn a_theme_that_matches_the_system_keeps_following_it() {
        let mut fixture = open(Some(snapshot(Some(ONBOARDING_PENDING))));
        let host = fixture.host();
        let system: ThemeMode = fixture.app.read(|cx| cx.window_appearance().into());
        let (same, other) = if system.is_dark() {
            (BuiltinThemeId::Nord, BuiltinThemeId::WarmLight)
        } else {
            (BuiltinThemeId::WarmLight, BuiltinThemeId::Nord)
        };
        fixture.app.update(|cx| host.select_theme(same, cx));
        assert_eq!(fixture.pref(THEME_MODE_KEY), None);
        fixture.app.update(|cx| host.select_theme(other, cx));
        let fixed = if system.is_dark() { "light" } else { "dark" };
        assert_eq!(fixture.pref(THEME_MODE_KEY), Some(fixed.into()));
        fixture.app.update(|cx| host.select_theme(same, cx));
        assert_eq!(fixture.pref(THEME_MODE_KEY), Some("system".into()));
    }

    #[test]
    fn choices_reach_the_agent_through_the_settings_store() {
        use fluxdown_protocol::method as m;

        let mut fixture = open(Some(snapshot(Some(ONBOARDING_PENDING))));
        let host = fixture.host();
        fixture.app.read(|cx| {
            let browsers = host.browsers(cx);
            assert_eq!(browsers.len(), 1);
            assert_eq!(browsers[0].kind, BrowserKind::Chrome);
            assert!(!browsers[0].installed);
            assert!(host.links_supported(cx) && !host.opens_links(cx));
            assert!(host.privacy(PrivacySetting::Analytics, cx));
            assert!(host.privacy(PrivacySetting::CdnNetwork, cx));
            assert_eq!(host.save_dir(cx), None);
        });
        fixture.app.update(|cx| {
            host.set_opens_links(true, cx);
            host.set_privacy(PrivacySetting::Analytics, false, cx);
            host.set_privacy(PrivacySetting::CdnNetwork, false, cx);
            host.set_save_dir(Path::new("/media/下载"), cx);
        });
        fixture.app.read(|cx| {
            assert!(!host.privacy(PrivacySetting::Analytics, cx));
            assert!(!host.privacy(PrivacySetting::CdnNetwork, cx));
            assert_eq!(host.save_dir(cx), Some(PathBuf::from("/media/下载")));
        });
        // 等设置存储的合并窗口过去。
        fixture.app.advance_clock(std::time::Duration::from_secs(1));
        fixture.app.run_until_parked();
        let calls = fixture.agent.0.lock().expect("call log");
        let params = |method: &str| -> Vec<&Value> {
            calls
                .iter()
                .filter(|(name, _)| *name == method)
                .map(|(_, params)| params)
                .collect()
        };
        assert_eq!(
            params(m::AGENT_PLATFORM_SET_URL_PROTOCOL),
            [&json!({ "scheme": "magnet", "enabled": true })]
        );
        assert_eq!(
            params(m::AGENT_PLATFORM_SET_FILE_ASSOCIATION),
            [&json!({ "enabled": true })]
        );
        let written = serde_json::to_string(&*calls).expect("serializable calls");
        assert!(
            written.contains(r#""analytics_enabled":false"#),
            "{written}"
        );
        assert!(
            written.contains(r#""cdn_crowd_enabled":"false""#),
            "{written}"
        );
        assert!(
            written.contains(r#""default_save_dir":"/media/下载""#),
            "{written}"
        );
    }
}
