use std::{cell::RefCell, collections::HashMap, collections::HashSet, rc::Rc};

use gpui::{
    App, AppContext as _, Context, Empty, Render, Subscription, TestApp, Window, WindowHandle,
    WindowOptions,
};

use super::{WindowKey, WindowRegistry, bounds::BoundsMemory};

struct TestView;

impl Render for TestView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
        Empty
    }
}

fn request(cx: &mut App, key: WindowKey) -> bool {
    WindowRegistry::open_or_focus(cx, key, WindowOptions::default(), |_, cx| {
        cx.new(|_| TestView)
    })
}

/// Request a window and let GPUI build it; `None` when the key was already open.
fn open(app: &mut TestApp, key: WindowKey) -> Option<WindowHandle<TestView>> {
    if !app.update(|cx| request(cx, key.clone())) {
        return None;
    }
    app.run_until_parked();
    app.read(|cx| WindowRegistry::handle(cx, &key))
        .and_then(|handle| handle.downcast::<TestView>())
}

fn app_with_registry(main: bool) -> TestApp {
    let mut app = TestApp::new();
    app.update(|cx| {
        gpui_component::init(cx);
        fluxdown_ui_theme::init(cx);
        let closed_sub = cx.on_window_closed(WindowRegistry::on_window_closed);
        cx.set_global(WindowRegistry {
            open: HashMap::new(),
            opening: HashSet::new(),
            pending_settings: None,
            ids: HashMap::new(),
            confirming: HashSet::new(),
            bounds: Rc::new(RefCell::new(BoundsMemory::default())),
            _closed_sub: closed_sub,
            // These tests do not persist bounds or connect to an agent.
            _quit_sub: Subscription::new(|| {}),
        });
    });
    if main {
        // Keep a user window alive so closing settings does not exit the app.
        assert!(open(&mut app, WindowKey::Main).is_some());
    }
    app
}

fn app() -> TestApp {
    app_with_registry(true)
}

#[test]
fn cold_settings_reveal_waits_for_registration_and_uses_latest_target() {
    let mut app = app();
    let targets = Rc::new(RefCell::new(Vec::new()));
    app.update(|cx| {
        assert!(request(cx, WindowKey::Settings));
        for target in ["download-a", "download-b"] {
            let seen = targets.clone();
            WindowRegistry::reveal_settings(cx, move |handle, cx| {
                assert_eq!(
                    WindowRegistry::handle(cx, &WindowKey::Settings),
                    Some(handle)
                );
                seen.borrow_mut().push(target);
            });
        }
        assert!(targets.borrow().is_empty());
    });
    app.run_until_parked();
    assert_eq!(&*targets.borrow(), &["download-b"]);
}

#[test]
fn repeated_settings_open_from_its_own_window_keeps_one_instance() {
    let mut app = app();
    let settings = open(&mut app, WindowKey::Settings).unwrap();

    for _ in 0..3 {
        app.update(|cx| {
            settings
                .update(cx, |_, _, cx| {
                    assert!(!request(cx, WindowKey::Settings));
                })
                .unwrap();
        });
        app.run_until_parked();
        app.read(|cx| {
            assert_eq!(cx.windows().len(), 2);
            assert_eq!(WindowRegistry::open_count(cx), 2);
            assert_eq!(
                WindowRegistry::handle(cx, &WindowKey::Settings),
                Some(settings.into())
            );
            assert_eq!(
                WindowRegistry::key_of(cx, settings.window_id()),
                Some(WindowKey::Settings)
            );
            assert_eq!(cx.active_window(), Some(settings.into()));
        });
    }
}

#[test]
fn settings_open_from_another_window_focuses_existing_instance() {
    let mut app = app();
    let settings = open(&mut app, WindowKey::Settings).unwrap();
    app.update(|cx| {
        let main = WindowRegistry::handle(cx, &WindowKey::Main).unwrap();
        main.update(cx, |_, window, cx| {
            window.activate_window();
            assert!(!request(cx, WindowKey::Settings));
        })
        .unwrap();
    });
    app.run_until_parked();
    app.read(|cx| {
        assert_eq!(cx.windows().len(), 2);
        assert_eq!(cx.active_window(), Some(settings.into()));
    });
}

#[test]
fn background_main_open_does_not_take_focus_from_a_selection() {
    let mut app = app_with_registry(false);
    let selection = open(&mut app, WindowKey::Selection("pending".into())).unwrap();
    app.update(|cx| {
        selection
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
        assert_eq!(cx.active_window(), Some(selection.into()));
        assert!(!WindowRegistry::is_open(cx, &WindowKey::Main));
        assert!(super::main::open_main_window(
            cx,
            false,
            |_, _| {},
            |_, cx| cx.new(|_| TestView),
            |_, _| {}
        ));
        // Still being built: a second background open must not start another window.
        assert!(!super::main::open_main_window(
            cx,
            false,
            |_, _| {},
            |_, _| -> gpui::Entity<TestView> {
                panic!("a background open must not recreate a pending main window")
            },
            |_, _| {}
        ));
    });
    app.run_until_parked();
    app.update(|cx| {
        assert!(!super::main::open_main_window(
            cx,
            false,
            |_, _| {},
            |_, _| -> gpui::Entity<TestView> {
                panic!("a background open must not recreate an existing main window")
            },
            |_, _| {}
        ));
    });
    app.read(|cx| {
        assert_eq!(
            WindowRegistry::key_of(cx, cx.active_window().unwrap().window_id()),
            Some(WindowKey::Selection("pending".into()))
        );
        assert!(WindowRegistry::is_open(cx, &WindowKey::Main));
        assert_eq!(cx.windows().len(), 2);
    });
}

#[gpui::test]
fn capture_receipt_activates_a_hidden_toast_window(cx: &mut gpui::TestAppContext) {
    use gpui::WindowVisibility;
    use gpui_component::Root;

    cx.update(|cx| {
        gpui_component::init(cx);
        fluxdown_ui_theme::init(cx);
    });
    let toast_window = cx.add_window(|window, cx| Root::new(cx.new(|_| TestView), window, cx));
    let other = cx.add_window(|_, _| TestView);
    cx.simulate_window_visibility_change(toast_window.into(), WindowVisibility::Hidden);

    cx.update(|cx| {
        other
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
        assert_eq!(cx.active_window(), Some(other.into()));
        super::new_download::post_capture_failure_toast(
            toast_window.into(),
            "Not added: 2".into(),
            cx,
        );
        assert_eq!(cx.active_window(), Some(toast_window.into()));
    });
}

#[test]
fn closing_settings_before_deferred_focus_allows_clean_reopen() {
    let mut app = app();
    let settings = open(&mut app, WindowKey::Settings).unwrap();
    app.update(|cx| {
        settings
            .update(cx, |_, window, cx| {
                assert!(!request(cx, WindowKey::Settings));
                window.remove_window();
            })
            .unwrap();
    });
    app.run_until_parked();
    app.read(|cx| {
        assert_eq!(cx.windows().len(), 1);
        assert!(!WindowRegistry::is_open(cx, &WindowKey::Settings));
        assert_eq!(WindowRegistry::key_of(cx, settings.window_id()), None);
    });

    let reopened = open(&mut app, WindowKey::Settings).unwrap();
    assert_ne!(settings.window_id(), reopened.window_id());
    app.read(|cx| {
        assert_eq!(cx.windows().len(), 2);
        assert_eq!(
            WindowRegistry::handle(cx, &WindowKey::Settings),
            Some(reopened.into())
        );
    });
}
