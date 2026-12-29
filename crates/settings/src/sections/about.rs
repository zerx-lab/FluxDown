//! 关于：版本与应用内更新、更新渠道、自动检查，以及官网 / 捐赠 / 推荐软件 / 开源许可入口。

use fluxdown_protocol::{ReleaseNoteDto, UpdateInstallKind, UpdatePhase};
use fluxdown_ui_components::{
    ButtonVariant, FluxIcon, Reveal, button, dialog_title, level_transition, loading_button,
};
use fluxdown_ui_theme::active_theme;
use gpui::{
    App, Entity, FontWeight, Image, ImageFormat, ParentElement, SharedString, Styled, Window, div,
    img, prelude::FluentBuilder as _, px, relative,
};
use gpui_component::text::TextView;
use gpui_component::{WindowExt as _, h_flex, v_flex};
use std::sync::{Arc, LazyLock};

use super::SectionContext;
use crate::store::SettingsStore;
use crate::ui::{
    Control, NavGroup, SettingsPage, SettingsRow, SettingsSection, body_text, meta_text,
};
use crate::update_view;

pub(crate) const APP_VERSION: &str = fluxdown_protocol::APP_VERSION;
const WEBSITE: &str = "https://fluxdown.com";
const DONATE: &str = "https://fluxdown.com/sponsor";
const DB_IP: &str = "https://db-ip.com";
const FLAG_ICONS: &str = "https://github.com/lipis/flag-icons";
const AUTO_CHECK_PREF: &str = "general.auto_check_update";
const CHANNEL_PREF: &str = "general.update_channel";
/// 设备本地偏好：为真时不显示「推荐软件」入口（用户在对话框里点了不再显示）。
const HIDE_RECOMMENDED_PREF: &str = "ui.hide_about_recommended";

/// 版本卡片上的应用图标，进程内只解码一次。
static LOGO: LazyLock<Arc<Image>> = LazyLock::new(|| {
    Arc::new(Image::from_bytes(
        ImageFormat::Png,
        include_bytes!("../../../../assets/logo/fluxdown_logo.png").to_vec(),
    ))
});

/// 「推荐软件」的一项。`os` 取 `std::env::consts::OS` 的值（`windows` / `macos` / `linux`），
/// 只在列出的平台显示；当前平台没有任何一项时整个入口不显示。
struct RecommendedApp {
    id: &'static str,
    name_key: &'static str,
    desc_key: &'static str,
    url: &'static str,
    logo_png: &'static [u8],
    os: &'static [&'static str],
}

const RECOMMENDED_APPS: &[RecommendedApp] = &[RecommendedApp {
    id: "guohe-view",
    name_key: "aboutGuoheViewName",
    desc_key: "aboutGuoheViewDesc",
    url: "https://pic.ghxi.com/",
    // 取自果核看图官网 logo，缩放为 PNG 内嵌。
    logo_png: include_bytes!("../../../../assets/partners/guohe_view.png"),
    os: &["windows"],
}];

/// 与 [`RECOMMENDED_APPS`] 同序的图标，进程内只解码一次。
static RECOMMENDED_LOGOS: LazyLock<Vec<Arc<Image>>> = LazyLock::new(|| {
    RECOMMENDED_APPS
        .iter()
        .map(|app| Arc::new(Image::from_bytes(ImageFormat::Png, app.logo_png.to_vec())))
        .collect()
});

/// `os` 平台上可见的推荐项下标（对应 [`RECOMMENDED_APPS`] / [`RECOMMENDED_LOGOS`]）。
fn recommended_for(os: &str) -> Vec<usize> {
    RECOMMENDED_APPS
        .iter()
        .enumerate()
        .filter(|(_, app)| app.os.contains(&os))
        .map(|(index, _)| index)
        .collect()
}
/// 更新说明正文的行高（字号倍数）：多行列表项与中文长句比控件文字需要更宽松的行距。
const RELEASE_NOTES_LINE_HEIGHT: f32 = 1.6;

