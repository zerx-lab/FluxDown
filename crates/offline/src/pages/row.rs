//! 任务的展示数据(列表与网格共用)与列表行:图标、名称 + 次行信息、体积、状态 / 进度、速度、
//! 剩余时间、保留期限、操作。

use std::time::Duration;

use fluxdown_protocol::{OfflinePhase, OfflineTaskDto};
use fluxdown_ui_components::{
    BusyExt as _, ControlExt as _, FluxIcon, IconControlExt as _, tabular_numbers, tooltip_view,
};
use fluxdown_ui_icon_pack::{FileKind, name_file_icon};
use fluxdown_ui_theme::active_theme;
use gpui::{
    Anchor, Animation, AnimationExt as _, AnyElement, ClickEvent, Context, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement as _, Styled, Window, div, prelude::FluentBuilder as _,
    pulsating_between, px, relative,
};
use gpui_component::{
    Disableable as _, Icon,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};

use crate::{
    dialogs::fetch::FilesMode,
    model::{
        errors::{RetryStage, TaskFailure, retry_attempt, retry_key, retry_stage, task_failure},
        format::{
            SizeText, Span, Unit, average_speed_text, elapsed_secs, fraction, percent, retention,
            retry_remaining, short_datetime, size_label, size_text, speed_text,
        },
        icon::{IconKind, icon_kind},
        layout::{
            ACTIONS_WIDTH, Columns, ETA_WIDTH, RETENTION_WIDTH, SIZE_WIDTH, SPEED_WIDTH,
            STATUS_WIDTH,
        },
        phase::{ProgressKind, phase_info},
        source::url_host,
        text::{sanitize, task_title},
    },
    pages::{source_icon, source_label_key, tone_color},
    strings,
    view::OfflineView,
};

/// 进度条高度。
const PROGRESS_HEIGHT: f32 = 4.;
/// 不确定进度(上传 / 归档)的呼吸周期与最低不透明度。
const INDETERMINATE_PERIOD: Duration = Duration::from_millis(1400);
const INDETERMINATE_MIN_OPACITY: f32 = 0.35;
/// 列表行图标底块边长与文件格式图标边长(随文字缩放)。
const ICON_TILE: f32 = 36.;
const FILE_ICON: f32 = 28.;
/// 状态前的小圆点直径。
const STATUS_DOT: f32 = 6.;

/// 一个任务渲染所需的全部展示文本与数值(列表行与网格卡片共用)。
pub(super) struct TaskView {
    pub id: String,
    pub title: SharedString,
    /// 全小写名称(文件格式图标按它取扩展名)。
    pub lower_name: String,
    pub icon: IconKind,
    pub tone: Hsla,
    pub status: SharedString,
    /// 「42%」;只有下载阶段且总量已知时有。
    pub percent: Option<SharedString>,
    /// 进度条填充比例;`None` 且 `indeterminate` 为假 = 不显示进度条。
    pub fraction: Option<f32>,
    pub indeterminate: bool,
    /// 体积列文本(总量 / 已知体积),没有为 `None`。
    pub size: Option<SharedString>,
    /// 「已下 / 总计」(下载阶段且总量已知)。
    pub progress_text: Option<SharedString>,
    /// 次行信息(BT 文件夹的文件数 + 体积 · 来源站点 / 来源种类 · 创建时间)。
    pub meta: SharedString,
    /// 来源图标(链接 / 磁力 / 种子)。
    pub source_icon: FluxIcon,
    /// 来源:直链的站点主机名,其余为来源种类。
    pub source: SharedString,
    /// 完成时刻(短格式)、用时与平均速度,只有已完成任务有。
    pub finished: Option<SharedString>,
    pub elapsed: Option<SharedString>,
    pub avg_speed: Option<SharedString>,
    pub speed: Option<SharedString>,
    pub eta: Option<SharedString>,
    /// 保留倒计时文本与是否紧迫。
    pub retention: Option<(SharedString, bool)>,
    /// 失败 / 重试说明（行内第二行替换来源信息显示）。
    pub failure: Option<SharedString>,
    /// `failure` 是失败后的重试说明（不是终态失败）：用警示色。
    pub failure_is_retry: bool,
    pub done: bool,
    pub has_url: bool,
    pub deleting: bool,
    pub fetching: bool,
    pub cache_hit: bool,
    pub fetched_files: u32,
    /// 视频 + 音频分轨任务。
    pub track_pair: bool,
}

