//! 取回 / 详情对话框（同一组件两种模式）：文件清单、勾选、保存目录、确认取回。
//!
//! BT 任务可能有上千个文件：清单用 `uniform_list` 虚拟化，限高可滚动。取回结果（提示、徽标刷新）
//! 交给页面处理，与对话框是否还开着无关；请求整体失败或一个文件也没建出来时留在对话框里显示原因。

use std::{collections::HashSet, ops::Range, sync::Arc};

use fluxdown_ui_components::{
    BusyExt as _, ButtonVariant, CheckState, ControlExt as _, FluxIcon, button, check_mark,
    dialog_title, field_error, field_label, tabular_numbers, tooltip_view,
};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_icon_pack::{FileKind, name_file_icon};
use fluxdown_ui_theme::active_theme;
use gpui::{
    AnyElement, AppContext as _, ClickEvent, Context, Entity, FontWeight, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement, PathPromptOptions, Render, SharedString,
    StatefulInteractiveElement as _, Styled, UniformListScrollHandle, WeakEntity, Window, div,
    prelude::FluentBuilder as _, uniform_list,
};
use gpui_component::{
    Disableable as _, Icon, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    scroll::ScrollableElement as _,
    v_flex,
};

use crate::{
    OfflinePort,
    model::{
        fetch::{self, FileRow, FileState},
        format::size_text,
        tree::{FileTree, Item, Tri},
    },
    strings,
    view::OfflineView,
};

/// 清单区最多同时可见的行数（超出滚动）。
const MAX_VISIBLE_ROWS: usize = 8;
/// 对话框宽度（随文字缩放）。
const DIALOG_WIDTH: f32 = 640.;
/// 树每深一层的缩进与折叠箭头、文件格式图标的边长（随文字缩放）。
const INDENT: f32 = 16.;
const CHEVRON_BOX: f32 = 16.;
const FILE_ICON: f32 = 18.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FilesMode {
    /// 勾选并取回。
    Fetch,
    /// 只读文件清单。
    Details,
}

pub(crate) struct Init {
    pub(crate) view: WeakEntity<OfflineView>,
    pub(crate) account_epoch: u64,
    pub(crate) translator: Entity<Translator>,
    pub(crate) port: Arc<dyn OfflinePort>,
    pub(crate) task_id: String,
    /// 任务展示名（已清理）。
    pub(crate) title: String,
    pub(crate) rows: Vec<FileRow>,
    pub(crate) mode: FilesMode,
    pub(crate) track_pair: bool,
}

pub(crate) fn open(init: Init, window: &mut Window, cx: &mut gpui::App) {
    let translator = init.translator.clone();
    let title = SharedString::from(
        translator
            .read(cx)
            .text(match init.mode {
                FilesMode::Fetch => strings::FETCH_TITLE,
                FilesMode::Details => strings::DETAILS_TITLE,
            })
            .to_owned(),
    );
    let dialog = cx.new(|cx| FetchDialog::new(init, cx));
    window.open_dialog(cx, move |dialog_frame, _, cx| {
        let dialog = dialog.clone();
        dialog_frame
            .title(dialog_title(title.clone(), cx))
            .w(active_theme(cx).text_extent(DIALOG_WIDTH))
            .content(move |content, _, _| content.min_h_0().child(dialog.clone()))
    });
}

struct FetchDialog {
    view: WeakEntity<OfflineView>,
    account_epoch: u64,
    translator: Entity<Translator>,
    port: Arc<dyn OfflinePort>,
    task_id: String,
    title: SharedString,
    rows: Vec<FileRow>,
    tree: FileTree,
    /// 折叠的文件夹（`tree` 的目录下标）。
    collapsed: HashSet<usize>,
    /// 折叠后的可见行（`tree.visible(&collapsed)` 的缓存，折叠状态变化时重算）。
    items: Vec<Item>,
    mode: FilesMode,
    /// 视频 + 音频分轨任务：取回后合成一个文件。
    track_pair: bool,
    selected: HashSet<u32>,
    /// `None` = 默认下载目录。
    save_dir: Option<String>,
    picking_dir: bool,
    busy: bool,
    error: Option<SharedString>,
    total_bytes: u64,
    scroll: UniformListScrollHandle,
}

