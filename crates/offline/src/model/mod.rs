//! 离线下载页的纯逻辑：来源分类、阶段语义、格式化、列表合并、实时进度、文件树、取回与新建汇总。
//! 不依赖 GPUI，全部可单测。

pub(crate) mod create;
pub(crate) mod errors;
pub(crate) mod fetch;
pub(crate) mod format;
pub(crate) mod icon;
pub(crate) mod layout;
pub(crate) mod list;
pub(crate) mod phase;
pub(crate) mod progress;
pub(crate) mod selection;
pub(crate) mod source;
pub(crate) mod text;
pub(crate) mod torrent;
pub(crate) mod tree;