impl OfflineView {
    pub(super) fn task_view(&self, task: &OfflineTaskDto, cx: &gpui::App) -> TaskView {
        let theme = active_theme(cx);
        let ext = theme.extended();
        let info = phase_info(task.phase);
        let id = task.id.clone();
        let title = {
            let title = task_title(&task.name, task.source.url.as_deref());
            if title.is_empty() {
                self.t(source_label_key(task.source.kind), cx)
            } else {
                SharedString::from(title)
            }
        };
        let live = (task.phase == OfflinePhase::Fetching)
            .then(|| self.progress.live(task, self.clock))
            .flatten();
        let done_bytes = live.map_or(task.bytes_done, |live| live.bytes_done);
        let known_total = task.bytes_total.filter(|total| *total > 0);
        let determinate = info.progress == ProgressKind::Determinate;
        let fraction_value = known_total
            .filter(|_| determinate)
            .and_then(|total| fraction(done_bytes, total));
        let percent_text = known_total
            .filter(|_| determinate)
            .and_then(|total| percent(done_bytes, total))
            .map(|value| SharedString::from(format!("{value}%")));
        let label = size_label(task, done_bytes);
        let (size, progress_text) = match label {
            SizeText::None => (None, None),
            SizeText::Only(text) => (Some(SharedString::from(text)), None),
            SizeText::Of { done, total } => {
                let progress =
                    self.with(strings::SIZE_OF, &[("done", &done), ("total", &total)], cx);
                (Some(SharedString::from(total)), Some(progress))
            }
        };
        let speed = live
            .and_then(|live| live.speed)
            .and_then(speed_text)
            .map(SharedString::from);
        let eta = live
            .and_then(|live| live.eta_secs)
            .map(|secs| self.span_text(Span::eta(secs), cx));
        let retention = matches!(task.phase, OfflinePhase::Done | OfflinePhase::Failed)
            .then(|| task.expires_at.as_deref())
            .flatten()
            .and_then(|raw| retention(raw, &self.now))
            .map(|retention| {
                let text = match retention.left {
                    Some(span) => {
                        let time = self.span_text(span, cx);
                        self.with(strings::RETENTION_IN, &[("time", &time)], cx)
                    }
                    None => self.t(strings::RETENTION_SOON, cx),
                };
                (text, retention.urgent)
            });
        let failure_note = self.failure_note(task, cx);
        let icon = icon_kind(task);
        let source = match task.source.url.as_deref().and_then(url_host) {
            Some(host) if task.source.kind == fluxdown_protocol::OfflineSourceKind::Http => {
                SharedString::from(host)
            }
            _ => self.t(source_label_key(task.source.kind), cx),
        };
        let meta = self.meta_text(task, icon, &source, cx);
        let lower_name = sanitize(&task.name).to_lowercase();
        let done = task.phase == OfflinePhase::Done;
        let finished_at = task.finished_at.as_deref().filter(|_| done);
        let finished = finished_at
            .and_then(|raw| short_datetime(raw, &self.now))
            .map(SharedString::from);
        let elapsed = finished_at.and_then(|end| {
            elapsed_secs(task.started_at.as_deref().unwrap_or(&task.created_at), end)
        });
        let avg_speed = elapsed
            .filter(|_| !task.cache_hit)
            .zip(known_total)
            .and_then(|(secs, total)| average_speed_text(total, secs))
            .map(SharedString::from);
        TaskView {
            id: id.clone(),
            title,
            lower_name,
            icon,
            tone: tone_color(info.tone, &ext.colors),
            status: self.t(info.label_key, cx),
            percent: percent_text,
            fraction: fraction_value,
            indeterminate: info.progress == ProgressKind::Indeterminate
                || (determinate && fraction_value.is_none()),
            size,
            progress_text,
            meta,
            source_icon: source_icon(task.source.kind),
            source,
            finished,
            elapsed: elapsed.map(|secs| self.span_text(Span::eta(secs), cx)),
            avg_speed,
            speed,
            eta,
            retention,
            failure: failure_note.as_ref().map(|(text, _)| text.clone()),
            failure_is_retry: failure_note.is_some_and(|(_, retry)| retry),
            done,
            has_url: task
                .source
                .url
                .as_deref()
                .is_some_and(|url| !url.is_empty()),
            deleting: self.deleting.contains(&id),
            fetching: self.fetching.contains(&id),
            cache_hit: task.cache_hit,
            fetched_files: task.fetched_files,
            track_pair: task.track_pair,
        }
    }

