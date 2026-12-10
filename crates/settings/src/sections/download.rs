//! 下载：常规（保存位置、行为）、连接（连接与性能、自动重试）、文件（文件处理、任务记录）、高级、自定义分类。

use fluxdown_protocol::capture_link::parse_capture_device_rule;
use fluxdown_protocol::{HASH_ALGORITHMS, HIGH_SEGMENTS_WARN_ABOVE, SEVERE_SEGMENTS_WARN_ABOVE};
use fluxdown_ui_components::{
    ButtonVariant, CalloutTone, FluxIcon, RevealCallout, button, field_error, loading_button,
    tabular_numbers,
};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::{CONTROL_HEIGHT, active_theme};
use gpui::{
    App, AppContext as _, Entity, IntoElement as _, ParentElement, SharedString, Styled,
    Subscription, Window, prelude::FluentBuilder as _, px,
};
use gpui_component::{
    Disableable as _, h_flex,
    input::{InputEvent, Textarea, TextareaState},
    switch::Switch,
    v_flex,
};

use super::{
    SectionContext, aria2_options, auto_quantity, categories, rate_limit, retention,
    site_request_headers, site_user_agent_rules, user_agent,
};
use crate::ui::{
    Control, Explain, SettingsPage, SettingsSection, SettingsTab, body_text, meta_text,
};

pub(crate) fn page(ctx: &SectionContext, cx: &mut App) -> SettingsPage {
    let store = ctx.store.read(cx);
    // 先只读判定：渲染期写 store 会让其他读它的 retained 视图白白重建。
    if store.conn_policy().is_none()
        && !store.load_attempted("connPolicy")
        && ctx
            .store
            .update(cx, |store, _| store.begin_load("connPolicy"))
    {
        ctx.store.update(cx, |store, cx| store.load_conn_policy(cx));
    }
    SettingsPage::new(
        "download",
        ctx.t("settingsCatDownload"),
        ctx.t("settingsCatDownloadDesc"),
        FluxIcon::Download,
    )
    .tab(
        SettingsTab::new("general", ctx.t("settingsTabGeneral"))
            .sections([save_location_section(ctx), behavior_section(ctx, cx)]),
    )
    .tab(
        SettingsTab::new("connection", ctx.t("settingsTabConnection")).sections([
            connection_section(ctx, cx),
            game_mode_section(ctx),
            retry_section(ctx),
        ]),
    )
    .tab(SettingsTab::new("files", ctx.t("settingsTabFiles")).sections(files_sections(ctx)))
    .tab(
        SettingsTab::new("advanced", ctx.t("settingsGroupAdvanced")).sections(
            std::iter::once(advanced_section(ctx, cx)).chain(site_request_headers::group(ctx, cx)),
        ),
    )
    .tab(
        SettingsTab::new("categories", ctx.t("customCategories"))
            .section(categories::group(ctx, cx)),
    )
}

fn save_location_section(ctx: &SectionContext) -> SettingsSection {
    SettingsSection::new()
        .title(ctx.t("settingsGroupSaveLocation"))
        .row(ctx.item(
            "defaultSaveDir",
            Some("defaultSaveDirDesc"),
            save_dir_control(ctx),
        ))
        .row(ctx.item(
            "rememberLastSaveDir",
            Some("rememberLastSaveDirDesc"),
            ctx.pref_switch("download.remember_last_save_dir", false),
        ))
        .row(ctx.item(
            "rememberLastDownloadTarget",
            Some("rememberLastDownloadTargetDesc"),
            ctx.pref_switch(REMEMBER_LAST_TARGET_PREF, false),
        ))
        .row(
            ctx.item(
                "saveDirHistory",
                Some("saveDirHistoryDesc"),
                save_dir_history_control(ctx),
            )
            .keywords([
                ctx.t("clearSaveDirHistory"),
                ctx.t("clearSaveDirHistoryDesc"),
                ctx.t("clearSaveDirHistoryAction"),
            ]),
        )
}

