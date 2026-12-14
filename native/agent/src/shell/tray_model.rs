//! 由 agent 快照推导托盘展示（可见性、文案、关机倒计时），只在输入变化时推送给宿主。

use std::path::Path;
use std::sync::Arc;

use fluxdown_protocol::app_icon::AppIconChoice;
use fluxdown_protocol::{AgentSnapshot, PowerAction, PowerStatusDto};
use fluxdown_ui_i18n::{I18nCatalog, Translator};
use serde_json::Value;

use super::{
    TrayIconSource, TrayModel, TrayPort,
    quiet_batches::{QuietBatch, QuietBatches},
};
use crate::app_icon::IconStore;
use crate::event_hub::AgentEventHub;

const DEFAULT_TOOLTIP: &str = "FluxDown";

#[derive(Clone, Debug, PartialEq, Eq)]
struct Inputs {
    visible: bool,
    locale: Option<String>,
    power: PowerStatusDto,
    game_mode_active: bool,
    icon: AppIconChoice,
    downloads: Option<(u32, u64)>,
    quiet_batch: Option<QuietBatch>,
}

impl Inputs {
    fn read(snapshot: &AgentSnapshot, quiet_batch: Option<QuietBatch>) -> Self {
        let stats = &snapshot.daemon.runtime_stats;
        Self {
            visible: snapshot.shell.tray_available && snapshot.shell.resident,
            locale: snapshot
                .preferences
                .values
                .get("general.locale")
                .and_then(Value::as_str)
                .filter(|locale| *locale != "system")
                .map(str::to_owned),
            power: snapshot.power,
            game_mode_active: snapshot.game_mode.active,
            icon: crate::app_icon::choice_of(&snapshot.preferences),
            downloads: snapshot.daemon_connected.then(|| {
                (
                    stats.active_tasks,
                    u64::from(stats.pending_tasks) + u64::from(stats.retry_pending_tasks),
                )
            }),
            quiet_batch,
        }
    }
}

pub(super) struct TrayPresenter {
    port: Option<Arc<dyn TrayPort>>,
    translator: Option<Translator>,
    last: Option<Inputs>,
    #[cfg(windows)]
    last_dot: Option<super::DownloadDot>,
    icons: IconStore,
    /// 当前选择对应的图标；选择变化时才重新读取 / 缩放图片。
    icon: Option<(AppIconChoice, TrayIconSource)>,
}

impl TrayPresenter {
    pub(super) fn new(port: Option<Arc<dyn TrayPort>>, agent_data_dir: impl AsRef<Path>) -> Self {
        let translator = port
            .as_ref()
            .and_then(|_| match I18nCatalog::load_embedded() {
                Ok(catalog) => Some(catalog.translator(&fluxdown_ui_i18n::system_locale())),
                Err(error) => {
                    tracing::warn!(error = %error, "tray translations unavailable");
                    None
                }
            });
        Self {
            port,
            translator,
            last: None,
            #[cfg(windows)]
            last_dot: None,
            icons: IconStore::new(agent_data_dir.as_ref()),
            icon: None,
        }
    }

    pub(super) fn update(&mut self, events: &AgentEventHub, quiet_batches: Option<&QuietBatches>) {
        let Self {
            port,
            translator,
            last,
            #[cfg(windows)]
            last_dot,
            icons,
            icon,
        } = self;
        let (Some(port), Some(translator)) = (port.as_ref(), translator.as_mut()) else {
            return;
        };
        let quiet_batch = quiet_batches.and_then(QuietBatches::latest);
        let inputs = events.inspect(|snapshot| Inputs::read(snapshot, quiet_batch));
        #[cfg(windows)]
        let download_dot = events.tray_download_dot();
        let unchanged = last.as_ref() == Some(&inputs);
        #[cfg(windows)]
        let unchanged = unchanged && *last_dot == download_dot;
        if unchanged {
            return;
        }
        let locale = inputs
            .locale
            .clone()
            .unwrap_or_else(fluxdown_ui_i18n::system_locale);
        translator.set_locale(&locale);
        let mut model = build(translator, &inputs, COUNTDOWN_IN_MENU);
        model.icon = cached_icon(icon, icons, &inputs.icon);
        #[cfg(windows)]
        {
            model.download_dot = download_dot;
            if let Some(dot) = download_dot {
                use std::fmt::Write as _;
                let label = match dot {
                    super::DownloadDot::Downloading => "trayDownloadsInProgress",
                    super::DownloadDot::Completed => "trayDownloadsCompleted",
                    super::DownloadDot::Failed => "trayDownloadsFailed",
                };
                let result = write!(model.tooltip, " · {}", translator.text(label));
                debug_assert!(result.is_ok());
            }
            *last_dot = download_dot;
        }
        port.apply(&model);
        *last = Some(inputs);
    }
}