    /// 时长 -> 「6 天 23 小时」(主单位 + 次单位,空格分隔)。
    pub(super) fn span_text(&self, span: Span, cx: &gpui::App) -> SharedString {
        let part = |(unit, n): (Unit, u64)| {
            let key = match unit {
                Unit::Day => strings::SPAN_DAYS,
                Unit::Hour => strings::SPAN_HOURS,
                Unit::Minute => strings::SPAN_MINUTES,
                Unit::Second => strings::SPAN_SECONDS,
            };
            self.with(key, &[("n", &n.to_string())], cx)
        };
        let major = part(span.major);
        match span.minor {
            Some(minor) => SharedString::from(format!("{major} {}", part(minor))),
            None => major,
        }
    }

    /// 次行信息:BT 文件夹 = 文件数 · 体积;再接来源(站点 / 种类)与创建时间。
    fn meta_text(
        &self,
        task: &OfflineTaskDto,
        icon: IconKind,
        source: &SharedString,
        cx: &gpui::App,
    ) -> SharedString {
        let mut parts: Vec<SharedString> = Vec::with_capacity(3);
        if icon == IconKind::Folder {
            let count = task.file_count.to_string();
            let known_total = task.bytes_total.filter(|total| *total > 0);
            parts.push(match known_total {
                Some(total) => self.with(
                    strings::FILES_TOTAL,
                    &[("total", &count), ("size", &size_text(total))],
                    cx,
                ),
                None => self.with(strings::FILES_COUNT, &[("total", &count)], cx),
            });
        }
        parts.push(source.clone());
        if let Some(time) = short_datetime(&task.created_at, &self.now) {
            parts.push(self.with(strings::CREATED_AT, &[("time", &time)], cx));
        }
        join_dot(&parts)
    }

    /// 已完成任务的补充信息:「完成于 18:15 · 用时 2 分 13 秒 · 均速 5.2 MB/s」(有几段显示几段)。
    pub(super) fn done_detail(&self, view: &TaskView, cx: &gpui::App) -> Option<SharedString> {
        let mut parts: Vec<SharedString> = Vec::with_capacity(3);
        if let Some(time) = &view.finished {
            parts.push(self.with(strings::FINISHED_AT, &[("time", time)], cx));
        }
        if let Some(time) = &view.elapsed {
            parts.push(self.with(strings::ELAPSED, &[("time", time)], cx));
        }
        if let Some(speed) = &view.avg_speed {
            parts.push(self.with(strings::AVG_SPEED, &[("speed", speed)], cx));
        }
        (!parts.is_empty()).then(|| join_dot(&parts))
    }

