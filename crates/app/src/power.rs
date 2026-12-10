//! 定时完成动作的界面侧：状态机与执行归 agent（关闭界面后仍可在托盘驻留时执行）。
//!
//! 这里只做三件事：把 agent 快照中的 `power` 投影成状态栏读取的 [`SharedShutdownStatus`]；
//! 把状态栏请求转成 `agent.power.arm/disarm`；倒计时期间在主窗口挂常驻通知（无主窗口时由
//! agent 托盘 tooltip 展示）。

use std::rc::Rc;
use std::time::Duration;

use fluxdown_protocol::{
    AgentEvent, PowerAction, PowerArmParams, PowerStatusDto, ServiceEvent, method,
};
use fluxdown_ui_components::toast;
use fluxdown_ui_downloads::{SharedShutdownStatus, ShutdownPort, ShutdownRequest, ShutdownStatus};
use gpui::{App, Global};
use gpui_component::WindowExt as _;
use serde_json::Value;

use crate::app::Desktop;
use crate::session::{SessionSignal, agent_body};
use crate::windows::{WindowKey, WindowRegistry};

struct ShutdownGlobal {
    status: SharedShutdownStatus,
    port: ShutdownPort,
}

impl Global for ShutdownGlobal {}

/// 安装完成动作投影：跟随会话快照 / `PowerChanged` 更新状态并刷新主窗口。
pub fn install(cx: &mut App) {
    if cx.has_global::<ShutdownGlobal>() {
        return;
    }
    let status: SharedShutdownStatus = Rc::new(std::cell::Cell::new(ShutdownStatus::default()));
    let client = Desktop::global(cx).client.clone();
    let port: ShutdownPort = Rc::new(move |request, cx| {
        let call = match request {
            ShutdownRequest::Disarm => {
                client.call::<Value, Value>(method::AGENT_POWER_DISARM, None)
            }
            ShutdownRequest::Arm { delay, action } => client.call::<PowerArmParams, Value>(
                method::AGENT_POWER_ARM,
                Some(PowerArmParams {
                    delay_secs: delay.as_secs(),
                    action,
                    low_speed: None,
                }),
            ),
            ShutdownRequest::ArmLowSpeed { condition, action } => client
                .call::<PowerArmParams, Value>(
                    method::AGENT_POWER_ARM,
                    Some(PowerArmParams {
                        delay_secs: fluxdown_protocol::POWER_LOW_SPEED_WARNING_SECS,
                        action,
                        low_speed: Some(condition),
                    }),
                ),
        };
        cx.spawn(async move |cx| {
            let message_key = match call.await {
                Ok(value) if value.get("armed").and_then(Value::as_bool) == Some(false) => {
                    "powerArmRejected"
                }
                Ok(_) => return,
                Err(error) => {
                    log::warn!("scheduled power action request failed: {:?}", error.code);
                    "localServiceActionFailed"
                }
            };
            cx.update(|cx| {
                let Some(handle) = WindowRegistry::handle(cx, &WindowKey::Main) else {
                    return;
                };
                let message = Desktop::global(cx)
                    .translator
                    .read(cx)
                    .text(message_key)
                    .to_owned();
                if let Err(error) = handle.update(cx, |_, window, cx| {
                    window.push_notification(toast::error(message), cx);
                }) {
                    log::debug!("power failure notification window released: {error:#}");
                }
            });
        })
        .detach();
    });
    cx.set_global(ShutdownGlobal {
        status: status.clone(),
        port,
    });
    let session = Desktop::global(cx).session.clone();
    if let Some(power) = session.read(cx).agent_snapshot().map(|body| body.power) {
        apply(&status, power, cx);
    }
    cx.subscribe(&session, move |_, signal, cx| match signal {
        SessionSignal::Snapshot(snapshot, _) => {
            if let Some(body) = agent_body(snapshot) {
                apply(&status, body.power, cx);
            }
        }
        SessionSignal::Event(frame) => {
            if let ServiceEvent::Agent(AgentEvent::PowerChanged(power)) = &frame.event {
                apply(&status, *power, cx);
            }
        }
        SessionSignal::Stale
        | SessionSignal::Fatal(_)
        | SessionSignal::ServiceStopped
        | SessionSignal::ServiceFailed(_) => {}
    })
    .detach();
}