/// 选择没变就复用上次的图标；变化时才读图片、缩放（读不出来回落默认，见 `tray_icon_source`）。
fn cached_icon(
    cache: &mut Option<(AppIconChoice, TrayIconSource)>,
    store: &IconStore,
    choice: &AppIconChoice,
) -> TrayIconSource {
    if let Some((cached, source)) = cache
        && cached == choice
    {
        return source.clone();
    }
    let source = crate::app_icon::tray_icon_source(choice, store);
    *cache = Some((choice.clone(), source.clone()));
    source
}

/// macOS 不给状态栏项设 tooltip（#953：macOS 27 上 tooltip 收不到移出事件而常驻），
/// 倒计时改挂在取消完成动作的菜单项上。
const COUNTDOWN_IN_MENU: bool = cfg!(target_os = "macos");

fn build(translator: &Translator, inputs: &Inputs, countdown_in_menu: bool) -> TrayModel {
    let (countdown_key, cancel_key) = match inputs.power.action {
        PowerAction::Shutdown => ("shutdownCountdown", "trayCancelShutdown"),
        PowerAction::Sleep => ("sleepCountdown", "trayCancelSleep"),
        PowerAction::Quit => ("quitCountdown", "trayCancelQuit"),
    };
    let remaining = inputs.power.countdown_remaining_secs.map(format_remaining);
    let tooltip = remaining.as_ref().map_or_else(
        || DEFAULT_TOOLTIP.to_owned(),
        |time| translator.text_with(countdown_key, &[("time", time)]),
    );
    let cancel_shutdown = inputs.power.armed_delay_secs.map(|_| {
        let label = translator.text(cancel_key);
        match remaining.as_ref() {
            Some(time) if countdown_in_menu => format!("{label} ({time})"),
            _ => label.to_owned(),
        }
    });
    let mut downloads_status = inputs.downloads.map_or_else(
        || translator.text("trayDownloadsUnavailable").to_owned(),
        |(active, waiting)| {
            translator.text_with(
                "trayDownloadsStatus",
                &[
                    ("active", &active.to_string()),
                    ("waiting", &waiting.to_string()),
                ],
            )
        },
    );
    if let Some(batch) = inputs.quiet_batch {
        let summary =
            batch.label(|key, count| translator.text_with(key, &[("count", &count.to_string())]));
        downloads_status.push_str(" · ");
        downloads_status
            .push_str(&translator.text_with("quietBatchLatest", &[("summary", &summary)]));
    }
    TrayModel {
        visible: inputs.visible,
        show_window: translator.text("trayShowWindow").to_owned(),
        downloads_status,
        failed_downloads: translator.text("trayFailedDownloads").to_owned(),
        settings: translator.text("settings").to_owned(),
        pause_all: translator.text("pauseAll").to_owned(),
        resume_all: translator.text("resumeAll").to_owned(),
        game_mode: translator.text("gameMode").to_owned(),
        game_mode_checked: inputs.game_mode_active,
        cancel_shutdown,
        restart: translator.text("trayRestart").to_owned(),
        quit: translator.text("trayExit").to_owned(),
        tooltip,
        // 图标由 `TrayPresenter` 按应用图标偏好填入（需要读图片文件）。
        icon: TrayIconSource::Default,
        #[cfg(windows)]
        download_dot: None,
    }
}

