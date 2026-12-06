use std::sync::Arc;

use crate::{DownloadView, DownloadsPort, DownloadsResult, PortFuture};
use fluxdown_ui_i18n::{I18nCatalog, I18nError};
use gpui::{
    AppContext as _, Bounds, Context, Entity, MouseButton, ParentElement as _, Render, Styled as _,
    TestApp, Window, WindowBounds, WindowOptions, div, point, px, size,
};

use super::{
    DownloadsCommand, ROW_ACTION_SIZE, TABLE_TRAILING_GUTTER, render_download_table,
    table_header_height,
};

struct LocalPort;
impl DownloadsPort for LocalPort {
    fn execute(&self, _: DownloadsCommand) -> PortFuture<DownloadsResult> {
        Box::pin(async { Ok(DownloadsResult::Unit) })
    }
}

struct Host(Entity<DownloadView>);
impl Render for Host {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        div().size_full().flex().child(render_download_table(
            "narrow-grouped-table",
            &self.0.read(cx).table_state,
            cx,
        ))
    }
}

#[test]
fn grouped_download_table_is_reachable_by_tab() -> Result<(), I18nError> {
    use gpui::Focusable as _;

    let catalog = I18nCatalog::load_embedded()?;
    let mut snapshot = fluxdown_protocol::AgentSnapshot {
        daemon_connected: true,
        ..Default::default()
    };
    snapshot.preferences.values.insert(
        "desktop.downloads.view".into(),
        serde_json::json!({"group_by":"status"}),
    );
    let mut app = TestApp::new();
    app.update(|cx| {
        gpui_component::init(cx);
        fluxdown_ui_theme::init(cx);
    });
    let mut win = app.open_window(|window, cx| {
        let translator = cx.new(|_| catalog.translator("en"));
        Host(cx.new(|cx| {
            let mut view = DownloadView::new(translator, Arc::new(LocalPort), window, cx);
            view.replace_snapshot(&snapshot, cx);
            view
        }))
    });
    win.draw();
    win.update(|host, window, cx| {
        window.focus_next(cx);
        let table = host.0.read(cx).table_state.read(cx);
        assert!(table.focus_handle(cx).is_focused(window));
    });
    Ok(())
}

fn grouped_snapshot() -> fluxdown_protocol::AgentSnapshot {
    let task = serde_json::from_value(serde_json::json!({
        "taskId":"narrow-task", "url":"https://example.invalid/file", "fileName":"file",
        "saveDir":"/tmp", "status":3, "downloadedBytes":1, "totalBytes":1,
        "errorMessage":"", "createdAt":"1", "proxyUrl":"", "queueId":"main", "checksum":""
    }))
    .expect("task fixture");
    let mut snapshot = fluxdown_protocol::AgentSnapshot {
        daemon_connected: true,
        ..Default::default()
    };
    snapshot.daemon.tasks = vec![task];
    snapshot.preferences.values.insert(
        "desktop.downloads.view".into(),
        serde_json::json!({"group_by":"status"}),
    );
    snapshot
}

#[gpui::test]
fn grouped_header_respects_the_projected_table_background(cx: &mut gpui::TestAppContext) {
    let catalog = I18nCatalog::load_embedded().expect("i18n");
    let snapshot = grouped_snapshot();
    for translucent in [false, true] {
        cx.update(|cx| {
            gpui_component::init(cx);
            fluxdown_ui_theme::init(cx);
            if translucent {
                // Mirrors the component theme projection for a translucent window.
                gpui_component::Theme::global_mut(cx).tokens.table_head =
                    gpui::transparent_black().into();
            }
        });
        let (_, window_cx) = cx.add_window_view(|window, cx| {
            let translator = cx.new(|_| catalog.translator("en"));
            Host(cx.new(|cx| {
                let mut view = DownloadView::new(translator, Arc::new(LocalPort), window, cx);
                view.replace_snapshot(&snapshot, cx);
                view
            }))
        });
        window_cx.refresh().expect("lay out grouped table");
        window_cx.refresh().expect("apply viewport width");
        window_cx.update(|window, cx| {
            let scale = window.scale_factor();
            let header_height = table_header_height(cx).scale(scale);
            let viewport_width = window.viewport_size().width.scale(scale);
            let has_header_fill = window.painted_quads().iter().any(|quad| {
                quad.bounds.top() == px(0.).scale(scale)
                    && quad.bounds.size.height == header_height
                    && quad.bounds.size.width >= viewport_width
                    && !quad.background.is_transparent()
            });
            assert_eq!(has_header_fill, !translucent, "translucent: {translucent}");
        });
    }
}

