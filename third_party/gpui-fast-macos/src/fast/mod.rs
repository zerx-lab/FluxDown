// Modified by Longbridge for gpui-fast.
//! Everything gpui-fast adds to the macOS platform lives under this module.
//!
//! The rest of this crate is kept as close to upstream GPUI (Zed's
//! `crates/gpui_macos`) as possible, so that pulling in upstream changes stays
//! a matter of merging rather than of rewriting. Upstream files only *call
//! into* this module: a field holding this module's state, a line forwarding a
//! call to it. The logic itself — data structures, algorithms, bookkeeping,
//! tests — is written here, one file per topic.

pub(crate) mod anchored_popup;
pub(crate) mod composition;
pub(crate) mod display_link_idle;
pub(crate) mod ime_key;
pub(crate) mod marked_text;
pub(crate) mod menu;
pub(crate) mod missed_present;
pub(crate) mod popup_host;
pub(crate) mod restart;