/// `mm:ss`，与 GPUI `crates/app/src/power.rs::format_remaining` 一致。
fn format_remaining(total_secs: u64) -> String {
    format!("{:02}:{:02}", total_secs / 60, total_secs % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn translator(locale: &str) -> Translator {
        I18nCatalog::load_embedded()
            .expect("embedded catalog")
            .translator(locale)
    }

    #[test]
    fn countdown_drives_tooltip_and_cancel_item() {
        let inputs = Inputs {
            visible: true,
            locale: Some("zh".to_owned()),
            power: PowerStatusDto {
                armed_delay_secs: Some(60),
                countdown_remaining_secs: Some(65),
                action: PowerAction::Shutdown,
                ..PowerStatusDto::default()
            },
            game_mode_active: false,
            icon: AppIconChoice::Default,
            downloads: None,
            quiet_batch: None,
        };
        let model = build(&translator("zh"), &inputs, false);
        assert!(model.tooltip.contains("01:05"), "{}", model.tooltip);
        let cancel = model.cancel_shutdown.expect("cancel item while armed");
        assert!(!cancel.contains("01:05"), "{cancel}");

        let model = build(&translator("zh"), &inputs, true);
        let cancel = model.cancel_shutdown.expect("cancel item while armed");
        assert!(cancel.ends_with("(01:05)"), "{cancel}");

        let idle = Inputs {
            power: PowerStatusDto::default(),
            ..inputs
        };
        let model = build(&translator("zh"), &idle, true);
        assert_eq!(model.tooltip, DEFAULT_TOOLTIP);
        assert_eq!(model.cancel_shutdown, None);
    }

    /// 查表缺键时 `Translator` 回退为键名；托盘文案必须全部存在于 en / zh 基线。
    #[test]
    fn menu_labels_exist_in_both_baselines() {
        for (action, countdown_key, cancel_key) in [
            (
                PowerAction::Shutdown,
                "shutdownCountdown",
                "trayCancelShutdown",
            ),
            (PowerAction::Sleep, "sleepCountdown", "trayCancelSleep"),
            (PowerAction::Quit, "quitCountdown", "trayCancelQuit"),
        ] {
            let inputs = Inputs {
                visible: true,
                locale: None,
                power: PowerStatusDto {
                    armed_delay_secs: Some(0),
                    countdown_remaining_secs: Some(1),
                    action,
                    ..PowerStatusDto::default()
                },
                game_mode_active: false,
                icon: AppIconChoice::Default,
                downloads: Some((0, 0)),
                quiet_batch: None,
            };
            for locale in ["en", "zh"] {
                let model = build(&translator(locale), &inputs, false);
                for (label, key) in [
                    (model.show_window.as_str(), "trayShowWindow"),
                    (model.pause_all.as_str(), "pauseAll"),
                    (model.resume_all.as_str(), "resumeAll"),
                    (model.game_mode.as_str(), "gameMode"),
                    (model.restart.as_str(), "trayRestart"),
                    (model.quit.as_str(), "trayExit"),
                    (
                        model.cancel_shutdown.as_deref().unwrap_or_default(),
                        cancel_key,
                    ),
                ] {
                    assert_ne!(label, key, "{locale} is missing {key}");
                }
                assert!(!model.tooltip.contains(countdown_key), "{locale}");
            }
        }
    }

    #[test]
    fn tray_summary_separates_active_work_from_disconnected_state() {
        let mut snapshot = AgentSnapshot::default();
        snapshot.daemon.runtime_stats.active_tasks = 2;
        snapshot.daemon.runtime_stats.pending_tasks = 3;
        snapshot.daemon.runtime_stats.retry_pending_tasks = 4;
        let english = translator("en");
        let disconnected = build(&english, &Inputs::read(&snapshot, None), true);
        assert_eq!(disconnected.downloads_status, "Download status unavailable");

        snapshot.daemon_connected = true;
        let connected = build(&english, &Inputs::read(&snapshot, None), true);
        assert_eq!(connected.downloads_status, "Active: 2 · Waiting: 7");
        assert_eq!(connected.failed_downloads, "Failed Downloads");
    }

    #[tokio::test]
    async fn tray_summary_retains_a_mixed_receipt_when_notifications_are_off() {
        let receipts = QuietBatches::default();
        receipts.record(1, 1);
        receipts.record(2, 1);
        let mixed = tokio::time::timeout(std::time::Duration::from_secs(3), receipts.next())
            .await
            .expect("receipt should settle after the quiet window");
        assert_eq!(mixed.for_notification(false, false), None);
        let model = build(
            &translator("en"),
            &Inputs::read(&AgentSnapshot::default(), receipts.latest()),
            true,
        );
        assert!(
            model
                .downloads_status
                .ends_with("Last silent intake: Added: 2 · Not added: 1"),
            "{}",
            model.downloads_status
        );
    }

    #[test]
    fn tray_app_icon_is_compared_by_key_not_bytes() {
        let bolt = TrayIconSource::Image {
            key: "bolt".to_owned(),
            png: Arc::from(&b"one"[..]),
        };
        let same_key = TrayIconSource::Image {
            key: "bolt".to_owned(),
            png: Arc::from(&b"two"[..]),
        };
        let custom = TrayIconSource::Image {
            key: "custom:0a1b2c".to_owned(),
            png: Arc::from(&b"one"[..]),
        };

        assert_eq!(bolt, same_key);
        assert_ne!(bolt, custom);
        assert_ne!(bolt, TrayIconSource::Default);
        assert_eq!(TrayIconSource::Default, TrayIconSource::Default);
    }

    #[test]
    fn tray_app_icon_cache_reloads_only_when_the_choice_changes() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdown-tray-icon-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let store = IconStore::new(&dir);
        let mut cache = None;

        let first = cached_icon(&mut cache, &store, &AppIconChoice::Default);
        assert_eq!(first, TrayIconSource::Default);
        let cached_choice = cache.as_ref().map(|(choice, _)| choice.clone());
        assert_eq!(cached_choice, Some(AppIconChoice::Default));

        // 自定义图片不存在：回落默认，但缓存键记的是用户的选择，不会每次重读磁盘。
        let custom = AppIconChoice::Custom {
            revision: "0a1b2c3d4e5f".to_owned(),
        };
        assert_eq!(
            cached_icon(&mut cache, &store, &custom),
            TrayIconSource::Default
        );
        let cached_choice = cache.as_ref().map(|(choice, _)| choice.clone());
        assert_eq!(cached_choice, Some(custom));
    }
}