    /// 失败文案:已知错误码用本地化文案,未知码用云端说明,都没有用通用失败。
    fn failure_text(&self, task: &OfflineTaskDto, cx: &gpui::App) -> SharedString {
        match task.error.as_ref().map(task_failure) {
            Some(TaskFailure::Known(key)) => self.t(key, cx),
            Some(TaskFailure::Message(message)) => SharedString::from(sanitize(&message)),
            Some(TaskFailure::Generic) | None => self.t(strings::TASK_ERROR_GENERIC, cx),
        }
    }

    /// 行内失败 / 重试说明及其是否属于重试（重试用警示色，终态失败用失败色）。
    ///
    /// - 终态失败：失败原因。
    /// - 排队且有上次原因（退避期）：「等待重试（第 N 次失败[，M 秒后]）· 原因」。
    /// - 下载 / 探测且仍有上次原因（新一次尝试尚未推进）：「正在重试（第 N 次）· 原因」。
    fn failure_note(&self, task: &OfflineTaskDto, cx: &gpui::App) -> Option<(SharedString, bool)> {
        if task.phase == OfflinePhase::Failed {
            return Some((self.failure_text(task, cx), false));
        }
        let stage = retry_stage(task)?;
        let reason = self.failure_text(task, cx);
        let attempt = retry_attempt(task).to_string();
        let remaining = task
            .retry_at
            .as_deref()
            .filter(|_| stage == RetryStage::Waiting)
            .and_then(|raw| retry_remaining(raw, &self.now))
            .map(|span| self.span_text(span, cx));
        // 云端原因文本放最后替换，其中即使带 `{n}` 之类字样也不会被误当占位符。
        let text = match remaining {
            Some(time) => self.with(
                retry_key(stage, true),
                &[("n", &attempt), ("time", &time), ("reason", &reason)],
                cx,
            ),
            None => self.with(
                retry_key(stage, false),
                &[("n", &attempt), ("reason", &reason)],
                cx,
            ),
        };
        Some((text, true))
    }

    /// 任务图标:BT 文件夹 = 文件夹图标(强调色淡底);文件 = 文件格式图标;还不知道内容 = 来源图标。
    /// `tile` 为底块边长,`glyph` 为内部图标边长(基准 px,随文字缩放)。
    pub(super) fn task_icon(
        &self,
        view: &TaskView,
        tile: f32,
        glyph: f32,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> AnyElement {
        let (tile_size, glyph_size, radius, ext, tokens) = {
            let theme = active_theme(cx);
            (
                theme.text_extent(tile),
                theme.text_extent(glyph),
                theme.tokens().radius.md,
                theme.extended().clone(),
                theme.tokens().clone(),
            )
        };
        let frame = div()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .size(tile_size)
            .rounded(radius);
        match view.icon {
            IconKind::Folder => frame
                .bg(ext.colors.accent_text.opacity(0.12))
                .child(
                    Icon::new(FluxIcon::Folder)
                        .size(glyph_size)
                        .text_color(ext.colors.accent_text),
                )
                .into_any_element(),
            IconKind::File => {
                let kind = FileKind::of_name(&view.lower_name);
                frame
                    .child(name_file_icon(
                        &view.lower_name,
                        kind,
                        glyph_size,
                        window,
                        cx,
                    ))
                    .into_any_element()
            }
            IconKind::Source(kind) => frame
                .bg(tokens.colors.muted)
                .child(
                    Icon::new(source_icon(kind))
                        .size(glyph_size)
                        .text_color(tokens.colors.muted_foreground),
                )
                .into_any_element(),
        }
    }

    /// 细进度条:按比例填充;`indeterminate` 时整条呼吸。
    pub(super) fn progress_bar(&self, view: &TaskView, cx: &gpui::App) -> Option<AnyElement> {
        let theme = active_theme(cx);
        let ext = theme.extended();
        let track = div()
            .w_full()
            .h(px(PROGRESS_HEIGHT))
            .rounded_full()
            .overflow_hidden()
            .bg(ext.colors.progress_track);
        let tone = view.tone;
        if let Some(value) = view.fraction {
            return Some(
                track
                    .child(
                        div()
                            .h_full()
                            .w(relative(value.clamp(0., 1.)))
                            .rounded_full()
                            .bg(tone),
                    )
                    .into_any_element(),
            );
        }
        view.indeterminate.then(|| {
            track
                .child(
                    div()
                        .id(SharedString::from(format!("offline-bar-{}", view.id)))
                        .h_full()
                        .w_full()
                        .rounded_full()
                        .bg(tone)
                        .with_animation(
                            SharedString::from(format!("offline-bar-anim-{}", view.id)),
                            Animation::new(INDETERMINATE_PERIOD)
                                .repeat()
                                .with_easing(pulsating_between(INDETERMINATE_MIN_OPACITY, 1.)),
                            |bar, delta| bar.opacity(delta),
                        ),
                )
                .into_any_element()
        })
    }

    /// 小圆角徽标:可选图标 + 文字。
    pub(super) fn badge(
        &self,
        icon: Option<FluxIcon>,
        text: SharedString,
        foreground: Hsla,
        background: Hsla,
        cx: &gpui::App,
    ) -> AnyElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens();
        let ext = theme.extended();
        let caption = ext.caption;
        h_flex()
            .flex_none()
            .items_center()
            .gap(tokens.spacing.xxs)
            .px(tokens.spacing.xs)
            .rounded_full()
            .bg(background)
            .text_size(caption.size)
            .line_height(caption.line_height)
            .text_color(foreground)
            .when_some(icon, |badge, icon| {
                badge.child(Icon::new(icon).size(ext.icon.sm).text_color(foreground))
            })
            .child(text)
            .into_any_element()
    }

