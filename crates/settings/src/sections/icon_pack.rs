//! 外观 → 文件图标：图标包卡片（预览几种常见文件的图标）。只写偏好
//! `appearance.file_icon_pack`，生效由 app 的偏好投影（`apply_icon_pack_preference`）完成。

use fluxdown_protocol::FILE_ICON_PACK_KEY;
use fluxdown_ui_components::FluxIcon;
use fluxdown_ui_icon_pack::{
    BUILTIN_PACK_IDS, DEFAULT_PACK, FileIconChoice, FileKind, IconPackState, SYSTEM_PACK_ID,
    active_icon_packs, pack_icon,
};
use fluxdown_ui_theme::active_theme;
use gpui::{
    AnyElement, App, IntoElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use gpui_component::{Icon, h_flex};

use super::SectionContext;
use crate::ui::{Control, SettingsRow, choice_card, choice_mark};

const CARD_WIDTH: f32 = 120.;
const PREVIEW_ICON: f32 = 20.;
/// 预览用的样例文件：覆盖视频、压缩包、文档、程序四种最常见的下载。
const PREVIEW_FILES: [&str; 4] = ["video.mp4", "archive.zip", "report.pdf", "setup.exe"];

pub(crate) fn item(ctx: &SectionContext) -> SettingsRow {
    ctx.setting("FileIconPack", field(ctx))
        .vertical()
        .keywords([ctx.t("searchKeywordsFileIconPack")])
}

/// 当前生效的图标包名称。
pub(super) fn current_label(ctx: &SectionContext, cx: &App) -> SharedString {
    let packs = active_icon_packs(cx);
    let id = packs.selection().trim_start_matches("builtin:");
    let known = BUILTIN_PACK_IDS.contains(&id);
    ctx.t(label_key(if known {
        id
    } else {
        DEFAULT_PACK.trim_start_matches("builtin:")
    }))
}

fn label_key(id: &str) -> &'static str {
    match id {
        SYSTEM_PACK_ID => "fileIconPackSystem",
        "zerx-color" => "fileIconPackZerx",
        "lucide" => "fileIconPackLucide",
        "material" => "fileIconPackMaterial",
        "thunder" => "fileIconPackThunder",
        _ => "fileIconPackCatppuccin",
    }
}

fn field(ctx: &SectionContext) -> Control {
    let store = ctx.store();
    let cards: Vec<(SharedString, SharedString, IconPackState)> = BUILTIN_PACK_IDS
        .into_iter()
        .map(|id| {
            let selection = format!("builtin:{id}");
            let state = IconPackState::new(&selection);
            (SharedString::from(selection), ctx.t(label_key(id)), state)
        })
        .collect();
    Control::custom(
        move |disabled: bool, _key: &SharedString, window: &mut Window, cx: &mut App| {
            let current = active_icon_packs(cx).selection().to_owned();
            let current = if cards.iter().any(|(selection, _, _)| *selection == current) {
                current
            } else {
                DEFAULT_PACK.to_owned()
            };
            let mut row = h_flex()
                .w_full()
                .flex_wrap()
                .gap(active_theme(cx).tokens().spacing.sm);
            for (selection, label, state) in &cards {
                let selected = *selection == current;
                let preview = preview_icons(selection, state, window, cx);
                let store = store.clone();
                let value = selection.clone();
                row = row.child(card(
                    CardView {
                        id: SharedString::from(format!("icon-pack-card-{selection}")),
                        label: label.clone(),
                        preview,
                        selected,
                    },
                    disabled,
                    move |cx| {
                        store.update(cx, |store, cx| {
                            store.set_pref_str(FILE_ICON_PACK_KEY, value.to_string(), cx);
                        });
                    },
                    window,
                    cx,
                ));
            }
            row.into_any_element()
        },
    )
}

fn preview_icons(
    selection: &str,
    state: &IconPackState,
    window: &mut Window,
    cx: &mut App,
) -> Vec<AnyElement> {
    let theme = active_theme(cx);
    let dark = theme.mode().is_dark();
    let color = theme.tokens().colors.muted_foreground;
    let edge = theme.text_extent(PREVIEW_ICON);
    if selection.strip_prefix("builtin:") == Some(SYSTEM_PACK_ID) {
        // 系统图标随文件管理器与平台变化，没有固定样例：用一个硬盘图标示意。
        return vec![
            Icon::new(FluxIcon::HardDrive)
                .size(edge)
                .text_color(color)
                .into_any_element(),
        ];
    }
    PREVIEW_FILES
        .iter()
        .filter_map(|name| match state.resolve(name, FileKind::of_name(name))? {
            FileIconChoice::Pack(icon) | FileIconChoice::System { fallback: icon } => {
                Some(pack_icon(&icon, dark, edge, color, window, cx))
            }
        })
        .collect()
}

struct CardView {
    id: SharedString,
    label: SharedString,
    preview: Vec<AnyElement>,
    selected: bool,
}

fn card(
    view: CardView,
    disabled: bool,
    on_select: impl Fn(&mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let CardView {
        id,
        label,
        preview,
        selected,
    } = view;
    let width = active_theme(cx).text_extent(CARD_WIDTH);
    let mark = choice_mark(&id, selected, window, cx);
    let frame = choice_card(id, selected, disabled, width, window, cx);
    let theme = active_theme(cx);
    let tokens = theme.tokens();
    let colors = tokens.colors;
    frame
        .flex()
        .flex_col()
        .gap(tokens.spacing.xs)
        .when(!disabled, |this| {
            this.on_click(move |_, _, cx| on_select(cx))
        })
        .child(
            h_flex()
                .w_full()
                .h(theme.text_extent(PREVIEW_ICON * 2.))
                .justify_center()
                .items_center()
                .gap(tokens.spacing.xs)
                .rounded(tokens.radius.md)
                .bg(colors.background)
                .children(preview),
        )
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .gap(tokens.spacing.xs)
                .text_size(tokens.typography.xs.size)
                .line_height(tokens.typography.xs.line_height)
                .text_color(colors.foreground)
                .child(div().min_w_0().truncate().child(label))
                .child(mark),
        )
        .into_any_element()
}