pub(crate) fn page(ctx: &SectionContext, cx: &mut App) -> SettingsPage {
    ctx.page("about", NavGroup::System, "About", FluxIcon::Info)
        .sections([
            SettingsSection::new().row(version_row(ctx)),
            updates_section(ctx, cx),
            links_section(ctx, cx),
        ])
}

/// 版本卡片：图标、版本与更新状态，右侧操作按钮；下方是手动升级说明与下载进度。
fn version_row(ctx: &SectionContext) -> SettingsRow {
    let store = ctx.store();
    let translator = ctx.translator.clone();
    let open_update_prompt = ctx.open_update_prompt.clone();
    let mut row = SettingsRow::custom(move |disabled, key, window: &mut Window, cx: &mut App| {
        let (status, busy_checking, installing, cancelling) = {
            let store = store.read(cx);
            (
                store.update_status().clone(),
                store.is_busy("update"),
                store.is_busy("updateInstall"),
                store.is_busy("updateCancel"),
            )
        };
        // 后台自动检查也让按钮转圈；「检查中」状态文字由按钮 loading 承担，不再单独显示。
        let checking = busy_checking || status.phase == UpdatePhase::Checking;
        let version = match update_view::status_line(&status)
            .filter(|_| status.phase != UpdatePhase::Checking)
        {
            Some(line) => format!("v{APP_VERSION} · {}", line.text(&translator)),
            None => format!("v{APP_VERSION}"),
        };
        // 计费网络暂停只出现在可一键更新的版本上，与手动升级说明不会同时出现，共用一行。
        let note = update_view::paused_line(&status)
            .or_else(|| update_view::manual_line(&status))
            .map(|line| SharedString::from(line.text(&translator)));
        let manual_url = update_view::manual_url(&status).map(str::to_owned);
        let downloading = status.phase == UpdatePhase::Downloading;
        let note_level = level_transition(
            SharedString::from(format!("{key}-note")),
            if note.is_some() { 1. } else { 0. },
            window,
            cx,
        );
        let bar_level = level_transition(
            SharedString::from(format!("{key}-bar")),
            if downloading { 1. } else { 0. },
            window,
            cx,
        );
        let filled = level_transition(
            SharedString::from(format!("{key}-filled")),
            f32::from(update_view::download_percent(&status)) / 100.,
            window,
            cx,
        );
        let theme = active_theme(cx);
        let tokens = theme.tokens();

        let copy_store = store.clone();
        let copy_translator = translator.clone();
        let mut buttons = h_flex()
            .flex_wrap()
            .justify_end()
            .gap(tokens.spacing.sm)
            .items_center()
            .child(
                button(
                    "about-copy-diagnostics",
                    SharedString::from(translator.text("copyDiagnosticInfo").to_owned()),
                    ButtonVariant::Ghost,
                    cx,
                )
                .on_click(move |_, window, cx| {
                    crate::version_button::copy_diagnostics(
                        &copy_store,
                        &copy_translator,
                        window,
                        cx,
                    );
                }),
            );
        // 更新日志在独立的更新窗口里滚动阅读，关于页只放入口，不在这里展开长列表。
        if let Some(open) = open_update_prompt
            .clone()
            .filter(|_| !status.notes.is_empty())
        {
            buttons = buttons.child(
                button(
                    "about-release-notes",
                    SharedString::from(translator.text("viewReleaseNotes").to_owned()),
                    ButtonVariant::Ghost,
                    cx,
                )
                .on_click(move |_, _, cx| open(cx)),
            );
        }
        if update_view::can_cancel(&status) {
            let cancel_store = store.clone();
            buttons = buttons.child(
                loading_button(
                    "about-update-cancel",
                    SharedString::from(translator.text("cancel").to_owned()),
                    ButtonVariant::Secondary,
                    cancelling,
                    cx,
                )
                .disabled(disabled || cancelling)
                .on_click(move |_, _, cx| {
                    cancel_store.update(cx, |store, cx| store.cancel_update(cx));
                }),
            );
        }
        if update_view::can_install(&status) {
            let install_store = store.clone();
            buttons = buttons.child(
                loading_button(
                    "about-update-install",
                    SharedString::from(translator.text("updateRestartNow").to_owned()),
                    ButtonVariant::Primary,
                    installing,
                    cx,
                )
                .disabled(disabled || installing)
                .on_click(move |_, _, cx| {
                    install_store.update(cx, |store, cx| store.install_update(cx));
                }),
            );
        }
        if let Some(url) = manual_url {
            buttons = buttons.child(
                button(
                    "about-update-open-site",
                    SharedString::from(translator.text("updateFailedOpenSite").to_owned()),
                    ButtonVariant::Primary,
                    cx,
                )
                .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
        let check_store = store.clone();
        buttons = buttons.child(
            loading_button(
                "about-check-update",
                SharedString::from(translator.text("checkUpdate").to_owned()),
                ButtonVariant::Secondary,
                checking,
                cx,
            )
            .disabled(disabled || checking)
            .on_click(move |_, _, cx| {
                check_store.update(cx, |store, cx| {
                    let channel = store.pref_str(CHANNEL_PREF, "stable");
                    store.check_update(Some(channel), cx);
                });
            }),
        );

        let bar = (bar_level > 0.).then(|| {
            div()
                .w_full()
                .pt(tokens.spacing.sm)
                .opacity(bar_level)
                .child(
                    div()
                        .w_full()
                        .h(px(4.))
                        .rounded(px(2.))
                        .bg(tokens.colors.muted)
                        .child(
                            div()
                                .h_full()
                                .w(relative(filled))
                                .rounded(px(2.))
                                .bg(tokens.colors.primary),
                        ),
                )
        });
        let note = note.filter(|_| note_level > 0.).map(|line| {
            meta_text(cx)
                .pt(tokens.spacing.sm)
                .opacity(note_level)
                .child(line)
        });
        v_flex()
            .w_full()
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .gap(tokens.spacing.md)
                    .child(img(LOGO.clone()).size(theme.text_extent(40.)).flex_none())
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(theme.text_extent(160.))
                            .gap(tokens.spacing.xxs)
                            .child(
                                body_text(cx)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("FluxDown"),
                            )
                            .child(meta_text(cx).child(SharedString::from(version))),
                    )
                    .child(buttons),
            )
            .child(Reveal::new(
                SharedString::from(format!("{key}-note-reveal")),
                note_level,
                div().w_full().children(note),
            ))
            .child(Reveal::new(
                SharedString::from(format!("{key}-bar-reveal")),
                bar_level,
                div().w_full().children(bar),
            ))
    })
    .keywords([
        ctx.t("checkUpdate"),
        ctx.t("viewReleaseNotes"),
        ctx.t("copyDiagnosticInfo"),
    ]);
    row.title = ctx.t("currentVersion");
    row
}