    /// 缓存命中 / 已取回数量徽标(有才有)。
    pub(super) fn task_badges(&self, view: &TaskView, cx: &gpui::App) -> Vec<AnyElement> {
        let theme = active_theme(cx);
        let tokens = theme.tokens();
        let ext = theme.extended();
        let mut badges = Vec::with_capacity(3);
        if view.cache_hit {
            badges.push(self.badge(
                Some(FluxIcon::Zap),
                self.t(strings::CACHE_HIT, cx),
                ext.colors.accent_text,
                ext.colors.accent_text.opacity(0.12),
                cx,
            ));
        }
        if view.track_pair {
            badges.push(self.badge(
                None,
                self.t(strings::TRACK_PAIR, cx),
                tokens.colors.muted_foreground,
                tokens.colors.muted,
                cx,
            ));
        }
        if view.fetched_files > 0 {
            badges.push(self.badge(
                None,
                self.with(
                    strings::FETCHED_COUNT,
                    &[("n", &view.fetched_files.to_string())],
                    cx,
                ),
                tokens.colors.muted_foreground,
                tokens.colors.muted,
                cx,
            ));
        }
        badges
    }

    /// 状态行:状态色圆点 + 阶段名 + 百分比(下载阶段且总量已知)。
    pub(super) fn status_line(&self, view: &TaskView, cx: &gpui::App) -> AnyElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens();
        let caption = theme.extended().caption;
        let dot = theme.text_extent(STATUS_DOT);
        h_flex()
            .min_w_0()
            .items_center()
            .gap(tokens.spacing.xs)
            .child(div().flex_none().size(dot).rounded_full().bg(view.tone))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(caption.size)
                    .line_height(caption.line_height)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(view.tone)
                    .child(view.status.clone()),
            )
            .when_some(view.percent.clone(), |row, text| {
                row.child(
                    div()
                        .flex_none()
                        .text_size(caption.size)
                        .line_height(caption.line_height)
                        .font_features(tabular_numbers())
                        .text_color(tokens.colors.muted_foreground)
                        .child(text),
                )
            })
            .into_any_element()
    }

    /// 次行信息:来源图标 + 「文件数 · 来源 · 创建时间」。
    pub(super) fn meta_line(&self, view: &TaskView, cx: &gpui::App) -> AnyElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens();
        let ext = theme.extended();
        let caption = ext.caption;
        h_flex()
            .min_w_0()
            .items_center()
            .gap(tokens.spacing.xxs)
            .text_color(ext.colors.text_tertiary)
            .child(
                Icon::new(view.source_icon)
                    .flex_none()
                    .size(ext.icon.sm)
                    .text_color(ext.colors.text_tertiary),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(caption.size)
                    .line_height(caption.line_height)
                    .font_features(tabular_numbers())
                    .child(view.meta.clone()),
            )
            .into_any_element()
    }

    /// 一个列表行。
    pub(super) fn render_row(
        &self,
        task: &OfflineTaskDto,
        position: usize,
        columns: Columns,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = self.task_view(task, cx);
        let icon = self.task_icon(&view, ICON_TILE, FILE_ICON, window, cx);
        let badges = self.task_badges(&view, cx);
        let actions = self.render_actions(&view, cx);
        let bar = self.progress_bar(&view, cx);
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let ext = theme.extended().clone();
        let caption = ext.caption;
        let id = view.id.clone();
        let open_id = id.clone();
        let hover = ext.colors.row_hover;
        let dash: SharedString = SharedString::from("-");
        let cell = |base: f32| div().flex_none().min_w_0().w(theme.text_extent(base));
        let text_cell = |base: f32, text: Option<SharedString>, color: Hsla| {
            cell(base)
                .truncate()
                .text_size(caption.size)
                .line_height(caption.line_height)
                .font_features(tabular_numbers())
                .text_color(color)
                .child(text.unwrap_or_else(|| dash.clone()))
        };

        let name_cell = h_flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(tokens.spacing.sm)
            .child(icon)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(tokens.spacing.xxs)
                    .child(
                        div()
                            .id(SharedString::from(format!("offline-task-title-{id}")))
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis_middle()
                            .text_size(tokens.typography.sm.size)
                            .line_height(tokens.typography.sm.line_height)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tokens.colors.foreground)
                            .tooltip({
                                let full = view.title.clone();
                                move |window, cx| tooltip_view(full.clone(), window, cx)
                            })
                            .child(view.title.clone()),
                    )
                    .child(match view.failure.clone() {
                        Some(text) => div()
                            .id(SharedString::from(format!("offline-task-error-{id}")))
                            .min_w_0()
                            .truncate()
                            .text_size(caption.size)
                            .line_height(caption.line_height)
                            .text_color(if view.failure_is_retry {
                                ext.colors.warning
                            } else {
                                ext.colors.status_failed
                            })
                            .tooltip({
                                let full = text.clone();
                                move |window, cx| tooltip_view(full.clone(), window, cx)
                            })
                            .child(text)
                            .into_any_element(),
                        None => h_flex()
                            .min_w_0()
                            .items_center()
                            .gap(tokens.spacing.xs)
                            .child(self.meta_line(&view, cx))
                            .children(badges)
                            .into_any_element(),
                    }),
            );

        let detail = view.done.then(|| self.done_detail(&view, cx)).flatten();
        let status_cell = cell(STATUS_WIDTH).child(
            v_flex()
                .w_full()
                .gap(tokens.spacing.xxs)
                .child(self.status_line(&view, cx))
                .when_some(bar, |column, bar| column.child(bar))
                .when_some(detail, |column, text| {
                    column.child(
                        div()
                            .id(SharedString::from(format!("offline-task-detail-{id}")))
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_size(caption.size)
                            .line_height(caption.line_height)
                            .font_features(tabular_numbers())
                            .text_color(ext.colors.text_tertiary)
                            .tooltip({
                                let full = text.clone();
                                move |window, cx| tooltip_view(full.clone(), window, cx)
                            })
                            .child(text),
                    )
                }),
        );

        let retention_color = match &view.retention {
            Some((_, true)) => ext.colors.warning,
            _ => ext.colors.text_tertiary,
        };
        let deleting = view.deleting;
        let selected = self.selection.contains(&id);
        let selected_bg = tokens.colors.primary.opacity(0.08);
        let checkbox = self.task_checkbox(&view, cx);
        h_flex()
            .id(SharedString::from(format!("offline-task-{id}")))
            .w_full()
            .items_center()
            .gap(tokens.spacing.md)
            .px(tokens.spacing.md)
            .py(tokens.spacing.sm)
            .cursor_pointer()
            .when(position > 0, |row| {
                row.border_t(ext.stroke.thin)
                    .border_color(ext.colors.hairline)
            })
            .when(selected, |row| row.bg(selected_bg))
            .hover(move |style| style.bg(if selected { selected_bg } else { hover }))
            .when(deleting, |row| row.opacity(0.6))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.task_clicked(open_id.clone(), event, window, cx);
            }))
            .child(checkbox)
            .child(name_cell)
            .when(columns.size, |row| {
                row.child(text_cell(
                    SIZE_WIDTH,
                    view.size.clone(),
                    tokens.colors.muted_foreground,
                ))
            })
            .child(status_cell)
            .when(columns.speed, |row| {
                row.child(text_cell(
                    SPEED_WIDTH,
                    view.speed.clone(),
                    tokens.colors.muted_foreground,
                ))
            })
            .when(columns.eta, |row| {
                row.child(text_cell(
                    ETA_WIDTH,
                    view.eta.clone(),
                    tokens.colors.muted_foreground,
                ))
            })
            .when(columns.retention, |row| {
                row.child(text_cell(
                    RETENTION_WIDTH,
                    view.retention.as_ref().map(|(text, _)| text.clone()),
                    retention_color,
                ))
            })
            .child(
                div()
                    .flex_none()
                    .flex()
                    .justify_end()
                    .w(theme.text_extent(ACTIONS_WIDTH))
                    .child(actions),
            )
            .into_any_element()
    }

    /// 行 / 卡片上的选择勾选框。外层吞掉左键按下,勾选不会触发整行 / 整卡的「打开详情」。
    pub(super) fn task_checkbox(&self, view: &TaskView, cx: &Context<Self>) -> AnyElement {
        let id = view.id.clone();
        let handle = cx.weak_entity();
        div()
            .flex_none()
            .flex()
            .items_center()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                Checkbox::new(SharedString::from(format!("offline-select-{id}")))
                    .checked(self.selection.contains(&id))
                    .accessibility_label(view.title.clone())
                    .on_click(move |_, _, cx| {
                        let Ok(()) = handle.update(cx, |this, cx| this.toggle_selected(&id, cx))
                        else {
                            // 页面已释放,不再切换选择。
                            return;
                        };
                    }),
            )
            .into_any_element()
    }

    /// 行 / 卡片上的操作:已完成 = 「取回」主按钮 + 更多菜单;其余只有更多菜单。
    /// 外层吞掉左键按下,点操作不会触发整行 / 整卡的「打开详情」。
    pub(super) fn render_actions(&self, view: &TaskView, cx: &Context<Self>) -> AnyElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let ext = theme.extended().clone();
        let id = view.id.clone();
        let (done, fetching, deleting, has_url) =
            (view.done, view.fetching, view.deleting, view.has_url);
        let more_label = self.t(strings::MORE, cx);
        let details_label = self.t(strings::DETAILS, cx);
        let copy_label = self.t(strings::COPY_SOURCE, cx);
        let delete_label = self.t(strings::DELETE, cx);
        let handle = cx.weak_entity();
        let menu_id = id.clone();
        let more = Button::new(SharedString::from(format!("offline-more-{id}")))
            .ghost()
            .icon(Icon::new(FluxIcon::Ellipsis).size(ext.icon.md))
            .control_icon(cx)
            .tooltip(more_label)
            .busy(deleting)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                let details_view = handle.clone();
                let details_id = menu_id.clone();
                let copy_view = handle.clone();
                let copy_id = menu_id.clone();
                let delete_view = handle.clone();
                let delete_id = menu_id.clone();
                menu.item(
                    PopupMenuItem::new(details_label.clone())
                        .icon(FluxIcon::Info)
                        .on_click(move |_, window, cx| {
                            let Ok(()) = details_view.update(cx, |this, cx| {
                                this.open_files(details_id.clone(), FilesMode::Details, window, cx);
                            }) else {
                                // 页面已释放,不再打开详情。
                                return;
                            };
                        }),
                )
                .item(
                    PopupMenuItem::new(copy_label.clone())
                        .icon(FluxIcon::Copy)
                        .disabled(!has_url)
                        .on_click(move |_, _, cx| {
                            let Ok(()) = copy_view.update(cx, |this, cx| {
                                this.copy_source(&copy_id, cx);
                            }) else {
                                // 页面已释放,不再复制。
                                return;
                            };
                        }),
                )
                .item(
                    PopupMenuItem::new(delete_label.clone())
                        .icon(FluxIcon::Trash2)
                        .on_click(move |_, window, cx| {
                            let Ok(()) = delete_view.update(cx, |this, cx| {
                                this.confirm_delete(&delete_id, window, cx);
                            }) else {
                                // 页面已释放,不再弹确认。
                                return;
                            };
                        }),
                )
            });
        h_flex()
            .flex_none()
            .items_center()
            .gap(tokens.spacing.xs)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(done, |row| {
                let fetch_id = id.clone();
                row.child(
                    Button::new(SharedString::from(format!("offline-fetch-{id}")))
                        .primary()
                        .label(self.t(strings::FETCH, cx))
                        .control(cx)
                        .busy(fetching)
                        .disabled(self.stale && !fetching)
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.open_files(fetch_id.clone(), FilesMode::Fetch, window, cx);
                        })),
                )
            })
            .child(more)
            .into_any_element()
    }
}