/// 状态栏用只读句柄；`install` 尚未调用时返回 `None`。
pub fn status(cx: &App) -> Option<SharedShutdownStatus> {
    cx.try_global::<ShutdownGlobal>()
        .map(|global| global.status.clone())
}

/// 状态栏 / 通知取消按钮用的请求端口；`install` 尚未调用时返回 `None`。
pub fn shutdown_port(cx: &App) -> Option<ShutdownPort> {
    cx.try_global::<ShutdownGlobal>()
        .map(|global| global.port.clone())
}

fn apply(status: &SharedShutdownStatus, power: PowerStatusDto, cx: &mut App) {
    let previous = status.get();
    let next = shutdown_status(power);
    if previous == next {
        return;
    }
    status.set(next);
    if let Some(downloads) = Desktop::global(cx)
        .main_downloads
        .as_ref()
        .and_then(gpui::WeakEntity::upgrade)
    {
        downloads.update(cx, |_, cx| cx.notify());
    }
    // 倒计时每秒推送一次剩余时间：实时数字只在状态栏刷新，通知只在倒计时开始（或动作变化）时
    // 弹一次——重复 push 同 id 通知会每秒重放入场动画。
    let started = previous.countdown_remaining.is_none() || previous.action != next.action;
    match next.countdown_remaining {
        Some(_) if started => show_countdown(cx, next.action),
        Some(_) => {}
        None => clear_countdown(cx),
    }
}

fn shutdown_status(power: PowerStatusDto) -> ShutdownStatus {
    ShutdownStatus {
        armed_delay: power.armed_delay_secs.map(Duration::from_secs),
        countdown_remaining: power.countdown_remaining_secs.map(Duration::from_secs),
        low_speed: power.low_speed,
        low_speed_elapsed_secs: power.low_speed_elapsed_secs,
        action: power.action,
    }
}

struct ShutdownNote;

fn show_countdown(cx: &mut App, action: PowerAction) {
    let Some(handle) = WindowRegistry::handle(cx, &WindowKey::Main) else {
        return;
    };
    let (notice_key, cancel_key) = match action {
        PowerAction::Shutdown => ("shutdownCountdownNotice", "shutdownCancelButton"),
        PowerAction::Sleep => ("sleepCountdownNotice", "sleepCancelButton"),
        PowerAction::Quit => ("quitCountdownNotice", "quitCancelButton"),
    };
    let translator = Desktop::global(cx).translator.read(cx).clone();
    let message = translator.text(notice_key).to_owned();
    let cancel_label = translator.text(cancel_key).to_owned();
    if let Err(error) = handle.update(cx, |_, window, cx| {
        let note = toast::warning(message)
            .id::<ShutdownNote>()
            .autohide(false)
            .action(move |_, _, _| {
                let cancel_label = cancel_label.clone();
                gpui_component::button::Button::new("shutdown-cancel-button")
                    .label(cancel_label)
                    .on_click(|_, _, cx| {
                        if let Some(port) = shutdown_port(cx) {
                            port(ShutdownRequest::Disarm, cx);
                        }
                    })
            });
        window.push_notification(note, cx);
    }) {
        log::debug!("view or window released before lifecycle update: {error:#}");
    }
}

fn clear_countdown(cx: &mut App) {
    if let Some(handle) = WindowRegistry::handle(cx, &WindowKey::Main)
        && let Err(error) = handle.update(cx, |_, window, cx| {
            window.remove_notification::<ShutdownNote>(cx);
        })
    {
        log::debug!("view or window released before lifecycle update: {error:#}");
    }
}