/// 新建下载保存目录历史与分类目录记忆（设备本地偏好，与 `fluxdown_ui_downloads` 的
/// `SAVE_DIR_HISTORY_PREF` / `CATEGORY_SAVE_DIR_HISTORY_PREF` / `SAVE_DIR_HISTORY_ENABLED_PREF`
/// 同键）。
const SAVE_DIR_HISTORY_PREF: &str = "download.save_dir_history";
const CATEGORY_SAVE_DIR_HISTORY_PREF: &str = "download.category_save_dir_history";
const SAVE_DIR_HISTORY_ENABLED_PREF: &str = "download.save_dir_history_enabled";
/// 新建下载是否恢复上次「下载到」目标设备（设备本地偏好，与 `fluxdown_ui_downloads` 的
/// `REMEMBER_LAST_TARGET_PREF` 同键；缺省关闭 = 默认本机）。
const REMEMBER_LAST_TARGET_PREF: &str = "download.remember_last_target";
const CAPTURE_DEVICE_RULES_PREF: &str = "download.capture_device_rules";

/// 「记住历史保存路径」：开关 + 有记录时才出现的「清空历史记录」（含分类目录记忆，
/// 两个键各写墓碑移除偏好）。清空与开关无关：关掉开关后旧记录仍可清空。
fn save_dir_history_control(ctx: &SectionContext) -> Control {
    let store = ctx.store();
    let label = ctx.t("clearSaveDirHistoryAction");
    Control::custom(move |disabled, _key, _window, cx: &mut App| {
        let tokens = active_theme(cx).tokens();
        let (enabled, empty) = {
            let store = store.read(cx);
            let empty = store
                .pref(SAVE_DIR_HISTORY_PREF)
                .and_then(serde_json::Value::as_array)
                .is_none_or(Vec::is_empty)
                && store
                    .pref(CATEGORY_SAVE_DIR_HISTORY_PREF)
                    .and_then(serde_json::Value::as_object)
                    .is_none_or(serde_json::Map::is_empty);
            (store.pref_bool(SAVE_DIR_HISTORY_ENABLED_PREF, true), empty)
        };
        let clear_store = store.clone();
        let toggle_store = store.clone();
        h_flex()
            .gap(tokens.spacing.md)
            .items_center()
            .when(!empty, |this| {
                this.child(
                    button(
                        "download-clear-save-dir-history",
                        label.clone(),
                        ButtonVariant::Ghost,
                        cx,
                    )
                    .on_click(move |_, _, cx| {
                        clear_store.update(cx, |store, cx| {
                            store.set_pref(SAVE_DIR_HISTORY_PREF, serde_json::Value::Null, cx);
                            store.set_pref(
                                CATEGORY_SAVE_DIR_HISTORY_PREF,
                                serde_json::Value::Null,
                                cx,
                            );
                        });
                    })
                    .disabled(disabled),
                )
            })
            .child(
                Switch::new("download-save-dir-history-switch")
                    .checked(enabled)
                    .disabled(disabled)
                    .on_click(move |checked: &bool, _, cx| {
                        let checked = *checked;
                        toggle_store.update(cx, |store, cx| {
                            store.set_pref_bool(SAVE_DIR_HISTORY_ENABLED_PREF, checked, cx);
                        });
                    }),
            )
    })
}

/// 目录选择：文本输入 + 系统目录选择器。
fn save_dir_control(ctx: &SectionContext) -> Control {
    let store = ctx.store();
    let browse = ctx.t("browse");
    Control::custom(move |disabled, _key, _window, cx: &mut App| {
        let tokens = active_theme(cx).tokens();
        let current = store.read(cx).daemon_str("default_save_dir");
        let pick_store = store.clone();
        h_flex()
            .gap(tokens.spacing.sm)
            .items_center()
            .child(
                body_text(cx)
                    .max_w(active_theme(cx).text_extent(320.))
                    .truncate()
                    .text_color(if current.is_empty() {
                        tokens.colors.muted_foreground
                    } else {
                        tokens.colors.foreground
                    })
                    .child(SharedString::from(current)),
            )
            .child(
                button(
                    "download-pick-save-dir",
                    browse.clone(),
                    ButtonVariant::Secondary,
                    cx,
                )
                .on_click(move |_, _, cx| {
                    let store = pick_store.clone();
                    let receiver = cx.prompt_for_paths(gpui::PathPromptOptions {
                        files: false,
                        directories: true,
                        multiple: false,
                        prompt: None,
                    });
                    cx.spawn(async move |cx| {
                        if let Ok(Ok(Some(paths))) = receiver.await
                            && let Some(path) = paths.first()
                        {
                            let text = path.display().to_string();
                            store.update(cx, |store, cx| {
                                store.set_daemon("default_save_dir", text, cx);
                            });
                        }
                    })
                    .detach();
                })
                .disabled(disabled),
            )
    })
}

