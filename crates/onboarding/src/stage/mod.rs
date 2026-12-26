//! 引导的舞台：背景垂幕、粒子图形、开场大字与前景火花。
//!
//! 每层是一个独立视图：gpui-fast 的动画帧只重建请求帧的那个视图，粒子停稳后背景继续呼吸也不会
//! 重画几千颗圆点。

pub(crate) mod dot;
pub(crate) mod drape;
pub(crate) mod field;
pub(crate) mod glyph;
pub(crate) mod sparks;
pub(crate) mod title;
