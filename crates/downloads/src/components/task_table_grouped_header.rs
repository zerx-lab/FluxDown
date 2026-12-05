use super::*;
use gpui::{DragMoveEvent, Empty, EntityId, Role};
use gpui_component::ActiveTheme as _;

const RESIZE_HALF_WIDTH: Pixels = px(4.);

pub(super) struct ResizePreview {
    kind: DownloadColumnKind,
    origin_x: Pixels,
    origin_width: Pixels,
    width: Pixels,
    min: Pixels,
    max: Pixels,
    active: bool,
}

impl ResizePreview {
    fn width_at(&self, x: Pixels) -> Pixels {
        (self.origin_width + (x - self.origin_x))
            .max(self.min)
            .min(self.max)
    }
}

fn shown_index(delegate: &DownloadTableDelegate, kind: DownloadColumnKind) -> Option<usize> {
    delegate
        .columns
        .iter()
        .filter(|column| column.visible)
        .position(|column| column.kind == kind)
        .map(|index| index + 1)
}

pub(super) fn apply_resize_preview(delegate: &DownloadTableDelegate, widths: &mut [Pixels]) {
    if let Some(resize) = &delegate.grouped_list.resize
        && resize.active
        && let Some(index) = shown_index(delegate, resize.kind)
        && let Some(width) = widths.get_mut(index)
    {
        *width = resize.width;
    }
}

#[derive(Clone, Copy)]
struct HeaderColumnDrag {
    table: EntityId,
    kind: DownloadColumnKind,
    index: usize,
}

#[derive(Clone, Copy)]
struct HeaderResizeDrag(EntityId);

impl Render for HeaderResizeDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

fn persist(delegate: &DownloadTableDelegate, cx: &mut Context<TableState<DownloadTableDelegate>>) {
    if let Some(host) = delegate.host.clone() {
        cx.defer(move |cx| {
            if let Some(host) = host.upgrade() {
                host.update(cx, |view, cx| view.schedule_persist_prefs(cx));
            }
        });
    }
}

fn finish_resize(
    table: &mut TableState<DownloadTableDelegate>,
    event: &MouseUpEvent,
    _: &mut Window,
    cx: &mut Context<TableState<DownloadTableDelegate>>,
) {
    if event.button != MouseButton::Left {
        return;
    }
    let delegate = table.delegate_mut();
    let Some(resize) = delegate.grouped_list.resize.take() else {
        return;
    };
    if resize.active
        && cx.has_active_drag()
        && let Some(index) = shown_index(delegate, resize.kind)
    {
        // Fill the prefix expected by the same preference API as DataTable. Only the
        // dragged column differs, so a flexible filename column stays flexible.
        let mut widths = [px(0.); DownloadColumnKind::ALL.len() + 1];
        for (ix, width) in widths[..index].iter_mut().enumerate().skip(1) {
            *width = delegate.column(ix, cx).width;
        }
        widths[index] = resize.width_at(event.position.x);
        if delegate.sync_column_widths(&widths[..=index]) {
            persist(delegate, cx);
            table.refresh(cx);
        }
    }
    cx.notify();
}

fn drop_half(
    index: usize,
    trailing: bool,
    accent: Hsla,
    cx: &Context<TableState<DownloadTableDelegate>>,
) -> Div {
    let entity = cx.entity_id();
    let gap = index + usize::from(trailing);
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .w(gpui::relative(0.5))
        .map(|half| {
            if trailing {
                half.right_0()
            } else {
                half.left_0()
            }
        })
        .drag_over::<HeaderColumnDrag>(move |style, drag, _, _| {
            if drag.table != entity || gap == drag.index || gap == drag.index + 1 {
                return style;
            }
            let style = style.border_color(accent);
            if trailing {
                style.border_r_2()
            } else {
                style.border_l_2()
            }
        })
        .on_drop(
            cx.listener(move |table, drag: &HeaderColumnDrag, window, cx| {
                if drag.table != entity {
                    return;
                }
                let delegate = table.delegate_mut();
                let Some(from) = shown_index(delegate, drag.kind) else {
                    return;
                };
                let to = if from < gap { gap - 1 } else { gap };
                if from != to && delegate.shown_column(to).is_some() {
                    delegate.move_column(from, to, window, cx);
                    persist(delegate, cx);
                    table.refresh(cx);
                    cx.notify();
                }
            }),
        )
}

