//! AppKit target/action 桥。NSButton 不强持有 target，面板在主线程与控件一起保存它。

use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{NSButton, NSPopover};
use objc2_foundation::{NSObject, NSString};
use tokio::sync::mpsc::UnboundedSender;

use crate::shell::TrayAction;

struct Binding {
    action: TrayAction,
    sender: UnboundedSender<TrayAction>,
    popover: Retained<NSPopover>,
}

define_class!(
    // SAFETY: NSObject 不要求额外初始化。只有主线程可构造和访问这些由 Rust 持有的 ivar。
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "FluxDownTrayButtonTarget"]
    #[ivars = Binding]
    struct ButtonTarget;

    impl ButtonTarget {
        // SAFETY: 无参数、返回 void 的 action 是 NSControl 支持的签名，按钮仅在主线程派发。
        #[unsafe(method(performTrayAction))]
        fn perform(&self) {
            let binding = self.ivars();
            if binding.action != TrayAction::ToggleGameMode {
                binding.popover.close();
            }
            if binding.sender.send(binding.action.clone()).is_err() {
                tracing::debug!("agent runtime closed before tray button action");
            }
        }
    }
);

#[derive(Default)]
pub(crate) struct ButtonTargets(Vec<Retained<ButtonTarget>>);

impl ButtonTargets {
    pub(crate) fn button(
        &mut self,
        popover: &NSPopover,
        sender: &UnboundedSender<TrayAction>,
        action: TrayAction,
        title: &str,
    ) -> Retained<NSButton> {
        let mtm = MainThreadMarker::from(popover);
        let allocated = ButtonTarget::alloc(mtm).set_ivars(Binding {
            action,
            sender: sender.clone(),
            popover: popover.retain(),
        });
        // SAFETY: 已初始化全部 ivar，唯一拥有的子类对象仅交给 NSObject.init 一次，返回值由 Retained 管理。
        let target: Retained<ButtonTarget> = unsafe { msg_send![super(allocated), init] };
        let title = NSString::from_str(title);
        let selector = sel!(performTrayAction);
        // SAFETY: 选择器对应上面无参数的主线程 action。ButtonTargets 与浮层同步持有目标，按钮只弱引用它。
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(&title, Some(&target), Some(selector), mtm)
        };
        self.0.push(target);
        button
    }
}
