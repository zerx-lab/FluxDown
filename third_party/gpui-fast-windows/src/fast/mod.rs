// Modified by Longbridge for gpui-fast.
//! Everything gpui-fast adds to the Windows platform lives under this module.
//!
//! The rest of this crate is kept as close to upstream GPUI (Zed's
//! `crates/gpui_windows`) as possible, so that pulling in upstream changes
//! stays a matter of merging rather than of rewriting. Upstream files only
//! *call into* this module: a field holding this module's state, a line
//! forwarding a call to it. The logic itself is written here, one file per
//! topic.

pub(crate) mod app_borrow;
pub(crate) mod backdrop;
pub(crate) mod caption_buttons;
pub(crate) mod class_names;
pub(crate) mod composition;
pub(crate) mod device_recovery;
pub(crate) mod device_wake;
pub(crate) mod drop_target_helper;
pub(crate) mod font_fallback;
pub(crate) mod frame_schedule;
pub(crate) mod initial_placement;
pub(crate) mod minimize_restore;
#[cfg(test)]
pub(crate) mod native_tests;
pub(crate) mod page_wheel;
pub(crate) mod pointer_exit;
pub(crate) mod popup_host;
pub(crate) mod resize_background;
pub(crate) mod synthetic_italic;
pub(crate) mod teardown;
pub(crate) mod text_format_cache;
pub(crate) mod winrt_factory;
