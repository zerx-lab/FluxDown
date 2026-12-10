//! 游戏模式的只读状态投影与宿主切换端口（状态机与系统负载采样归 agent）。

use std::cell::Cell;
use std::rc::Rc;

use fluxdown_protocol::GameModeStatusDto;

/// 宿主注入的游戏模式只读投影句柄。
pub type SharedGameModeStatus = Rc<Cell<GameModeStatusDto>>;

/// 状态栏发起手动开启 / 关闭 / 恢复自动的端口。
///
/// - `Some(true)`：强制开启游戏模式
/// - `Some(false)`：暂停自动触发并关闭游戏模式
/// - `None`：清除手动覆盖，恢复自动检测
pub type GameModePort = Rc<dyn Fn(Option<bool>, &mut gpui::App)>;
