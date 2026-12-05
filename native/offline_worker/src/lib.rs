//! FluxCloud 离线下载节点 worker：复用 `fluxdown_engine` 取源，边下边传到对象存储。
//!
//! 与云端的契约（节点 API、签名串、租约语义）见 FluxCloud `offline/node_auth.rs` 与
//! `routes/offline_node_*.rs`，本 crate 的 [`wire`] 与 [`sign`] 是它们在 worker 侧的镜像。

pub mod api;
pub mod config;
pub mod domain_probe;
pub mod engine_host;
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
