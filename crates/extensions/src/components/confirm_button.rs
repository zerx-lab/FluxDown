//! 两次点击确认的危险按钮：第一次点击变成确认态，第二次才执行；失去焦点或指针移开即复位。
//!
//! 确认态挂在元素状态里的小视图上（不被外层观察），切换只重建按钮自己。元素 id 须区分
//! 操作对象（插件 identity 等），同一 id 视为同一个按钮。

use std::rc::Rc;

use fluxdown_ui_components::{ButtonVariant, loading_button};
use fluxdown_ui_theme::active_theme;
use gpui::{
    App, AppContext as _, Context, ElementId, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement, Render, RenderOnce, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window, div, prelude::FluentBuilder as _,
};

#[derive(Clone, PartialEq)]
struct Props {
    label: SharedString,
    armed_label: SharedString,
    disabled: bool,
    busy: bool,
}

pub(crate) type OnConfirm = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(IntoElement)]
pub(crate) struct ConfirmButton {
    id: ElementId,
    props: Props,
    armed: bool,
    on_confirm: OnConfirm,
}

impl ConfirmButton {
    pub fn new(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        armed_label: impl Into<SharedString>,
        on_confirm: OnConfirm,
    ) -> Self {
        Self {
            id: id.into(),
            props: Props {
                label: label.into(),
                armed_label: armed_label.into(),
                disabled: false,
                busy: false,
            },
            armed: false,
            on_confirm,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.props.disabled = disabled;
        self
    }

    pub fn busy(mut self, busy: bool) -> Self {
        self.props.busy = busy;
        self
    }

    /// 首次出现时直接处于确认态并取得焦点（从列表的卸载图标打开详情面板时）。
    pub fn armed(mut self, armed: bool) -> Self {
        self.armed = armed;
        self
    }
}

impl RenderOnce for ConfirmButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            id,
            props,
            armed,
            on_confirm,
        } = self;
        window.with_global_id(id, |global_id, window| {
            window.with_element_state(
                global_id,
                |state: Option<(Entity<ConfirmView>, Props)>, _| match state {
                    Some((view, applied)) => {
                        if applied != props {
                            let next = props.clone();
                            view.update(cx, |view, cx| {
                                // 进入忙碌 / 禁用后确认态失效。
                                if next.disabled || next.busy {
                                    view.armed = false;
                                }
                                view.props = next;
                                view.on_confirm = on_confirm;
                                cx.notify();
                            });
                        }
                        (view.clone(), (view, props))
                    }
                    None => {
                        let initial = props.clone();
                        let view = cx.new(|cx| ConfirmView {
                            props: initial,
                            armed,
                            focus_pending: armed,
                            focus: cx.focus_handle(),
                            on_confirm,
                            focus_out: None,
                        });
                        (view.clone(), (view, props))
                    }
                },
            )
        })
    }
}

struct ConfirmView {
    props: Props,
    armed: bool,
    focus_pending: bool,
    focus: FocusHandle,
    on_confirm: OnConfirm,
    focus_out: Option<Subscription>,
}

impl ConfirmView {
    fn disarm(&mut self, cx: &mut Context<Self>) {
        if self.armed {
            self.armed = false;
            cx.notify();
        }
    }

    fn click(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.armed {
            self.armed = false;
            (self.on_confirm)(window, cx);
        } else {
            self.armed = true;
            if !self.focus.contains_focused(window, cx) {
                window.focus(&self.focus, cx);
            }
        }
        cx.notify();
    }
}

impl Render for ConfirmView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_out.is_none() {
            self.focus_out = Some(cx.on_focus_out(&self.focus, window, |this, _, _, cx| {
                this.disarm(cx);
            }));
        }
        if std::mem::take(&mut self.focus_pending) {
            // 晚于对话框的初始焦点（同为 defer，按注册顺序执行）。
            let focus = self.focus.clone();
            window.defer(cx, move |window, cx| window.focus(&focus, cx));
        }
        let Props {
            label,
            armed_label,
            disabled,
            busy,
        } = self.props.clone();
        let (variant, text) = if self.armed {
            (ButtonVariant::Destructive, armed_label)
        } else {
            (ButtonVariant::Secondary, label)
        };
        let color = active_theme(cx).tokens().colors.destructive;
        let button = loading_button("confirm", text, variant, busy, cx)
            .when(!self.armed, |this| this.text_color(color));
        div()
            .id("confirm-button")
            .flex_none()
            .track_focus(&self.focus)
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered {
                    this.disarm(cx);
                }
            }))
            .child(
                button
                    .disabled(disabled || busy)
                    .on_click(cx.listener(|this, _, window, cx| this.click(window, cx))),
            )
    }
}