struct CaptureDeviceRulesEditor {
    state: Entity<TextareaState>,
    last_synced: String,
    _subscription: Subscription,
}

fn capture_device_rules_control(ctx: &SectionContext) -> Control {
    let store = ctx.store();
    let translator = ctx.translator.clone();
    Control::custom(
        move |disabled, _row_key: &SharedString, window: &mut Window, cx: &mut App| {
            let current = store.read(cx).pref_str(CAPTURE_DEVICE_RULES_PREF, "");
            let invalid_line = current.lines().enumerate().find_map(|(index, line)| {
                (!line.trim().is_empty() && parse_capture_device_rule(line).is_none())
                    .then_some(index + 1)
            });
            let editor = window.use_keyed_state(CAPTURE_DEVICE_RULES_PREF, cx, {
                let store = store.clone();
                let current = current.clone();
                move |window, cx| {
                    let state = cx.new(|cx| {
                        TextareaState::new(window, cx)
                            .default_value(current.clone())
                            .placeholder("zip=cloud:device-id\npdf=link:fingerprint")
                    });
                    let _subscription = cx.subscribe(
                        &state,
                        move |editor: &mut CaptureDeviceRulesEditor,
                              state,
                              event: &InputEvent,
                              cx| {
                            if matches!(event, InputEvent::Change) {
                                let value = state.read(cx).value();
                                let value: &str = value.as_ref();
                                if value != editor.last_synced.as_str() {
                                    editor.last_synced = value.to_string();
                                    store.update(cx, |store, cx| {
                                        store.set_pref_str(CAPTURE_DEVICE_RULES_PREF, value, cx);
                                    });
                                }
                            }
                        },
                    );
                    CaptureDeviceRulesEditor {
                        state,
                        last_synced: current,
                        _subscription,
                    }
                }
            });
            if editor.read(cx).last_synced != current {
                editor.update(cx, |editor, cx| {
                    let text = SharedString::from(current.clone());
                    editor.last_synced = current;
                    editor
                        .state
                        .update(cx, |state, cx| state.set_value(text, window, cx));
                });
            }
            let input = Textarea::new(&editor.read(cx).state)
                .h(px(120.) + (active_theme(cx).density().control - CONTROL_HEIGHT) * 6.)
                .w_full()
                .disabled(disabled);
            v_flex()
                .w_full()
                .gap(active_theme(cx).tokens().spacing.xs)
                .child(input)
                .when_some(invalid_line, |column, line| {
                    let line = line.to_string();
                    column.child(field_error(
                        translator.text_with("captureDeviceRuleInvalidLine", &[("line", &line)]),
                        cx,
                    ))
                })
                .into_any_element()
        },
    )
}