fn updates_section(ctx: &SectionContext, cx: &App) -> SettingsSection {
    let channels = vec![
        (SharedString::from("stable"), ctx.t("updateChannelStable")),
        (
            SharedString::from("frontier"),
            ctx.t("updateChannelFrontier"),
        ),
    ];
    let get = ctx.store();
    let set = ctx.store();
    let channel = ctx.synced(
        CHANNEL_PREF,
        Control::segmented(
            channels,
            move |cx: &App| SharedString::from(get.read(cx).pref_str(CHANNEL_PREF, "stable")),
            move |value: SharedString, cx: &mut App| {
                set.update(cx, |store, cx| {
                    store.set_pref_str(CHANNEL_PREF, value.to_string(), cx)
                });
            },
        ),
    );
    let store = ctx.store.read(cx);
    let silent_supported = matches!(
        store.update_status().install_kind,
        UpdateInstallKind::WindowsSetup
            | UpdateInstallKind::WindowsPortable
            | UpdateInstallKind::MacosApp
            | UpdateInstallKind::LinuxAppImage
            | UpdateInstallKind::LinuxPortable
    );
    let auto_check = store.pref_bool(AUTO_CHECK_PREF, true);
    ctx.section("Updates")
        .row(ctx.setting("UpdateChannel", channel))
        .row(
            ctx.setting("AutoCheckUpdate", ctx.pref_switch(AUTO_CHECK_PREF, true))
                .kids(
                    auto_check,
                    ctx.needs_on("AutoCheckUpdate"),
                    silent_supported.then(|| {
                        ctx.setting(
                            "SilentAutoUpdate",
                            ctx.pref_switch("general.silent_auto_update", false),
                        )
                    }),
                ),
        )
}

