//! 下拉选择菜单：至少与按钮等宽，并且留在窗口之内。
//!
//! 菜单可以画到窗口外（独立的弹出窗口），组件自己只避开屏幕边缘，因此这里按按钮在窗口中的
//! 位置限制高度，下方放不下时从上方展开。

use std::cell::RefCell;
use std::collections::HashMap;

use fluxdown_ui_theme::active_theme;
use gpui::{
    Anchor, AnyElement, App, Bounds, Div, IntoElement as _, ParentElement as _, Pixels,
    SharedString, px,
};
use gpui_component::button::Button;
use gpui_component::menu::{DropdownMenu as _, PopupMenu};

/// 菜单与按钮的间隙加上与窗口边缘的留白。
const EDGE: f32 = 12.;

thread_local! {
    /// 各按钮最近一次 prepaint 时的位置（按 id）。不能用本次 render 新建的 `Rc`：点击后
    /// 菜单在下一帧的 render 阶段构建，那时本帧的 prepaint 还没跑，读到的是空值。
    static ROOMS: RefCell<HashMap<SharedString, Room>> = RefCell::new(HashMap::new());
}

/// 菜单哪一侧与按钮对齐；选项文案更长时向另一侧加宽。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuAlign {
    Start,
    End,
}

/// 按钮的宽度，以及它上方与下方留给菜单的高度。
#[derive(Clone, Copy, Debug, PartialEq)]
struct Room {
    width: Pixels,
    above: Pixels,
    below: Pixels,
}

impl Room {
    fn around(button: Bounds<Pixels>, window_height: Pixels) -> Self {
        Self {
            width: button.size.width,
            above: (button.top() - px(EDGE)).max(px(0.)),
            below: (window_height - button.bottom() - px(EDGE)).max(px(0.)),
        }
    }

    /// 下方放不下、上方更宽裕时向上展开。
    fn opens_up(self, needed: Pixels) -> bool {
        self.below < needed && self.above > self.below
    }
}