fn behavior_section(ctx: &SectionContext, cx: &mut App) -> SettingsSection {
    let silent = ctx
        .store
        .read(cx)
        .pref_bool("download.silent_download", false);
    let mut section = SettingsSection::new()
        .title(ctx.t("settingsGroupBehavior"))
        .row(ctx.item(
            "silentDownload",
            Some("silentDownloadDesc"),
            ctx.pref_switch("download.silent_download", false),
        ));
    if silent {
        section = section
            .row(ctx.item(
                "silentAutoCategory",
                Some("silentAutoCategoryDesc"),
                ctx.pref_switch("download.silent_auto_category", true),
            ))
            .row(ctx.item(
                "silentSkipSelection",
                Some("silentSkipSelectionDesc"),
                ctx.pref_switch("download.silent_skip_selection", false),
            ));
    }
    section
        .row(ctx.item(
            "defaultQueueSetting",
            Some("defaultQueueSettingDesc"),
            default_queue_control(ctx, cx),
        ))
        .row(
            ctx.item(
                "captureDeviceRules",
                Some("captureDeviceRulesDesc"),
                capture_device_rules_control(ctx),
            )
            .vertical(),
        )
}

/// 「文件」Tab：落盘冲突、文件时间与校验 + 已完成任务记录的保留与清理。
fn files_sections(ctx: &SectionContext) -> [SettingsSection; 2] {
    [
        SettingsSection::new()
            .title(ctx.t("settingsGroupFileHandling"))
            .row(ctx.item(
                "fileExistsBehavior",
                Some("fileExistsBehaviorDesc"),
                ctx.daemon_enum_dropdown("file_exists_behavior", "fileExists"),
            ))
            .row(ctx.item(
                "useServerTime",
                Some("useServerTimeDesc"),
                ctx.daemon_switch("use_server_time"),
            ))
            .row(ctx.item(
                "mediaOutputContainer",
                Some("mediaOutputContainerDesc"),
                ctx.daemon_enum_dropdown("media_output_container", "mediaOutputContainer"),
            ))
            .row(ctx.item(
                "hashAfterDownload",
                Some("hashAfterDownloadDesc"),
                ctx.daemon_switch("hash_after_download"),
            ))
            .row(ctx.item(
                "hashAlgorithm",
                Some("hashAlgorithmDesc"),
                ctx.daemon_dropdown("hash_algorithm", hash_algorithm_options()),
            )),
        SettingsSection::new()
            .title(ctx.t("settingsGroupTaskRecords"))
            .row(ctx.item(
                "fileMissingAction",
                Some("fileMissingActionDesc"),
                ctx.daemon_enum_dropdown("file_missing_action", "fileMissing"),
            ))
            .row(ctx.item(
                "completedRecordRetention",
                Some("completedRecordRetentionDesc"),
                retention::control(ctx),
            ))
            .row(ctx.item(
                "idleFileScan",
                Some("idleFileScanDesc"),
                ctx.daemon_switch("idle_file_scan"),
            )),
    ]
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

fn default_queue_control(ctx: &SectionContext, cx: &mut App) -> Control {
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

/// 「最大连接数」行下方的风险提示：值 > [`HIGH_SEGMENTS_WARN_ABOVE`] 时展开，
/// > [`SEVERE_SEGMENTS_WARN_ABOVE`] 升级为危险档；每帧读取 store，输入即时联动。
fn threads_risk_footer(
    ctx: &SectionContext,
) -> impl Fn(bool, &SharedString, &mut Window, &mut App) -> RevealCallout + 'static {
    let store = ctx.store();
    let translator = ctx.translator.clone();
    move |_, key, _, cx| {
        let segments = store.read(cx).daemon_i64("default_segments");
        threads_risk_callout(
            SharedString::from(format!("{key}-risk")),
            segments,
            &translator,
        )
    }
}

fn threads_risk_callout(id: SharedString, segments: i64, translator: &Translator) -> RevealCallout {
    let severe = segments > i64::from(SEVERE_SEGMENTS_WARN_ABOVE);
    let (tone, title_key, desc_key) = if severe {
        (
            CalloutTone::Danger,
            "threadsRiskSevereTitle",
            "threadsRiskSevereDesc",
        )
    } else {
        (CalloutTone::Warning, "threadsRiskTitle", "threadsRiskDesc")
    };
    let count = segments.to_string();
    let limit = HIGH_SEGMENTS_WARN_ABOVE.to_string();
    RevealCallout::new(
        id,
        segments > i64::from(HIGH_SEGMENTS_WARN_ABOVE),
        tone,
        translator.text(title_key).to_owned(),
        translator.text_with(desc_key, &[("count", &count), ("limit", &limit)]),
    )
}

fn connection_section(ctx: &SectionContext, cx: &mut App) -> SettingsSection {
    let store = ctx.store.read(cx);
    let auto_segments = store.daemon_i64("default_segments") == 0;
    let cdn_multi = store.daemon_bool("cdn_multi_enabled");
    let mut section = SettingsSection::new()
        .title(ctx.t("settingsGroupConnection"))
        .row(
            ctx.item(
                "defaultThreads",
                Some("defaultThreadsDesc"),
                auto_quantity::control(ctx, "default_segments", "default_segments_custom", 16),
            )
            .footer(threads_risk_footer(ctx)),
        );
    if auto_segments {
        section = section.row(ctx.item(
            "autoMaxConnections",
            Some("autoMaxConnectionsDesc"),
            ctx.daemon_number("auto_max_connections"),
        ));
    }
    section = section.row(ctx.item(
        "cdnCrowdEnabled",
        Some("cdnCrowdEnabledDesc"),
        ctx.daemon_switch("cdn_crowd_enabled"),
    ));
    section = section.row(ctx.item(
        "cdnMultiEnabled",
        Some("cdnMultiEnabledDesc"),
        ctx.daemon_switch("cdn_multi_enabled"),
    ));
    if cdn_multi {
        section = section.row(ctx.item(
            "cdnMaxNodes",
            Some("cdnMaxNodesDesc"),
            auto_quantity::control(ctx, "cdn_max_nodes", "cdn_max_nodes_custom", 2),
        ));
    }
    section = section.row(
        ctx.item(
            "multiNicEnabled",
            Some("multiNicEnabledDesc"),
            ctx.daemon_switch("multi_nic_enabled"),
        )
        .explain(Explain {
            hint: ctx.t("multiNicHelpHint"),
            title: ctx.t("multiNicHelpTitle"),
            body: ctx.t("multiNicHelp"),
            close: ctx.t("close"),
        }),
    );
    section
        .row(ctx.item(
            "connPolicyCache",
            Some("connPolicyCacheDesc"),
            conn_policy_control(ctx),
        ))
        .row(ctx.item(
            "maxConcurrent",
            Some("maxConcurrentDesc"),
            ctx.daemon_number("max_concurrent_tasks"),
        ))
        .row(ctx.item(
            "speedLimit",
            Some("speedLimitDesc"),
            rate_limit::control(ctx, "speed_limit_bytes", "speed_limit_unit"),
        ))
        .row(ctx.item(
            "uploadLimit",
            Some("uploadLimitDesc"),
            rate_limit::control(ctx, "upload_limit_bytes", "upload_limit_unit"),
        ))
}

/// 游戏模式（高负载自动限速）：全部为设备本地偏好，不参与云同步。
fn game_mode_section(ctx: &SectionContext) -> SettingsSection {
    SettingsSection::new()
        .title(ctx.t("settingsGroupGameMode"))
        .row(ctx.item(
            "gameModeAutoEnabled",
            Some("gameModeAutoEnabledDesc"),
            ctx.pref_switch("desktop.game_mode.enabled", false),
        ))
        .row(ctx.item(
            "gameModeCpuThreshold",
            Some("gameModeCpuThresholdDesc"),
            pref_percent_control(ctx, "desktop.game_mode.cpu_threshold", 20, 95, 70),
        ))
        .row(ctx.item(
            "gameModeMemoryThreshold",
            Some("gameModeMemoryThresholdDesc"),
            pref_percent_control(ctx, "desktop.game_mode.memory_threshold", 0, 95, 0),
        ))
        .row(ctx.item(
            "gameModeDownloadLimit",
            Some("gameModeDownloadLimitDesc"),
            rate_limit::pref_control(
                ctx,
                "desktop.game_mode.download_limit_bytes",
                "game_mode_download_limit_unit",
                2 * 1024 * 1024,
            ),
        ))
        .row(ctx.item(
            "gameModeUploadLimit",
            Some("gameModeUploadLimitDesc"),
            rate_limit::pref_control(
                ctx,
                "desktop.game_mode.upload_limit_bytes",
                "game_mode_upload_limit_unit",
                256 * 1024,
            ),
        ))
}

/// 百分比整数本地偏好输入（如 CPU / 内存触发阈值）。
fn pref_percent_control(
    ctx: &SectionContext,
    key: &'static str,
    min: u8,
    max: u8,
    default: u8,
) -> Control {
    let get = ctx.store();
    let set = ctx.store();
    Control::number(
        f64::from(min),
        f64::from(max),
        5.0,
        move |cx: &App| {
            let raw = get
                .read(cx)
                .pref(key)
                .and_then(serde_json::Value::as_u64)
                .and_then(|v| u8::try_from(v).ok())
                .unwrap_or(default);
            f64::from(raw.clamp(min, max))
        },
        move |value, cx: &mut App| {
            let rounded = (value.round().clamp(f64::from(min), f64::from(max))) as u8;
            // 内存阈值允许 0（关闭）或 50..=95；输入 1..50 时自动提升到 50，与 agent 侧规则一致。
            let normalized = if min == 0 && rounded > 0 && rounded < 50 {
                50
            } else {
                rounded
            };
            set.update(cx, |store, cx| {
                store.set_pref(key, serde_json::json!(normalized), cx);
            });
        },
    )
}

fn conn_policy_control(ctx: &SectionContext) -> Control {
    let store = ctx.store();
    let clear = ctx.t("connPolicyCacheClear");
    let empty = ctx.t("connPolicyCacheEmpty");
    Control::custom(move |_disabled, _key, _window, cx: &mut App| {
        let tokens = active_theme(cx).tokens();
        let count = store
            .read(cx)
            .conn_policy()
            .map_or(0, |summary| summary.domain_count);
        let busy = store.read(cx).is_busy("connPolicy");
        let clearing = store.read(cx).is_busy_tagged("connPolicy", "clear");
        let clear_store = store.clone();
        h_flex()
            .gap(tokens.spacing.sm)
            .items_center()
            .child(
                meta_text(cx)
                    .font_features(tabular_numbers())
                    .child(if count == 0 {
                        empty.clone()
                    } else {
                        SharedString::from(count.to_string())
                    }),
            )
            .child(
                loading_button(
                    "download-clear-conn-policy",
                    clear.clone(),
                    ButtonVariant::Secondary,
                    clearing,
                    cx,
                )
                .disabled(busy || count == 0)
                .on_click(move |_, _, cx| {
                    clear_store.update(cx, |store, cx| {
                        store.clear_conn_policy(cx);
                        store.tag_busy("connPolicy", "clear");
                    });
                }),
            )
    })
}

fn retry_section(ctx: &SectionContext) -> SettingsSection {
    SettingsSection::new()
        .title(ctx.t("settingsGroupRetry"))
        .row(ctx.item(
            "autoRetryCount",
            Some("autoRetryCountDesc"),
            ctx.daemon_number("max_auto_retries"),
        ))
        .row(ctx.item(
            "autoRetryDelay",
            Some("autoRetryDelayDesc"),
            ctx.daemon_number("auto_retry_delay_secs"),
        ))
        .row(ctx.item(
            "autoResumeOnStart",
            Some("autoResumeOnStartDesc"),
            ctx.daemon_switch("auto_resume_on_start"),
        ))
}

fn advanced_section(ctx: &SectionContext, cx: &App) -> SettingsSection {
    let section = SettingsSection::new()
        .title(ctx.t("settingsGroupAdvanced"))
        .row(user_agent::row(ctx));
    match site_user_agent_rules::row(ctx, cx) {
        Some(rules) => section.row(rules),
        None => section,
    }
    .row(
        ctx.item(
            "revealFileCmdLabel",
            Some("revealFileCmdShortDesc"),
            ctx.pref_input("reveal_file_cmd", ""),
        )
        .help(ctx.t("revealFileCmdDesc")),
    )
    .row(aria2_options::row(ctx))
}