fn links_section(ctx: &SectionContext, cx: &App) -> SettingsSection {
    let open_url = |url: &'static str| {
        Control::link(ctx.t("setOpen"), move |_, cx: &mut App| cx.open_url(url))
    };
    let protocol = SharedString::from(fluxdown_protocol::PROTOCOL_VERSION.to_string());
    let hidden = ctx
        .store
        .read(cx)
        .pref(HIDE_RECOMMENDED_PREF)
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let recommended = if hidden {
        Vec::new()
    } else {
        recommended_for(std::env::consts::OS)
    };
    let mut section = SettingsSection::new()
        .row(ctx.setting("OfficialWebsite", open_url(WEBSITE)))
        .row(ctx.setting("DonateTitle", open_url(DONATE)));
    if !recommended.is_empty() {
        section = section.row(recommended_row(ctx, recommended));
    }
    section.row(open_source_row(ctx)).row(ctx.setting(
        "ProtocolVersionLabel",
        Control::custom(move |_, _, _, cx: &mut App| meta_text(cx).child(protocol.clone())),
    ))
}

/// 推荐软件对话框里一项的已翻译文案。
#[derive(Clone)]
struct RecommendedEntry {
    id: &'static str,
    url: &'static str,
    logo: Arc<Image>,
    name: SharedString,
    desc: SharedString,
}

/// `apps` 为当前平台可见项的下标，调用方保证非空。
fn recommended_row(ctx: &SectionContext, apps: Vec<usize>) -> SettingsRow {
    let entries: Vec<RecommendedEntry> = apps
        .into_iter()
        .filter_map(|index| {
            let app = RECOMMENDED_APPS.get(index)?;
            Some(RecommendedEntry {
                id: app.id,
                url: app.url,
                logo: RECOMMENDED_LOGOS.get(index)?.clone(),
                name: ctx.t(app.name_key),
                desc: ctx.t(app.desc_key),
            })
        })
        .collect();
    let names: Vec<SharedString> = entries.iter().map(|entry| entry.name.clone()).collect();
    let store = ctx.store();
    let title = ctx.t("setAboutRecommendedApps");
    let visit = ctx.t("aboutRecommendVisit");
    let hide = ctx.t("aboutRecommendHide");
    ctx.setting(
        "AboutRecommendedApps",
        Control::link(ctx.t("setView"), move |window, cx| {
            open_recommended(
                store.clone(),
                title.clone(),
                entries.clone(),
                visit.clone(),
                hide.clone(),
                window,
                cx,
            );
        }),
    )
    .keywords(names)
}

fn open_recommended(
    store: Entity<SettingsStore>,
    title: SharedString,
    entries: Vec<RecommendedEntry>,
    visit: SharedString,
    hide: SharedString,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_dialog(cx, move |dialog, _, cx| {
        let (store, entries, visit, hide) =
            (store.clone(), entries.clone(), visit.clone(), hide.clone());
        dialog
            .title(dialog_title(title.clone(), cx))
            .w(active_theme(cx).text_extent(440.))
            .content(move |content, _, cx| {
                let tokens = active_theme(cx).tokens().clone();
                let store = store.clone();
                let rows = entries.iter().map(|entry| {
                    let url = entry.url;
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap(tokens.spacing.md)
                        .child(img(entry.logo.clone()).w(px(32.)).h(px(28.)))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(body_text(cx).child(entry.name.clone()))
                                .child(meta_text(cx).child(entry.desc.clone())),
                        )
                        .child(
                            button(
                                SharedString::from(format!("about-recommend-{}", entry.id)),
                                visit.clone(),
                                ButtonVariant::Secondary,
                                cx,
                            )
                            .flex_shrink_0()
                            .on_click(move |_, _, cx| cx.open_url(url)),
                        )
                });
                let rows: Vec<_> = rows.collect();
                content.child(
                    v_flex()
                        .w_full()
                        .gap(tokens.spacing.md)
                        .children(rows)
                        .child(
                            h_flex().w_full().justify_end().child(
                                button(
                                    "about-recommend-hide",
                                    hide.clone(),
                                    ButtonVariant::Ghost,
                                    cx,
                                )
                                .on_click(move |_, window, cx| {
                                    store.update(cx, |store, cx| {
                                        store.set_pref_bool(HIDE_RECOMMENDED_PREF, true, cx)
                                    });
                                    window.close_dialog(cx);
                                }),
                            ),
                        ),
                )
            })
    });
}