/// 给选择按钮装上菜单，放进 `container`（由它决定按钮占满还是保留内容宽度）。
///
/// `rows` 是选项数，用来判断下方是否放得下；放不下的部分在菜单里滚动。
pub fn select_menu(
    id: impl Into<SharedString>,
    button: Button,
    align: MenuAlign,
    rows: usize,
    container: Div,
    cx: &App,
    build: impl Fn(PopupMenu) -> PopupMenu + 'static,
) -> AnyElement {
    let id: SharedString = id.into();
    let needed = active_theme(cx).density().nav_row * rows as f32;
    let room = ROOMS.with_borrow(|rooms| rooms.get(&id).copied());
    let up = room.is_some_and(|room| room.opens_up(needed));
    let anchor = match (align, up) {
        (MenuAlign::Start, false) => Anchor::TopLeft,
        (MenuAlign::Start, true) => Anchor::BottomLeft,
        (MenuAlign::End, false) => Anchor::TopRight,
        (MenuAlign::End, true) => Anchor::BottomRight,
    };
    let menu = button.dropdown_menu_with_anchor(anchor, {
        let id = id.clone();
        move |menu, _, _| {
            let room = ROOMS.with_borrow(|rooms| rooms.get(&id).copied());
            build(match room {
                Some(room) => {
                    menu.min_w(room.width)
                        .max_h(if up { room.above } else { room.below })
                }
                None => menu,
            })
        }
    });
    container
        .on_children_prepainted(move |bounds, window, _| {
            let Some(button) = bounds.first() else {
                return;
            };
            let room = Room::around(*button, window.viewport_size().height);
            ROOMS.with_borrow_mut(|rooms| rooms.insert(id.clone(), room));
            if room.opens_up(needed) != up {
                window.request_animation_frame();
            }
        })
        .child(menu)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use gpui::{
        Context, InteractiveElement as _, IntoElement, Modifiers, Render, ScrollDelta, ScrollEvent,
        Styled as _, TestAppContext, VisualTestContext, Window, div, point, size,
    };
    use gpui_component::menu::PopupMenuItem;
    use gpui_component::scroll::ScrollableElement as _;
    use gpui_component::v_flex;

    use super::*;

    const ROWS: usize = 20;

    /// 可滚动的页面，按钮在 500 处。
    struct Page;

    impl Render for Page {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let button = Button::new("pick").label("Pick").w_full();
            let picker = select_menu(
                "pick",
                button,
                MenuAlign::Start,
                ROWS,
                div().w(px(260.)),
                cx,
                |menu| {
                    (0..ROWS).fold(menu, |menu, row| {
                        menu.item(PopupMenuItem::element(move |_, _| {
                            div()
                                .w_full()
                                .child("row")
                                .debug_selector(move || format!("row-{row}"))
                        }))
                    })
                },
            );
            div().size_full().child(
                v_flex()
                    .size_full()
                    .child(div().h(px(500.)).flex_shrink_0())
                    .child(
                        div()
                            .flex_shrink_0()
                            .debug_selector(|| "trigger".into())
                            .child(picker),
                    )
                    .child(div().h(px(900.)).flex_shrink_0())
                    .overflow_y_scrollbar()
                    .scroll_bounce(false),
            )
        }
    }

    fn frame(cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    /// 没有画出来时各边为 NaN，任何比较都不成立。
    fn edges(cx: &mut VisualTestContext, name: &'static str) -> (f32, f32, f32) {
        cx.debug_bounds(name)
            .map_or((f32::NAN, f32::NAN, f32::NAN), |bounds| {
                (
                    f32::from(bounds.top()),
                    f32::from(bounds.bottom()),
                    f32::from(bounds.size.width),
                )
            })
    }

    fn open(cx: &mut VisualTestContext) {
        let (top, bottom, _) = edges(cx, "trigger");
        cx.simulate_click(
            point(px(100.), px((top + bottom) / 2.)),
            Modifiers::default(),
        );
        frame(cx);
        frame(cx);
    }

    #[gpui::test]
    fn the_menu_follows_the_button_after_scrolling(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            fluxdown_ui_theme::init(cx);
            gpui_base::set_popups_beyond_window(false, cx);
        });
        let (_, cx) = cx.add_window_view(|_, _| Page);
        cx.simulate_resize(size(px(800.), px(600.)));
        frame(cx);
        frame(cx);

        // 靠近窗口底部：整个菜单在按钮上方，顶部没有超出窗口。
        open(cx);
        let (button_top, _, _) = edges(cx, "trigger");
        let (row_top, row_bottom, row_width) = edges(cx, "row-0");
        assert!(row_top >= 0. && row_bottom < button_top, "{row_top}");
        assert!(row_width > 200., "{row_width}");
        cx.simulate_keystrokes("escape");
        frame(cx);
        assert!(edges(cx, "row-0").0.is_nan());

        // 连续滚动几帧，按钮移到窗口上部：改为向下展开。
        for _ in 0..4 {
            cx.simulate_event(ScrollEvent {
                position: point(px(600.), px(300.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(-100.))),
                ..Default::default()
            });
            frame(cx);
        }
        let (scrolled, _, _) = edges(cx, "trigger");
        assert!(scrolled < 200., "{scrolled}");
        open(cx);
        let (_, button_bottom, _) = edges(cx, "trigger");
        let (row_top, _, _) = edges(cx, "row-0");
        assert!(row_top >= button_bottom, "{row_top} {button_bottom}");
    }

    fn at(top: f32) -> Room {
        let button = Bounds::new(point(px(20.), px(top)), size(px(300.), px(28.)));
        Room::around(button, px(600.))
    }

    #[test]
    fn the_menu_opens_where_it_fits_and_stays_inside_the_window() {
        // 下方放得下：向下。
        assert!(!at(100.).opens_up(px(300.)));
        assert_eq!(at(100.).below, px(600. - 128. - EDGE));
        // 贴近窗口底部：向上，高度不超过按钮上方。
        assert!(at(560.).opens_up(px(300.)));
        assert_eq!(at(560.).above, px(560. - EDGE));
        // 两边都放不下：取更宽裕的一侧，其余滚动。
        assert!(!at(250.).opens_up(px(900.)));
        assert!(at(350.).opens_up(px(900.)));
        // 按钮已滚出窗口。
        assert_eq!(at(700.).below, px(0.));
        assert_eq!(at(-50.).above, px(0.));
        assert_eq!(at(100.).width, px(300.));
    }
}