impl FetchDialog {
    fn new(init: Init, cx: &mut Context<Self>) -> Self {
        cx.observe(&init.translator, |_, _, cx| cx.notify())
            .detach();
        let selected = match init.mode {
            FilesMode::Fetch => fetch::default_selection(&init.rows),
            FilesMode::Details => HashSet::new(),
        };
        let tree = FileTree::build(&init.rows);
        let collapsed = tree.default_collapsed();
        let items = tree.visible(&collapsed);
        Self {
            view: init.view,
            account_epoch: init.account_epoch,
            translator: init.translator,
            port: init.port,
            task_id: init.task_id,
            title: SharedString::from(init.title),
            total_bytes: fetch::total_bytes(&init.rows),
            rows: init.rows,
            tree,
            collapsed,
            items,
            mode: init.mode,
            track_pair: init.track_pair,
            selected,
            save_dir: None,
            picking_dir: false,
            busy: false,
            error: None,
            scroll: UniformListScrollHandle::new(),
        }
    }

    fn t(&self, key: &str, cx: &gpui::App) -> SharedString {
        SharedString::from(self.translator.read(cx).text(key).to_owned())
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        self.selected = fetch::select_all(&self.rows);
        cx.notify();
    }

    fn select_none(&mut self, cx: &mut Context<Self>) {
        self.selected.clear();
        cx.notify();
    }

    fn toggle(&mut self, idx: u32, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if !self.selected.remove(&idx) {
            self.selected.insert(idx);
        }
        cx.notify();
    }

    /// 勾选 / 取消整棵子树。
    fn toggle_dir(&mut self, dir: usize, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.tree.toggle_dir(dir, &self.rows, &mut self.selected);
        cx.notify();
    }

    /// 折叠 / 展开文件夹。
    fn toggle_collapse(&mut self, dir: usize, cx: &mut Context<Self>) {
        if !self.collapsed.remove(&dir) {
            self.collapsed.insert(dir);
        }
        self.items = self.tree.visible(&self.collapsed);
        cx.notify();
    }