/// 第三方数据 / 素材署名：对端国家来自 DB-IP lite（CC BY 4.0，要求署名并链接），旗帜为 flag-icons（MIT）。
/// 两者都是专有名词署名行，按原文显示，不走翻译。
const OPEN_SOURCE: &[(&str, &str, &str)] = &[
    ("IP Geolocation by DB-IP", "db-ip.com", DB_IP),
    ("flag-icons (MIT)", "GitHub", FLAG_ICONS),
];

fn open_source_row(ctx: &SectionContext) -> SettingsRow {
    let title = ctx.t("setMobileOpenSource");
    ctx.setting(
        "MobileOpenSource",
        Control::link(ctx.t("setView"), move |window, cx| {
            open_open_source(title.clone(), window, cx);
        }),
    )
    .keywords(OPEN_SOURCE.iter().map(|(name, _, _)| *name))
}

fn open_open_source(title: SharedString, window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, move |dialog, _, cx| {
        dialog
            .title(dialog_title(title.clone(), cx))
            .w(active_theme(cx).text_extent(440.))
            .content(move |content, _, cx| {
                let spacing = active_theme(cx).tokens().spacing;
                let rows: Vec<_> = OPEN_SOURCE
                    .iter()
                    .map(|&(name, label, url)| {
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap(spacing.md)
                            .child(body_text(cx).min_w_0().child(name))
                            .child(
                                button(
                                    SharedString::from(format!("about-link-{url}")),
                                    label,
                                    ButtonVariant::Secondary,
                                    cx,
                                )
                                .flex_shrink_0()
                                .on_click(move |_, _, cx| cx.open_url(url)),
                            )
                    })
                    .collect();
                content.child(v_flex().w_full().gap(spacing.sm).children(rows))
            })
    });
}

/// 更新说明列表（最多 10 个版本，按界面语言取对应段落）；由独立的更新窗口展示。
/// 每个版本的标题统一为「v版本 + 发布日期」，正文开头与之重复的版本标题会被去掉。
pub(crate) fn release_notes(notes: Vec<ReleaseNoteDto>, locale: &str, cx: &App) -> gpui::Div {
    let theme = active_theme(cx);
    let tokens = theme.tokens().clone();
    let extended = theme.extended().clone();
    v_flex()
        .w_full()
        .gap(tokens.spacing.lg)
        .children(notes.into_iter().take(10).enumerate().map(|(index, note)| {
            let body =
                strip_version_heading(localized_release_body(&note.body, locale), &note.version)
                    .to_owned();
            let date =
                release_date(&note.published_at).map(|date| SharedString::from(date.to_owned()));
            let markdown = (!body.is_empty()).then(|| {
                div()
                    .w_full()
                    .text_size(tokens.typography.sm.size)
                    .line_height(relative(RELEASE_NOTES_LINE_HEIGHT))
                    .text_color(tokens.colors.foreground)
                    .child(
                        TextView::markdown(
                            SharedString::from(format!("release-notes-{}", note.version)),
                            body,
                        )
                        .selectable(true)
                        .w_full(),
                    )
            });
            v_flex()
                .w_full()
                .gap(tokens.spacing.sm)
                .when(index > 0, |this| {
                    this.pt(tokens.spacing.lg)
                        .border_t(extended.stroke.thin)
                        .border_color(extended.colors.hairline)
                })
                .child(
                    h_flex()
                        .gap(tokens.spacing.sm)
                        .items_center()
                        .child(
                            body_text(cx)
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(SharedString::from(format!("v{}", note.version))),
                        )
                        .children(date.map(|date| meta_text(cx).child(date))),
                )
                .children(markdown)
        }))
}