pub(super) fn render_header(
    table: &mut TableState<DownloadTableDelegate>,
    widths: &[Pixels],
    heading_height: Pixels,
    window: &mut Window,
    cx: &mut Context<TableState<DownloadTableDelegate>>,
) -> AnyElement {
    let theme = active_theme(cx);
    let border = theme.tokens().colors.border;
    let accent = theme.extended().colors.drag_border;
    let entity = cx.entity_id();
    let active_drag = cx.has_active_drag();
    let mut header = h_flex()
        .id("grouped-download-header")
        .relative()
        .role(Role::Row)
        .aria_row_index(0)
        .w_full()
        .h(heading_height)
        .flex_shrink_0()
        .bg(cx.theme().tokens.table_head)
        .on_drag_move(cx.listener(
            move |table, event: &DragMoveEvent<HeaderResizeDrag>, _, cx| {
                if event.drag(cx).0 == entity
                    && let Some(resize) = &mut table.delegate_mut().grouped_list.resize
                {
                    let width = resize.width_at(event.event.position.x);
                    if width != resize.width {
                        resize.width = width;
                        cx.notify();
                    }
                }
            },
        ))
        .capture_any_mouse_up(cx.listener(finish_resize))
        .on_mouse_up_out(MouseButton::Left, cx.listener(finish_resize));

    let mut handles = div().absolute().inset_0();
    let mut edge = px(0.);
    let weak_table = cx.entity().downgrade();
    let active_resize = table
        .delegate()
        .grouped_list
        .resize
        .as_ref()
        .filter(|resize| active_drag && resize.active)
        .map(|resize| resize.kind);
    for (index, &width) in widths.iter().enumerate() {
        edge += width;
        let delegate = table.delegate_mut();
        let config = delegate.column(index, cx);
        let kind = delegate.shown_column(index).map(|column| column.kind);
        let padding = config.paddings.unwrap_or_else(|| Edges::all(px(0.)));
        let label = config.name;
        let cell = h_flex()
            .id(("grouped-column-header", index))
            .role(Role::ColumnHeader)
            .aria_column_index(index)
            .aria_label(label.clone())
            .relative()
            .w(width)
            .h_full()
            .flex_shrink_0()
            .pl(padding.left)
            .pr(padding.right)
            .pt(padding.top)
            .pb(padding.bottom)
            .child(delegate.render_th(index, window, cx));
        #[cfg(test)]
        let cell = cell.when(index + 1 == widths.len(), |cell| {
            cell.debug_selector(|| "grouped-last-header-cell".into())
        });
        header = header.child(cell.when_some(kind, |cell, kind| {
            cell.when(config.movable, |cell| {
                cell.on_drag(
                    HeaderColumnDrag {
                        table: entity,
                        kind,
                        index,
                    },
                    move |drag, _, _, cx| {
                        cx.new(|_| DraggedColumnMenuItem {
                            kind: drag.kind,
                            label: label.clone(),
                        })
                    },
                )
            })
            .child(drop_half(index, false, accent, cx))
            .child(drop_half(index, true, accent, cx))
        }));

        let Some(kind) = kind.filter(|_| config.resizable) else {
            continue;
        };
        let (min, max) = (config.min_width, config.max_width);
        let weak_table = weak_table.clone();
        handles = handles.child(
            div()
                .absolute()
                .id(("grouped-column-resize", index))
                .top_0()
                .bottom_0()
                .left(edge - RESIZE_HALF_WIDTH)
                .w(RESIZE_HALF_WIDTH * 2.)
                .cursor_col_resize()
                .when(!active_drag, |handle| handle.occlude())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |table, event: &MouseDownEvent, _, cx| {
                        // The handle's drag listener has recorded the press. Do not
                        // also let the column underneath arm a sort click or a drag.
                        cx.stop_propagation();
                        table.delegate_mut().grouped_list.resize = Some(ResizePreview {
                            kind,
                            origin_x: event.position.x,
                            origin_width: width,
                            width,
                            min,
                            max,
                            active: false,
                        });
                    }),
                )
                .on_drag(HeaderResizeDrag(entity), move |drag, _, window, cx| {
                    if let Some(table) = weak_table.upgrade() {
                        table.update(cx, |table, cx| {
                            if let Some(resize) = &mut table.delegate_mut().grouped_list.resize {
                                resize.active = true;
                                resize.width = resize.width_at(window.mouse_position().x);
                                cx.notify();
                            }
                        });
                    }
                    cx.new(|_| *drag)
                })
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(RESIZE_HALF_WIDTH - px(1.))
                        .w(px(1.))
                        .when(active_resize == Some(kind), |line| line.bg(border)),
                )
                .hover(move |handle| handle.bg(border.opacity(0.22))),
        );
    }

    // The overlay paints last so the grab band straddles the boundary without
    // either neighbor's drag or sort target taking precedence over it.
    header.child(handles).into_any_element()
}