    fn pick_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picking_dir || self.busy {
            return;
        }
        self.picking_dir = true;
        cx.notify();
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let picked = match receiver.await {
                Ok(Ok(Some(paths))) => paths.first().map(|path| path.display().to_string()),
                Ok(Ok(None)) => None,
                Ok(Err(error)) => {
                    log::warn!("offline save folder picker failed: {error:#}");
                    None
                }
                Err(_) => {
                    log::debug!("offline save folder picker closed without a result");
                    None
                }
            };
            let Ok(()) = this.update(cx, |this, cx| {
                this.picking_dir = false;
                if picked.is_some() {
                    this.save_dir = picked;
                }
                cx.notify();
            }) else {
                // 对话框已关闭，停止回写。
                return;
            };
        })
        .detach();
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy
            || !self.view.upgrade().is_some_and(|view| {
                let view = view.read(cx);
                view.can_request() && view.account_epoch == self.account_epoch
            })
        {
            return;
        }
        let params = fetch::fetch_params(
            &self.task_id,
            &self.rows,
            &self.selected,
            self.save_dir.as_deref(),
        );
        if params.files.is_empty() {
            return;
        }
        self.busy = true;
        self.error = None;
        let future = self.port.fetch(params);
        let view = self.view.clone();
        let task_id = self.task_id.clone();
        let epoch = self.account_epoch;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = future.await;
            // 先交给页面处理（提示、徽标刷新），与对话框是否还开着无关。
            let outcome = view.update(cx, |view, cx| {
                (view.account_epoch == epoch).then(|| view.finish_fetch(&task_id, result, cx))
            });
            let Ok(()) = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match outcome {
                    Ok(Some(Ok(()))) => window.close_dialog(cx),
                    Ok(Some(Err(key))) => this.error = Some(this.t(key, cx)),
                    Ok(None) | Err(_) => return,
                }
                cx.notify();
            }) else {
                // 对话框已关闭，停止回写。
                return;
            };
        })
        .detach();
    }

    // ───────────────────────── 绘制 ─────────────────────────

    /// 勾选框(Fetch 模式):单击切换;外层吞掉左键按下,不触发整行的折叠 / 勾选。
    fn check_box(
        &self,
        id: SharedString,
        state: CheckState,
        enabled: bool,
        on_toggle: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .flex_none()
            .when(!enabled, |check| check.opacity(0.4))
            .when(enabled, |check| {
                check
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| on_toggle(this, cx)))
            })
            .child(check_mark(state, cx))
            .into_any_element()
    }

    fn render_row(&self, index: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match self.items.get(index).copied() {
            Some(Item::Dir { dir, depth }) => self.render_dir_row(index, dir, depth, cx),
            Some(Item::File { row, depth }) => self.render_file_row(index, row, depth, window, cx),
            None => div().into_any_element(),
        }
    }

    fn render_dir_row(
        &self,
        index: usize,
        dir: usize,
        depth: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let stat = self.tree.dir_stat(dir);
        let fetchable = self.mode == FilesMode::Fetch;
        let check = match self.tree.dir_check(dir, &self.rows, &self.selected) {
            Tri::On => CheckState::Checked,
            Tri::Partial => CheckState::Indeterminate,
            Tri::Off => CheckState::Unchecked,
        };
        let check_box = fetchable.then(|| {
            self.check_box(
                SharedString::from(format!("offline-dir-check-{index}")),
                check,
                stat.selectable > 0,
                move |this, cx| this.toggle_dir(dir, cx),
                cx,
            )
        });
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let ext = theme.extended().clone();
        let caption = ext.caption;
        let name = SharedString::from(self.tree.dir_name(dir).to_owned());
        let open = !self.collapsed.contains(&dir);
        let summary = SharedString::from(self.translator.read(cx).text_with(
            strings::FILES_TOTAL,
            &[
                ("total", &stat.files.to_string()),
                ("size", &size_text(stat.size)),
            ],
        ));
        let row_hover = ext.colors.row_hover;
        let indent = theme.text_extent(INDENT * depth as f32);
        let chevron = if open {
            FluxIcon::ChevronDown
        } else {
            FluxIcon::ChevronRight
        };
        h_flex()
            .id(("offline-dir", index))
            .h(theme.density().control)
            .pl(tokens.spacing.sm + indent)
            .pr(tokens.spacing.sm)
            .gap(tokens.spacing.sm)
            .items_center()
            .cursor_pointer()
            .hover(move |style| style.bg(row_hover))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_collapse(dir, cx)))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(theme.text_extent(CHEVRON_BOX))
                    .child(
                        Icon::new(chevron)
                            .size(ext.icon.sm)
                            .text_color(tokens.colors.muted_foreground),
                    ),
            )
            .children(check_box)
            .child(
                Icon::new(FluxIcon::Folder)
                    .size(ext.icon.md)
                    .text_color(ext.colors.accent_text),
            )
            .child(
                div()
                    .id(("offline-dir-name", index))
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis_middle()
                    .text_size(tokens.typography.sm.size)
                    .line_height(tokens.typography.sm.line_height)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tokens.colors.foreground)
                    .tooltip({
                        let full = name.clone();
                        move |window, cx| tooltip_view(full.clone(), window, cx)
                    })
                    .child(name),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(caption.size)
                    .line_height(caption.line_height)
                    .font_features(tabular_numbers())
                    .text_color(ext.colors.text_tertiary)
                    .child(summary),
            )
            .into_any_element()
    }

    fn render_file_row(
        &self,
        index: usize,
        row_index: usize,
        depth: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(row) = self.rows.get(row_index) else {
            return div().into_any_element();
        };
        let name = SharedString::from(self.tree.file_name(row_index).to_owned());
        let lower = name.to_lowercase();
        let icon_size = active_theme(cx).text_extent(FILE_ICON);
        let icon = name_file_icon(&lower, FileKind::of_name(&lower), icon_size, window, cx);
        let theme = active_theme(cx);
        let tokens = theme.tokens();
        let ext = theme.extended();
        let fetchable = self.mode == FilesMode::Fetch && row.selectable();
        let idx = row.idx;
        let (state_key, state_color) = match row.state {
            FileState::NotReady => (strings::FILE_NOT_READY, ext.colors.status_queued),
            FileState::Ready => (strings::FILE_READY, tokens.colors.muted_foreground),
            FileState::Fetched => (strings::FILE_FETCHED, ext.colors.status_completed),
        };
        let check = if self.selected.contains(&idx) && row.selectable() {
            CheckState::Checked
        } else {
            CheckState::Unchecked
        };
        let caption = ext.caption;
        // 与文件夹行对齐:文件夹行有折叠箭头占位。
        let indent = theme.text_extent(INDENT * depth as f32 + CHEVRON_BOX);
        let size = row.size;
        let row_hover = ext.colors.row_hover;
        let spacing_sm = tokens.spacing.sm;
        let (name_size, name_line, name_color) = (
            tokens.typography.sm.size,
            tokens.typography.sm.line_height,
            tokens.colors.foreground,
        );
        let control = theme.density().control;
        let state_width = theme.text_extent(72.);
        let tertiary = ext.colors.text_tertiary;
        let check_box = (self.mode == FilesMode::Fetch).then(|| {
            self.check_box(
                SharedString::from(format!("offline-file-check-{index}")),
                check,
                row.selectable(),
                move |this, cx| this.toggle(idx, cx),
                cx,
            )
        });
        h_flex()
            .id(("offline-file", index))
            .h(control)
            .pl(spacing_sm + indent)
            .pr(spacing_sm)
            .gap(spacing_sm)
            .items_center()
            .children(check_box)
            .child(div().flex_none().child(icon))
            .child(
                div()
                    .id(("offline-file-name", index))
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis_middle()
                    .text_size(name_size)
                    .line_height(name_line)
                    .text_color(name_color)
                    .tooltip({
                        let full = SharedString::from(row.path.clone());
                        move |window, cx| tooltip_view(full.clone(), window, cx)
                    })
                    .child(name),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(caption.size)
                    .line_height(caption.line_height)
                    .font_features(tabular_numbers())
                    .text_color(tertiary)
                    .child(size_text(size)),
            )
            .child(
                div()
                    .flex_none()
                    .min_w(state_width)
                    .text_size(caption.size)
                    .line_height(caption.line_height)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(state_color)
                    .child(self.t(state_key, cx)),
            )
            .when(fetchable, |this| {
                this.cursor_pointer()
                    .hover(move |style| style.bg(row_hover))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle(idx, cx)))
            })
            .into_any_element()
    }

    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens();
        let ext = theme.extended();
        let frame = div()
            .relative()
            .w_full()
            .rounded(tokens.radius.md)
            .border(ext.stroke.thin)
            .border_color(ext.colors.hairline)
            .overflow_hidden();
        if self.rows.is_empty() {
            return frame
                .py(tokens.spacing.lg)
                .flex()
                .justify_center()
                .text_size(tokens.typography.xs.size)
                .line_height(tokens.typography.xs.line_height)
                .text_color(ext.colors.text_tertiary)
                .child(self.t(strings::NO_FILES, cx))
                .into_any_element();
        }
        let height = theme.density().control * self.items.len().min(MAX_VISIBLE_ROWS) as f32;
        frame
            .h(height)
            .child(
                uniform_list(
                    "offline-files",
                    self.items.len(),
                    cx.processor(|this, range: Range<usize>, window, cx| {
                        range
                            .map(|index| this.render_row(index, window, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.scroll)
                .size_full(),
            )
            .vertical_scrollbar(&self.scroll)
            .into_any_element()
    }

    /// 多文件取回会建成任务组:组名 = 种子根目录名(没有公共根目录时用任务名)。
    fn group_note(&self, cx: &gpui::App) -> Option<SharedString> {
        // 分轨任务取回后合成一个文件，不是任务组。
        if self.track_pair {
            return Some(self.t(strings::TRACK_PAIR_NOTE, cx));
        }
        if self.mode != FilesMode::Fetch || fetch::summarize(&self.rows, &self.selected).count < 2 {
            return None;
        }
        let name = match self.tree.root_name() {
            Some(name) => name,
            None if !self.title.is_empty() => self.title.as_ref(),
            None => return None,
        };
        Some(SharedString::from(
            self.translator
                .read(cx)
                .text_with(strings::GROUP_NOTE, &[("name", name)]),
        ))
    }

    fn summary_text(&self, cx: &gpui::App) -> SharedString {
        let total = self.rows.len().to_string();
        match self.mode {
            FilesMode::Fetch => {
                let summary = fetch::summarize(&self.rows, &self.selected);
                SharedString::from(self.translator.read(cx).text_with(
                    strings::FILES_SELECTED,
                    &[
                        ("count", &summary.count.to_string()),
                        ("total", &total),
                        ("size", &size_text(summary.bytes)),
                    ],
                ))
            }
            FilesMode::Details => SharedString::from(self.translator.read(cx).text_with(
                strings::FILES_TOTAL,
                &[("total", &total), ("size", &size_text(self.total_bytes))],
            )),
        }
    }

    fn render_save_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens();
        let ext = theme.extended();
        let (text, color) = match &self.save_dir {
            Some(dir) => (SharedString::from(dir.clone()), tokens.colors.foreground),
            None => (self.t(strings::DEFAULT_DIR, cx), ext.colors.text_tertiary),
        };
        h_flex()
            .w_full()
            .items_center()
            .gap(tokens.spacing.sm)
            .child(field_label(self.t(strings::SAVE_TO, cx), cx).flex_none())
            .child(
                div()
                    .id("offline-save-dir")
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis_middle()
                    .text_size(tokens.typography.xs.size)
                    .line_height(tokens.typography.xs.line_height)
                    .text_color(color)
                    .tooltip({
                        let full = text.clone();
                        move |window, cx| tooltip_view(full.clone(), window, cx)
                    })
                    .child(text),
            )
            .child(
                Button::new("offline-change-dir")
                    .outline()
                    .label(self.t(strings::CHANGE_DIR, cx))
                    .control(cx)
                    .flex_none()
                    .busy(self.picking_dir)
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.pick_dir(window, cx);
                    })),
            )
            .into_any_element()
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = active_theme(cx).tokens().clone();
        let footer = h_flex()
            .w_full()
            .pt(tokens.spacing.xs)
            .gap(tokens.spacing.sm)
            .items_center()
            .justify_end();
        match self.mode {
            FilesMode::Details => footer
                .child(
                    Button::new("offline-files-close")
                        .outline()
                        .label(self.t(strings::CLOSE, cx))
                        .control(cx)
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )
                .into_any_element(),
            FilesMode::Fetch => {
                let count = fetch::summarize(&self.rows, &self.selected).count;
                footer
                    .child(
                        Button::new("offline-files-cancel")
                            .outline()
                            .label(self.t(strings::CANCEL, cx))
                            .control(cx)
                            .disabled(self.busy)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("offline-files-confirm")
                            .primary()
                            .label(self.t(strings::FETCH_CONFIRM, cx))
                            .control(cx)
                            .busy(self.busy)
                            .disabled(count == 0)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.confirm(window, cx);
                            })),
                    )
                    .into_any_element()
            }
        }
    }
}

