//! FluxDown 下载核心进程的应用边界。
//!
//! 本 crate 只承载本地下载、任务管理与下载功能装配；账户、云同步和 UI 状态属于
//! `fluxdown_agent` 或具体客户端。

/// 进程内嵌入本服务的宿主建运行时用的线程栈大小。
pub use fluxdown_engine::WORKER_STACK_SIZE;

pub mod actor;
pub mod blob_store;
pub mod community;
pub mod config;
mod directory_check;
mod disk_free;
mod doctor_probe;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod drop_folder;
pub mod event_hub;
mod event_pump;
pub mod http;
pub mod log_redact;
#[cfg(feature = "plugins")]
pub mod plugin_port;
pub mod plugin_views;
pub mod private_fs;
pub mod rpc;
pub mod runtime;
pub mod selection;
pub mod service;
#[cfg(feature = "bt")]
mod torrent_import;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod watch_backoff;
#[cfg(windows)]
#[path = "../../windows_acl.rs"]
mod windows_acl;

use fluxdown_protocol::{ServiceHello, ServiceRole};

/// 下载核心进程名。
pub const SERVICE_NAME: &str = "fluxdownd";

/// 返回下载核心用于协议协商的稳定身份。
#[must_use]
pub fn service_hello(instance_id: impl Into<String>, capabilities: Vec<String>) -> ServiceHello {
    ServiceHello::new(
        ServiceRole::Daemon,
        SERVICE_NAME,
        fluxdown_protocol::APP_VERSION,
        instance_id,
        capabilities,
    )
}

/// Active in-process Android engine log directory, including runtime fallback.
#[cfg(target_os = "android")]
pub fn active_android_log_dir() -> Option<&'static std::path::Path> {
    fluxdown_engine::logger::active_android_log_dir()
}

#[cfg(target_os = "android")]
pub use fluxdown_engine::logger::write_embedded_event as write_android_engine_event;

#[cfg(test)]
mod tests {
    use fluxdown_protocol::{PROTOCOL_VERSION, ServiceRole};

    use super::{SERVICE_NAME, service_hello};

    #[test]
    fn identifies_as_download_daemon() {
        let hello = service_hello("daemon-instance", Vec::new());

        assert_eq!(hello.role, ServiceRole::Daemon);
        assert_eq!(hello.service_name, SERVICE_NAME);
        assert_eq!(hello.service_version, fluxdown_protocol::APP_VERSION);
        assert_eq!(hello.protocol_version, PROTOCOL_VERSION);
        assert_eq!(hello.instance_id, "daemon-instance");
    }
}
