//! FluxCloud 离线下载节点 worker：HTTP 来源自己按片取、BT 来源经 `fluxdown_engine` 的窗口会话取，边下边传到
//! 对象存储，本地盘只是有界窗口。
//!
//! 与云端的契约（节点 API、签名串、租约语义）见 FluxCloud `offline/node_auth.rs` 与
//! `routes/offline_node_*.rs`，本 crate 的 [`wire`] 与 [`sign`] 是它们在 worker 侧的镜像。

pub mod api;
pub mod bt_match;
pub mod bt_relay;
pub mod config;
pub mod content_match;
pub mod domain_probe;
pub mod fetch;
pub mod fileio;
pub mod http_source;
pub mod ledger;
pub mod metadata;
pub mod parts;
pub mod probe;
pub mod relay;
pub mod sign;
pub mod socks;
pub mod source;
pub mod source_request;
pub mod ssrf;
pub mod sysinfo;
pub mod upgrade;
pub mod uploader;
pub mod wire;
pub mod worker;