/// 发布时间（ISO 8601）的日期部分 `YYYY-MM-DD`；不是该格式时为 `None`，标题只显示版本。
fn release_date(published_at: &str) -> Option<&str> {
    let published_at = published_at.trim();
    let date = published_at.get(..10)?;
    let rest = published_at.get(10..)?;
    let digits = date.bytes().enumerate().all(|(index, byte)| match index {
        4 | 7 => byte == b'-',
        _ => byte.is_ascii_digit(),
    });
    (digits && (rest.is_empty() || rest.starts_with(['T', 't', ' ']))).then_some(date)
}

/// 去掉正文开头与标题重复的版本标题（`## 0.5.7 - 2026-10-15`、`## [0.5.6] - …`、
/// `## v0.4.8 - …`）。只认首个非空行、且标题文字以该版本号开头（其后不是版本号字符）；
/// 其它开头（如 `## 问题修复`、别的版本）原样保留。
fn strip_version_heading<'a>(body: &'a str, version: &str) -> &'a str {
    let body = body.trim_start();
    let version = version.trim().trim_start_matches(['v', 'V']);
    let (first, rest) = body.split_once('\n').unwrap_or((body, ""));
    let Some(title) = atx_heading_text(first.trim_end()) else {
        return body;
    };
    let title = title.trim_start_matches('[').trim_start_matches(['v', 'V']);
    match title.strip_prefix(version) {
        Some(after)
            if !version.is_empty()
                && after.chars().next().is_none_or(|next| {
                    !(next.is_alphanumeric() || matches!(next, '.' | '-' | '+' | '_'))
                }) =>
        {
            rest.trim_start()
        }
        _ => body,
    }
}

/// ATX 标题（1–6 个 `#` 后接空白或行尾）的标题文字。
fn atx_heading_text(line: &str) -> Option<&str> {
    let text = line.trim_start_matches('#');
    let level = line.len() - text.len();
    ((1..=6).contains(&level) && (text.is_empty() || text.starts_with([' ', '\t'])))
        .then(|| text.trim())
}

fn localized_release_body<'a>(body: &'a str, locale: &str) -> &'a str {
    let language = locale
        .trim()
        .split(['-', '_', '.', '@'])
        .next()
        .unwrap_or("en");
    let chinese = language.eq_ignore_ascii_case("zh");
    let mut sections = [None, None];
    let mut previous = None;
    let mut cursor = 0;
    while let Some(offset) = body[cursor..].find("<!--") {
        let start = cursor + offset;
        let content_start = start + "<!--".len();
        let Some(offset) = body[content_start..].find("-->") else {
            break;
        };
        let content_end = content_start + offset;
        cursor = content_end + "-->".len();
        let index = match body[content_start..content_end].trim() {
            "fluxdown:lang:zh" => 0,
            "fluxdown:lang:en" => 1,
            _ => continue,
        };
        if let Some((index, section_start)) = previous {
            sections[index] = Some(body[section_start..start].trim());
        }
        previous = Some((index, cursor));
    }
    if let Some((index, section_start)) = previous {
        sections[index] = Some(body[section_start..].trim());
    }
    sections[usize::from(!chinese)]
        .or(sections[0])
        .or(sections[1])
        .unwrap_or(body)
}

#[cfg(test)]
mod tests {
    use super::{
        RECOMMENDED_APPS, localized_release_body, recommended_for, release_date,
        strip_version_heading,
    };

    #[test]
    fn recommended_apps_follow_platform() {
        let windows: Vec<&str> = recommended_for("windows")
            .into_iter()
            .map(|index| RECOMMENDED_APPS[index].id)
            .collect();
        assert_eq!(windows, ["guohe-view"]);
        assert!(recommended_for("macos").is_empty());
        assert!(recommended_for("linux").is_empty());
    }

