use gpui::Role;
use gpui_component::{StyledExt as _, menu::ContextMenuExt as _};

use super::*;

pub(super) fn render_body(
    table: &mut TableState<DownloadTableDelegate>,
    list: &gpui::ListState,
    widths: Rc<Vec<Pixels>>,
    window: &mut Window,
    cx: &mut Context<TableState<DownloadTableDelegate>>,
) -> AnyElement {
    let body = div()
        .id("grouped-download-body")
        .relative()
        .flex_1()
        .w_full()
        .min_h_0();
    let delegate = table.delegate_mut();
    if delegate.loading(cx) {
        return body
            .child(delegate.render_loading(Size::Size(table_header_height(cx)), window, cx))
            .into_any_element();
    }
    if delegate.rows_count(cx) == 0 {
        return body
            .child(delegate.render_empty(window, cx))
            .into_any_element();
    }

    let horizontal = delegate.grouped_list.horizontal.clone();
    let content_width = widths.iter().copied().sum::<Pixels>();
    let rows = gpui::list(
        list.clone(),
        cx.processor(move |table, row_ix, window, cx| {
            render_row(
                table,
                row_ix,
                &widths,
                content_width,
                &horizontal,
                window,
                cx,
            )
        }),
    )
    .size_full();
    let rows = gpui_base::ScrollBounce::new("grouped-download-bounce", list, rows);
    let body = body.child(div().absolute().inset_0().child(rows));

    // Anchor the menu to the body, not a virtual row that may disappear on scroll.
    let entity = cx.entity();
    body.capture_any_mouse_down(cx.listener(|table, event: &MouseDownEvent, _, cx| {
        if event.button == MouseButton::Right && table.right_clicked_row().is_some() {
            table.set_right_clicked_row(None, cx);
        }
    }))
    .context_menu(move |menu, window, cx| {
        let Some(row_ix) = entity.read(cx).right_clicked_row() else {
            return menu;
        };
        let trigger = entity.downgrade();
        cx.subscribe_self(move |_, _: &gpui::DismissEvent, cx| {
            let Some(trigger) = trigger.upgrade() else {
                return;
            };
            trigger.update(cx, |table, cx| {
                if table.right_clicked_row() == Some(row_ix) {
                    table.set_right_clicked_row(None, cx);
                }
            });
        })
        .detach();
        entity.update(cx, |table, cx| {
            table.delegate_mut().context_menu(row_ix, menu, window, cx)
        })
    })
    .into_any_element()
}

fn render_row(
    table: &mut TableState<DownloadTableDelegate>,
    row_ix: usize,
    widths: &[Pixels],
    content_width: Pixels,
    horizontal: &gpui::ScrollHandle,
    window: &mut Window,
    cx: &mut Context<TableState<DownloadTableDelegate>>,
) -> AnyElement {
    let right_clicked = table.right_clicked_row() == Some(row_ix);
    let delegate = table.delegate_mut();
    let heading = matches!(
        delegate.visible.get(row_ix),
        Some(VisibleRow::GroupHeader { .. })
    );
    let height = grouped_row_height(
        heading,
        table_header_height(cx),
        delegate
            .prefs
            .density
            .row_height(active_theme(cx).density()),
    );
    let row = delegate
        .render_tr(row_ix, window, cx)
        .h_flex()
        .w_full()
        .h(height)
        .role(Role::Row)
        .aria_row_index(row_ix + 1);
    if heading {
        return row.into_any_element();
    }

    let has_menu = matches!(
        delegate.visible.get(row_ix),
        Some(VisibleRow::Task(_) | VisibleRow::Member { .. } | VisibleRow::Group(_))
    );
    let cells = widths.iter().enumerate().map(|(col_ix, &width)| {
        let cell = div()
            .id(("grouped-download-cell", col_ix))
            .h_flex()
            .w(width)
            .h_full()
            .flex_shrink_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .when(col_ix != 0, |cell| cell.px(px(CELL_PADDING_X)))
            .role(Role::Cell)
            .aria_column_index(col_ix)
            .child(delegate.render_td(row_ix, col_ix, window, cx));
        #[cfg(test)]
        let cell = cell.when(col_ix + 1 == widths.len(), |cell| {
            cell.debug_selector(|| format!("grouped-last-body-cell-{row_ix}"))
        });
        cell
    });
    // Only the data cells scroll; the action strip is a sibling at the
    // right edge of the viewport-sized row.
    row.child(
        div()
            .id("grouped-row-columns")
            .size_full()
            .min_w_0()
            .overflow_x_scroll()
            .track_scroll(horizontal)
            .child(h_flex().h_full().w(content_width).children(cells)),
    )
    .child(
        delegate
            .render_last_empty_col(window, cx)
            .into_any_element(),
    )
    .when(right_clicked, |row| {
        row.child(
            div()
                .absolute()
                .inset_0()
                .border_1()
                .border_color(active_theme(cx).tokens().colors.primary),
        )
    })
    .when(has_menu, |row| {
        row.on_mouse_down(
            MouseButton::Right,
            cx.listener(move |table, _: &MouseDownEvent, _, cx| {
                table.set_right_clicked_row(Some(row_ix), cx);
            }),
        )
    })
    .into_any_element()
}
