//! 游戏模式的界面侧投影：状态机与系统负载采样归 agent，这里只同步快照/事件并转发手动切换请求。

use std::cell::Cell;
use std::rc::Rc;

use fluxdown_protocol::{
    AgentEvent, GameModeSetManualParams, GameModeStatusDto, ServiceEvent, method,
};
use fluxdown_ui_components::toast;
use fluxdown_ui_downloads::{GameModePort, SharedGameModeStatus};
use gpui::{App, Global};
use gpui_component::WindowExt as _;
use serde_json::Value;

use crate::app::Desktop;
use crate::session::{SessionSignal, agent_body};
use crate::windows::{WindowKey, WindowRegistry};

struct GameModeGlobal {
    status: SharedGameModeStatus,
    port: GameModePort,
}

impl Global for GameModeGlobal {}

/// 安装游戏模式投影：跟随会话快照 / `GameModeChanged` 更新状态并刷新主窗口。
pub fn install(cx: &mut App) {
    if cx.has_global::<GameModeGlobal>() {
        return;
    }
    let status: SharedGameModeStatus = Rc::new(Cell::new(GameModeStatusDto::default()));
    let client = Desktop::global(cx).client.clone();
    let port: GameModePort = Rc::new(move |active, cx| {
        let call = client.call::<GameModeSetManualParams, Value>(
            method::AGENT_GAME_MODE_SET_MANUAL,
            Some(GameModeSetManualParams { active }),
        );
        cx.spawn(async move |cx| {
            let Err(error) = call.await else {
                return;
            };
            log::warn!("game mode manual request failed: {:?}", error.code);
            cx.update(|cx| {
                let Some(handle) = WindowRegistry::handle(cx, &WindowKey::Main) else {
                    return;
                };
                let message = Desktop::global(cx)
                    .translator
                    .read(cx)
                    .text("localServiceActionFailed")
                    .to_owned();
                if let Err(error) = handle.update(cx, |_, window, cx| {
                    window.push_notification(toast::error(message), cx);
                }) {
                    log::debug!("game mode failure notification window released: {error:#}");
                }
            });
        })
        .detach();
    });
    cx.set_global(GameModeGlobal {
        status: status.clone(),
        port,
    });
    let session = Desktop::global(cx).session.clone();
    if let Some(game_mode) = session.read(cx).agent_snapshot().map(|body| body.game_mode) {
        apply(&status, game_mode, cx);
    }
    cx.subscribe(&session, move |_, signal, cx| match signal {
        SessionSignal::Snapshot(snapshot, _) => {
            if let Some(body) = agent_body(snapshot) {
                apply(&status, body.game_mode, cx);
            }
        }
        SessionSignal::Event(frame) => {
            if let ServiceEvent::Agent(AgentEvent::GameModeChanged(game_mode)) = &frame.event {
                apply(&status, *game_mode, cx);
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
pub fn status(cx: &App) -> Option<SharedGameModeStatus> {
    cx.try_global::<GameModeGlobal>()
        .map(|global| global.status.clone())
}

/// 状态栏用的手动切换端口；`install` 尚未调用时返回 `None`。
pub fn port(cx: &App) -> Option<GameModePort> {
    cx.try_global::<GameModeGlobal>()
        .map(|global| global.port.clone())
}

fn apply(status: &SharedGameModeStatus, next: GameModeStatusDto, cx: &mut App) {
    if status.get() == next {
        return;
    }
    status.set(next);
    if let Some(handle) = WindowRegistry::handle(cx, &WindowKey::Main)
        && let Err(error) = handle.update(cx, |_, window, _| window.refresh())
    {
        log::debug!("game mode main window refresh skipped: {error:#}");
    }
}