    #[test]
    fn release_notes_follow_ui_language() {
        let body = "前言\n<!-- fluxdown:lang:zh -->\n## 问题修复\n- 修复下载\n\
                    <!-- fluxdown:lang:en -->\n## Bug Fixes\n- Fix downloads\n";
        for locale in ["zh", "zh_CN", "zh-Hans-CN", "zh-Hant-TW", "ZH_hk"] {
            assert_eq!(
                localized_release_body(body, locale),
                "## 问题修复\n- 修复下载"
            );
        }
        for locale in ["en", "en-US", "fr_FR", "ja", ""] {
            assert_eq!(
                localized_release_body(body, locale),
                "## Bug Fixes\n- Fix downloads"
            );
        }
    }

    #[test]
    fn release_notes_handle_marker_order_and_whitespace() {
        let body = "<!--fluxdown:lang:en-->\r\nEnglish\r\n\
                    <!--\tfluxdown:lang:zh\n-->\r\n中文\r\n";
        assert_eq!(localized_release_body(body, "en"), "English");
        assert_eq!(localized_release_body(body, "zh"), "中文");
    }

    #[test]
    fn release_notes_preserve_legacy_and_use_available_translation() {
        let legacy = "## 旧版本\nUntranslated notes\n<!-- unrelated -->";
        assert_eq!(localized_release_body(legacy, "zh"), legacy);
        assert_eq!(localized_release_body(legacy, "en"), legacy);
        let chinese = "<!-- fluxdown:lang:zh -->\n中文";
        assert_eq!(localized_release_body(chinese, "en"), "中文");
        let english = "<!-- fluxdown:lang:en -->\nEnglish";
        assert_eq!(localized_release_body(english, "zh"), "English");
    }

    #[test]
    fn release_notes_drop_the_heading_that_repeats_the_version() {
        let body = "## 0.5.7 - 2026-10-15\n\n### 🚀 新功能\n- 批量导入";
        assert_eq!(
            strip_version_heading(body, "0.5.7"),
            "### 🚀 新功能\n- 批量导入"
        );
        // 已发布说明里出现过的标题写法都按同一版本识别。
        for heading in [
            "## [0.5.6] - 2026-10-12",
            "## v0.5.6 - 2026-10-12",
            "# 0.5.6",
        ] {
            let body = format!("{heading}\r\n\r\n- fix\r\n");
            assert_eq!(
                strip_version_heading(&body, "0.5.6"),
                "- fix\r\n",
                "{heading}"
            );
            assert_eq!(
                strip_version_heading(&body, "v0.5.6"),
                "- fix\r\n",
                "{heading}"
            );
        }
        assert_eq!(strip_version_heading("\n  ## 0.5.7\n", "0.5.7"), "");
    }

    #[test]
    fn release_notes_keep_headings_of_other_versions_and_sections() {
        for (body, version) in [
            ("## 0.5.10 - 2026-11-01\n- a", "0.5.1"),
            ("## 0.5.7-rc.1 - 2026-10-14\n- a", "0.5.7"),
            ("## 问题修复\n- a", "0.5.7"),
            ("##0.5.7\n- a", "0.5.7"),
            ("####### 0.5.7\n- a", "0.5.7"),
            ("- 0.5.7 修复\n## 0.5.7", "0.5.7"),
            ("## 0.5.7\n- a", ""),
        ] {
            assert_eq!(
                strip_version_heading(body, version),
                body,
                "{body:?} / {version}"
            );
        }
    }

    #[test]
    fn release_dates_take_the_calendar_day_of_iso_timestamps() {
        assert_eq!(release_date("2026-10-15T06:14:16Z"), Some("2026-10-15"));
        assert_eq!(release_date(" 2026-10-15 "), Some("2026-10-15"));
        assert_eq!(release_date("2026-10-15 06:14:16"), Some("2026-10-15"));
        for invalid in [
            "",
            "2026-10",
            "2026/10/15T00:00:00Z",
            "2026-10-150",
            "十月十五日之后",
        ] {
            assert_eq!(release_date(invalid), None, "{invalid}");
        }
    }
}
