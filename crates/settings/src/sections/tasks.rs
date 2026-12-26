//! 下载任务：按任务先后排列——新建任务、下载中、下载完成后、下载记录，以及打开文件的命令。

use fluxdown_protocol::HASH_ALGORITHMS;
use fluxdown_ui_components::FluxIcon;
use gpui::{App, SharedString};

use super::{SectionContext, retention};
use crate::ui::{Control, NavGroup, SettingsPage, SettingsSection, WIDE_CONTROL_WIDTH};

pub(crate) fn page(ctx: &SectionContext, cx: &App) -> SettingsPage {
    let hashing = ctx.store.read(cx).daemon_bool("hash_after_download");
    ctx.page("tasks", NavGroup::Download, "Tasks", FluxIcon::Download)
        .sections([
            new_download_section(ctx, cx),
            running_section(ctx),
            ctx.section("AfterDownload")
                .row(ctx.setting(
                    "MediaOutputContainer",
                    ctx.daemon_enum_dropdown("media_output_container", "mediaOutputContainer"),
                ))
                .row(ctx.setting("UseServerTime", ctx.daemon_switch("use_server_time")))
                .row(
                    ctx.setting(
                        "HashAfterDownload",
                        ctx.daemon_switch("hash_after_download"),
                    )
                    .kids(
                        hashing,
                        ctx.needs_on("HashAfterDownload"),
                        [ctx.setting(
                            "HashAlgorithm",
                            ctx.daemon_dropdown("hash_algorithm", hash_algorithm_options()),
                        )],
                    ),
                ),
            ctx.section("Records")
                .row(ctx.setting("CompletedRecordRetention", retention::control(ctx)))
                .row(ctx.setting(
                    "FileMissingAction",
                    ctx.daemon_enum_dropdown("file_missing_action", "fileMissing"),
                ))
                .row(ctx.setting("IdleFileScan", ctx.daemon_switch("idle_file_scan"))),
            SettingsSection::new()
                .width(WIDE_CONTROL_WIDTH)
                .row(ctx.setting("RevealFileCmdLabel", ctx.pref_input("reveal_file_cmd", ""))),
        ])
}

fn new_download_section(ctx: &SectionContext, cx: &App) -> SettingsSection {
    let silent = ctx
        .store
        .read(cx)
        .pref_bool("download.silent_download", false);
    ctx.section("NewDownload")
        .row(
            ctx.setting(
                "SilentDownload",
                ctx.pref_switch("download.silent_download", false),
            )
            .kids(
                silent,
                ctx.needs_on("SilentDownload"),
                [
                    ctx.setting(
                        "SilentAutoCategory",
                        ctx.pref_switch("download.silent_auto_category", true),
                    ),
                    ctx.setting(
                        "SilentSkipSelection",
                        ctx.pref_switch("download.silent_skip_selection", false),
                    ),
                ],
            ),
        )
        .row(ctx.setting("DefaultQueueSetting", default_queue_control(ctx, cx)))
}

fn default_queue_control(ctx: &SectionContext, cx: &App) -> Control {
    let mut options = vec![(SharedString::from(""), ctx.t("defaultQueue"))];
    options.extend(ctx.store.read(cx).queues().iter().map(|queue| {
        let label = match queue.queue_id.as_str() {
            fluxdown_protocol::MAIN_QUEUE_ID => ctx.t("mainQueue"),
            fluxdown_protocol::LATER_QUEUE_ID => ctx.t("laterQueue"),
            _ => SharedString::from(queue.name.clone()),
        };
        (SharedString::from(queue.queue_id.clone()), label)
    }));
    ctx.daemon_dropdown("default_queue_id", options)
}

fn running_section(ctx: &SectionContext) -> SettingsSection {
    ctx.section("Running")
        .row(ctx.setting("MaxConcurrent", ctx.daemon_number("max_concurrent_tasks")))
        .row(
            ctx.setting(
                "AutoRetryCount",
                ctx.daemon_number("max_auto_retries")
                    .unit(ctx.t("setUnitTimes")),
            ),
        )
        .row(
            ctx.setting(
                "AutoRetryDelay",
                ctx.daemon_number("auto_retry_delay_secs")
                    .unit(ctx.t("setUnitSeconds")),
            ),
        )
}

/// 与 `fluxdown_ui_downloads` 的 `hash_algorithm_label` 同映射。设置 crate 不依赖下载
/// crate，四值技术名在这里再写一份。
fn hash_algorithm_options() -> Vec<(SharedString, SharedString)> {
    HASH_ALGORITHMS
        .iter()
        .map(|algorithm| {
            (
                SharedString::from(*algorithm),
                SharedString::from(hash_algorithm_label(algorithm)),
            )
        })
        .collect()
}

fn hash_algorithm_label(algorithm: &str) -> String {
    match algorithm {
        "md5" => "MD5".to_owned(),
        "sha1" => "SHA-1".to_owned(),
        "sha256" => "SHA-256".to_owned(),
        "sha512" => "SHA-512".to_owned(),
        other => other.to_ascii_uppercase(),
    }
}