impl Render for FetchDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let ext = theme.extended().clone();
        let caption = ext.caption;
        let toolbar = h_flex()
            .w_full()
            .items_center()
            .gap(tokens.spacing.sm)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(caption.size)
                    .line_height(caption.line_height)
                    .font_features(tabular_numbers())
                    .text_color(ext.colors.text_tertiary)
                    .child(self.summary_text(cx)),
            )
            .when(
                self.mode == FilesMode::Fetch && !self.rows.is_empty(),
                |this| {
                    this.child(
                        h_flex()
                            .flex_none()
                            .gap(tokens.spacing.xs)
                            .child(
                                button(
                                    "offline-select-all",
                                    self.t(strings::SELECT_ALL, cx),
                                    ButtonVariant::Ghost,
                                    cx,
                                )
                                .disabled(self.busy)
                                .on_click(cx.listener(
                                    |this, _: &ClickEvent, _, cx| {
                                        this.select_all(cx);
                                    },
                                )),
                            )
                            .child(
                                button(
                                    "offline-select-none",
                                    self.t(strings::SELECT_NONE, cx),
                                    ButtonVariant::Ghost,
                                    cx,
                                )
                                .disabled(self.busy)
                                .on_click(cx.listener(
                                    |this, _: &ClickEvent, _, cx| {
                                        this.select_none(cx);
                                    },
                                )),
                            ),
                    )
                },
            );
        let title = self.title.clone();
        v_flex()
            .w_full()
            .min_w_0()
            .min_h_0()
            .gap(tokens.spacing.md)
            .when(!title.is_empty(), |this| {
                this.child(
                    div()
                        .id("offline-files-title")
                        .min_w_0()
                        .truncate()
                        .text_size(tokens.typography.sm.size)
                        .line_height(tokens.typography.sm.line_height)
                        .text_color(tokens.colors.muted_foreground)
                        .tooltip({
                            let full = title.clone();
                            move |window, cx| tooltip_view(full.clone(), window, cx)
                        })
                        .child(title),
                )
            })
            .child(toolbar)
            .child(self.render_list(cx))
            .when(self.mode == FilesMode::Fetch, |this| {
                this.child(self.render_save_row(cx))
            })
            .when_some(self.group_note(cx), |this, note| {
                this.child(
                    div()
                        .id("offline-group-note")
                        .min_w_0()
                        .truncate()
                        .text_size(caption.size)
                        .line_height(caption.line_height)
                        .text_color(ext.colors.text_tertiary)
                        .tooltip({
                            let full = note.clone();
                            move |window, cx| tooltip_view(full.clone(), window, cx)
                        })
                        .child(note),
                )
            })
            .when_some(self.error.clone(), |this, error| {
                this.child(field_error(error, cx))
            })
            .child(self.render_footer(cx))
    }
}
