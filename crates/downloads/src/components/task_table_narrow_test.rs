use std::sync::Arc;

use crate::{DownloadView, DownloadsPort, DownloadsResult, PortFuture};
use fluxdown_ui_i18n::{I18nCatalog, I18nError};
use gpui::{
    AppContext as _, Bounds, Context, Entity, MouseButton, ParentElement as _, Render, ScrollDelta,
    ScrollEvent, Styled as _, TestApp, Window, WindowBounds, WindowOptions, div, point, px, size,
};

use super::{
    DownloadsCommand, ROW_ACTION_SIZE, TABLE_TRAILING_GUTTER, ViewGroupBy, render_download_table,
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

#[test]
fn download_table_starts_at_latest_task_after_empty_frame() -> Result<(), I18nError> {
    use fluxdown_protocol::{AgentEvent, AgentSnapshot, DaemonEvent, ServiceEvent, TaskDto};

    let catalog = I18nCatalog::load_embedded()?;
    let task = |index: usize| -> TaskDto {
        // Interleave creation times with task IDs and filenames: task-35 is
        // newest, task-0 is older than the initial population, and task-81
        // is older still.
        let created_at = if index == 81 {
            99
        } else {
            100 + (index * 37) % 81
        };
        serde_json::from_value(serde_json::json!({
            "taskId": format!("task-{index}"), "url": "https://example.invalid/file",
            "fileName": format!("file-{index:02}.bin"), "saveDir": "/tmp", "status": 3,
            "downloadedBytes": 1, "totalBytes": 1, "errorMessage": "",
            "createdAt": created_at.to_string(), "proxyUrl": "", "queueId": "main",
            "checksum": ""
        }))
        .expect("task fixture")
    };
    for group_by in [ViewGroupBy::None, ViewGroupBy::Status] {
        for via_snapshot in [true, false] {
            let mut snapshot = AgentSnapshot {
                daemon_connected: true,
                ..Default::default()
            };
            if group_by != ViewGroupBy::None {
                snapshot.preferences.values.insert(
                    "desktop.downloads.view".into(),
                    serde_json::json!({"group_by": group_by}),
                );
            }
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
            win.simulate_resize(size(px(800.), px(260.)));
            let draw = |win: &mut gpui::TestAppWindow<Host>| {
                for _ in 0..3 {
                    win.draw();
                    app.run_until_parked();
                }
            };
            let geometry = |host: &Host, cx: &gpui::App| {
                let table = host.0.read(cx).table_state.read(cx);
                if group_by == ViewGroupBy::None {
                    let scroll = table.vertical_scroll_handle.0.borrow();
                    (
                        scroll.base_handle.bounds(),
                        scroll.base_handle.offset().y,
                        None,
                    )
                } else {
                    let list = &table.delegate().grouped_list.state;
                    (
                        list.viewport_bounds(),
                        list.scroll_px_offset_for_scrollbar().y,
                        Some(list.logical_scroll_top()),
                    )
                }
            };

            draw(&mut win);
            win.read(|host, cx| {
                let delegate = host.0.read(cx).table_state.read(cx).delegate();
                assert!(delegate.visible.is_empty());
                assert_eq!(delegate.prefs.group_by, group_by);
                assert!(delegate.sweep_bounds.get().size.height > px(0.));
            });

            // The daemon's tasks arrive after the empty list has been laid out.
            // Exercise both a replacement snapshot and coalesced task events.
            snapshot.daemon.tasks = (1..=80).map(task).collect();
            win.update(|host, _, cx| {
                host.0.update(cx, |view, cx| {
                    if via_snapshot {
                        view.replace_snapshot(&snapshot, cx);
                    } else {
                        view.apply_event(
                            &ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TasksChanged(
                                snapshot.daemon.tasks.clone(),
                            ))),
                            cx,
                        );
                    }
                });
            });
            draw(&mut win);
            win.read(|host, cx| {
                let table = host.0.read(cx).table_state.read(cx);
                let delegate = table.delegate();
                let keys = delegate.visible_task_keys();
                assert_eq!(keys.len(), 80);
                assert_eq!(keys[0].task_id(), "task-35");
                // The component's reported visible range can reflect measuring or
                // overdraw, so assert the actual scroll geometry instead.
                let (bounds, offset, anchor) = geometry(host, cx);
                assert!(bounds.size.height > px(0.));
                assert_eq!(offset, px(0.), "{group_by:?}, via snapshot: {via_snapshot}");
                if let Some(anchor) = anchor {
                    assert_eq!(anchor, gpui::ListOffset::default());
                }
            });

            let bounds = win.read(geometry).0;
            win.simulate_event(ScrollEvent {
                position: bounds.center(),
                delta: ScrollDelta::Pages(point(0., -1.)),
                ..Default::default()
            });
            draw(&mut win);
            let (_, scrolled, anchor) = win.read(geometry);
            assert!(scrolled < px(0.), "wheel must scroll the laid-out list");
            let assert_scroll_preserved = |host: &Host, cx: &gpui::App| {
                let (_, offset, current_anchor) = geometry(host, cx);
                if let Some(anchor) = anchor {
                    // Remeasurement can adjust the estimated height of rows
                    // above the viewport. The logical row anchor should stay.
                    let current = current_anchor.expect("grouped list anchor");
                    assert_eq!(current.item_ix, anchor.item_ix);
                    assert!((current.offset_in_item - anchor.offset_in_item).abs() <= px(1.));
                } else {
                    assert!((offset - scrolled).abs() <= px(1.));
                }
            };

            // Inserting an older task grows the list without moving the rows
            // already visible. An incremental refresh must preserve the scroll.
            let older = task(0);
            snapshot.daemon.tasks.push(older.clone());
            win.update(|host, _, cx| {
                host.0.update(cx, |view, cx| {
                    view.apply_event(
                        &ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TaskChanged(older))),
                        cx,
                    );
                });
            });
            draw(&mut win);
            win.read(|host, cx| {
                let delegate = host.0.read(cx).table_state.read(cx).delegate();
                let keys = delegate.visible_task_keys();
                assert_eq!(keys.len(), 81);
                assert_eq!(keys[80].task_id(), "task-0");
                assert_scroll_preserved(host, cx);
            });

            // A fresh complete snapshot adds another older row while the user
            // is reading the list. It must not behave like the first population.
            snapshot.daemon.tasks.push(task(81));
            win.update(|host, _, cx| {
                host.0
                    .update(cx, |view, cx| view.replace_snapshot(&snapshot, cx));
            });
            draw(&mut win);
            win.read(|host, cx| {
                let delegate = host.0.read(cx).table_state.read(cx).delegate();
                let keys = delegate.visible_task_keys();
                assert_eq!(keys.len(), 82);
                assert_eq!(keys[81].task_id(), "task-81");
                assert_scroll_preserved(host, cx);
            });
        }
    }
    Ok(())
}

#[gpui::test]
fn grouped_header_respects_the_projected_table_background(cx: &mut gpui::TestAppContext) {
    let catalog = I18nCatalog::load_embedded().expect("i18n");
    let snapshot = grouped_snapshot();
    // Once, as the app does: a second `init` reloads the component theme over the projection.
    cx.update(|cx| {
        gpui_component::init(cx);
        fluxdown_ui_theme::init(cx);
    });
    for translucent in [false, true] {
        if translucent {
            // Mirrors the component theme projection for a translucent window.
            cx.update(|cx| {
                gpui_component::Theme::global_mut(cx).tokens.table_head =
                    gpui::transparent_black().into();
            });
        }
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
