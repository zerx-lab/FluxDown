//! 通用：语言与单位、启动、后台驻留、隐私。

use fluxdown_protocol::{ShellStatusDto, TrayUnavailableReason};
use fluxdown_ui_components::FluxIcon;
use gpui::App;

use super::SectionContext;
use crate::ui::{Control, NavGroup, SettingsPage, SettingsRow, SettingsSection};

pub(crate) fn page(ctx: &SectionContext, cx: &mut App) -> SettingsPage {
    // 首次进入拉取系统集成状态（自启 / 文件关联 / URL scheme）。断线只读时不发；失败后
    // 本轮不再重发，重连 / 新快照后重新放行。
    let store = ctx.store.read(cx);
    if store.integration().is_none()
        && !store.is_read_only()
        && !store.in_flight("integration")
        && !store.load_attempted("integration")
        && ctx
            .store
            .update(cx, |store, _| store.begin_load("integration"))
    {
        ctx.store.update(cx, |store, cx| store.load_integration(cx));
    }

    ctx.page(
        "general",
        NavGroup::App,
        "General",
        FluxIcon::SlidersHorizontal,
    )
    .sections([
        SettingsSection::new()
            .row(ctx.setting("Language", super::appearance::language_field(ctx)))
            .row(ctx.setting(
                "FileSizeUnits",
                ctx.pref_dropdown(
                    fluxdown_ui_components::size_units::PREF_KEY,
                    "legacy",
                    vec![
                        ("legacy".into(), ctx.t("fileSizeUnitsLegacy")),
                        ("iec".into(), ctx.t("fileSizeUnitsIec")),
                    ],
                ),
            )),
        startup_section(ctx, cx),
        background_section(ctx, cx),
        ctx.section("Privacy").row(ctx.setting(
            "AnalyticsEnabled",
            ctx.pref_switch("analytics_enabled", true),
        )),
    ])
}

fn startup_section(ctx: &SectionContext, cx: &App) -> SettingsSection {
    let store = ctx.store.read(cx);
    let autostart_supported = !store.is_read_only()
        && store
            .integration()
            .is_some_and(|dto| dto.autostart_supported);
    ctx.section("Startup")
        .row(
            ctx.setting("AutoStartup", autostart_switch(ctx))
                .disabled(!autostart_supported),
        )
        .row(tray_row(
            ctx,
            store.shell(),
            ctx.setting(
                "StartMinimizedToTray",
                ctx.pref_switch("start_minimized_to_tray", false),
            ),
        ))
        .row(ctx.setting(
            "AutoResumeOnStart",
            ctx.daemon_switch("auto_resume_on_start"),
        ))
}

fn background_section(ctx: &SectionContext, cx: &App) -> SettingsSection {
    let shell = ctx.store.read(cx).shell();
    let section = ctx.section("Background").row(tray_row(
        ctx,
        shell,
        ctx.setting("CloseToTray", ctx.pref_switch("close_to_tray", true)),
    ));
    let section = if cfg!(windows) {
        section.row(tray_row(
            ctx,
            shell,
            ctx.setting(
                "TrayDownloadStatus",
                ctx.pref_switch("desktop.tray_download_status", true),
            ),
        ))
    } else {
        section
    };
    section.row(ctx.setting(
        "KeepAwakeWhileDownloading",
        ctx.pref_switch("download.keep_awake", false),
    ))
}

/// 依赖托盘的行。托盘由 agent 承载，可用性在运行期探测（Linux 取决于 StatusNotifier 宿主与
/// appindicator）；不可用时停用，并用原因替换说明，告诉用户关闭窗口后会发生什么。
fn tray_row(ctx: &SectionContext, shell: &ShellStatusDto, row: SettingsRow) -> SettingsRow {
    let row = row.disabled(!shell.tray_available);
    let reason = match shell.tray_unavailable_reason {
        None => return row,
        Some(TrayUnavailableReason::NotBuilt) => "trayUnavailableNotBuilt",
        Some(TrayUnavailableReason::NoDisplay) => "trayUnavailableNoDisplay",
        Some(TrayUnavailableReason::NoHost) => "trayUnavailableNoHost",
        Some(TrayUnavailableReason::InitFailed) => "trayUnavailableInitFailed",
    };
    row.description(ctx.t(reason))
}

/// 开机自启开关：值来自 agent 探测结果，切换即调用 agent 注册 / 注销。
fn autostart_switch(ctx: &SectionContext) -> Control {
    let get = ctx.store();
    let set = ctx.store();
    Control::switch(
        move |cx: &App| {
            get.read(cx)
                .integration()
                .is_some_and(|dto| dto.autostart_enabled)
        },
        move |value, cx: &mut App| set.update(cx, |store, cx| store.set_autostart(value, cx)),
    )
}