#[gpui::test]
fn grouped_last_column_lines_up_at_the_right_scroll_limit(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        fluxdown_ui_theme::init(cx);
    });
    let catalog = I18nCatalog::load_embedded().expect("i18n");
    let snapshot = grouped_snapshot();
    let (host, cx) = cx.add_window_view(|window, cx| {
        let translator = cx.new(|_| catalog.translator("en"));
        Host(cx.new(|cx| {
            let mut view = DownloadView::new(translator, Arc::new(LocalPort), window, cx);
            view.replace_snapshot(&snapshot, cx);
            view
        }))
    });
    for width in [440., 600.] {
        cx.simulate_resize(size(px(width), px(260.)));
        cx.refresh().expect("lay out grouped table");
        cx.refresh().expect("apply viewport width");
        let right = cx.update(|window, cx| {
            let viewport_width = window.viewport_size().width;
            assert_eq!(viewport_width, px(width));
            let delegate = host.read(cx).0.read(cx).table_state.read(cx).delegate();
            let scroll = &delegate.grouped_list.horizontal;
            let max = scroll.max_offset().x;
            assert!(max > px(0.), "table must overflow at {width}px");
            scroll.set_offset(point(-max, px(0.)));
            viewport_width - px(TABLE_TRAILING_GUTTER)
        });
        cx.refresh().expect("draw at the right scroll limit");
        for selector in ["grouped-last-header-cell", "grouped-last-body-cell-1"] {
            let cell = cx.debug_bounds(selector).expect("last column is laid out");
            assert!(
                (cell.right() - right).abs() <= px(1.),
                "{selector} at {width}px: expected right edge {right:?}, got {:?}",
                cell.right()
            );
        }
    }
}

#[test]
fn grouped_row_details_stay_clickable_at_the_narrow_viewport_edge() -> Result<(), I18nError> {
    let catalog = I18nCatalog::load_embedded()?;
    let snapshot = grouped_snapshot();
    let mut app = TestApp::new();
    app.update(|cx| {
        gpui_component::init(cx);
        fluxdown_ui_theme::init(cx);
    });
    for scroll in [true, false] {
        let mut win = app.open_window_with_options(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(440.), px(260.)),
                ))),
                ..Default::default()
            },
            |window, cx| {
                let translator = cx.new(|_| catalog.translator("en"));
                Host(cx.new(|cx| {
                    let mut view = DownloadView::new(translator, Arc::new(LocalPort), window, cx);
                    view.replace_snapshot(&snapshot, cx);
                    view
                }))
            },
        );
        let draw = |win: &mut gpui::TestAppWindow<Host>| {
            for _ in 0..3 {
                win.draw();
                app.run_until_parked();
            }
        };
        draw(&mut win);
        let at = win.read(|host, cx| {
            let delegate = host.0.read(cx).table_state.read(cx).delegate();
            point(
                px(delegate.viewport_width - TABLE_TRAILING_GUTTER - ROW_ACTION_SIZE / 2.),
                table_header_height(cx) * 2. + px(18.),
            )
        });
        if scroll {
            win.simulate_scroll(point(px(100.), at.y), point(px(-90.), px(0.)));
            draw(&mut win);
        }
        win.read(|host, cx| {
            let delegate = host.0.read(cx).table_state.read(cx).delegate();
            let handle = &delegate.grouped_list.horizontal;
            assert!(handle.max_offset().x > px(90.));
            assert_eq!(handle.offset().x < px(0.), scroll);
        });
        win.simulate_mouse_move(point(px(20.), px(10.)));
        draw(&mut win);
        win.simulate_mouse_move(at);
        draw(&mut win);
        win.simulate_click(at, MouseButton::Left);
        draw(&mut win);
        win.read(|host, cx| {
            let view = host.0.read(cx);
            assert!(
                view.detail.is_some(),
                "details button must be hit (scrolled: {scroll})"
            );
            assert_eq!(view.selected_local_task_ids(cx), ["narrow-task"]);
        });
    }
    Ok(())
}