/// 表头一行:与 [`OfflineView::render_row`] 同一组列宽。
impl OfflineView {
    pub(super) fn render_table_header(&self, columns: Columns, cx: &Context<Self>) -> AnyElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let ext = theme.extended().clone();
        let caption = ext.caption;
        let label = |base: Option<f32>, key: &str| {
            let cell = div()
                .min_w_0()
                .truncate()
                .text_size(caption.size)
                .line_height(caption.line_height)
                .font_weight(FontWeight::MEDIUM)
                .text_color(ext.colors.text_tertiary)
                .child(self.t(key, cx));
            match base {
                Some(base) => cell.flex_none().w(theme.text_extent(base)),
                None => cell.flex_1(),
            }
        };
        h_flex()
            .w_full()
            .items_center()
            .gap(tokens.spacing.md)
            .px(tokens.spacing.md)
            .py(tokens.spacing.xs)
            .bg(tokens.colors.muted.opacity(0.5))
            .child(self.select_all_checkbox("offline-select-all", cx))
            .child(label(None, strings::COL_NAME))
            .when(columns.size, |row| {
                row.child(label(Some(SIZE_WIDTH), strings::COL_SIZE))
            })
            .child(label(Some(STATUS_WIDTH), strings::COL_STATUS))
            .when(columns.speed, |row| {
                row.child(label(Some(SPEED_WIDTH), strings::COL_SPEED))
            })
            .when(columns.eta, |row| {
                row.child(label(Some(ETA_WIDTH), strings::COL_ETA))
            })
            .when(columns.retention, |row| {
                row.child(label(Some(RETENTION_WIDTH), strings::COL_RETENTION))
            })
            .child(div().flex_none().w(theme.text_extent(ACTIONS_WIDTH)))
            .into_any_element()
    }
}

/// 用「 · 」连接若干段文字。
fn join_dot(parts: &[SharedString]) -> SharedString {
    SharedString::from(
        parts
            .iter()
            .map(SharedString::as_ref)
            .collect::<Vec<&str>>()
            .join(" \u{b7} "),
    )
}
