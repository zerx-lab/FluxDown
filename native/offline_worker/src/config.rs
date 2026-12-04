//! 配置与节点身份。
//!
//! - `/etc/fluxdown-offline-worker/config.json`：引导脚本写入，只读。
//! - `/var/lib/fluxdown-offline-worker/`：`identity.key`（ed25519 私钥种子，base64，0600）与
//!   `node.json`（join 之后的 `nodeId` / `apiHosts` / 心跳间隔 / 厂商环境，0600）；
//!   `engine/` 与 `tasks/` 是引擎数据目录与任务落盘目录，每次启动都清空重建。

use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::SigningKey;
use rand::Rng as _;
use serde::{Deserialize, Serialize};

use crate::wire::WorkerCloudProfile;

pub const DEFAULT_CONFIG_PATH: &str = "/etc/fluxdown-offline-worker/config.json";
pub const DEFAULT_STATE_DIR: &str = "/var/lib/fluxdown-offline-worker";

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("读取 {path} 失败: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("写入 {path} 失败: {source}")]
    Write {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("解析 {path} 失败: {source}")]
    Parse {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error("{path} 内容无效: {reason}")]
    Invalid { path: PathBuf, reason: String },
}

/// 引导脚本写入的 `config.json`。
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerConfig {
    /// 按顺序尝试（主 -> 备）：`https://host[:port]`，或不带 scheme 的 `host[:port]`（按 https）。
    pub api_hosts: Vec<String>,
    pub join_token: String,
    pub profile: WorkerCloudProfile,
    pub worker_version: String,
    /// 标准 base64 的 32 字节 ed25519 公钥：验 `upgrade` 的签名。
    pub release_pubkey: String,
    /// 并发任务槽位数（缺省按 CPU 核数取 2..=8）。
    #[serde(default)]
    pub slots: Option<u32>,
}

impl WorkerConfig {
    /// # Errors
    /// 文件不可读、不是合法 JSON，或必填内容为空。
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let raw = std::fs::read(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        let config: Self = serde_json::from_slice(&raw).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
        config.validate(path)?;
        Ok(config)
    }

    fn validate(&self, path: &Path) -> Result<(), ConfigError> {
        let invalid = |reason: &str| ConfigError::Invalid {
            path: path.to_path_buf(),
            reason: reason.to_owned(),
        };
        if self.api_hosts.iter().all(|host| host.trim().is_empty()) {
            return Err(invalid("apiHosts 为空"));
        }
        if self.worker_version.trim().is_empty() {
            return Err(invalid("workerVersion 为空"));
        }
        crate::upgrade::parse_release_pubkey(&self.release_pubkey)
            .map_err(|error| invalid(&format!("releasePubkey: {error}")))?;
        Ok(())
    }

    /// 并发任务槽位数。
    #[must_use]
    pub fn slot_count(&self) -> u32 {
        self.slots.unwrap_or_else(|| {
            let cpus = std::thread::available_parallelism().map_or(2, std::num::NonZero::get);
            u32::try_from(cpus).unwrap_or(8).clamp(2, 8)
        })
    }
}

/// join 之后持久化的节点状态。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeState {
    pub node_id: String,
    pub api_hosts: Vec<String>,
    pub heartbeat_secs: u32,
    pub profile: WorkerCloudProfile,
}

/// 状态目录布局。
#[derive(Clone, Debug)]
pub struct StateDirs {
    pub root: PathBuf,
}

impl StateDirs {
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    #[must_use]
    pub fn key_path(&self) -> PathBuf {
        self.root.join("identity.key")
    }

    #[must_use]
    pub fn node_path(&self) -> PathBuf {
        self.root.join("node.json")
    }

    /// 引擎数据目录（SQLite、BT 会话）。
    #[must_use]
    pub fn engine_dir(&self) -> PathBuf {
        self.root.join("engine")
    }

    /// 每个任务一个子目录的落盘根目录。
    #[must_use]
    pub fn tasks_dir(&self) -> PathBuf {
        self.root.join("tasks")
    }

    /// 自升级下载暂存目录。
    #[must_use]
    pub fn upgrade_dir(&self) -> PathBuf {
        self.root.join("upgrade")
    }

    /// 清空并重建引擎数据目录与任务目录：重启后旧租约已被收回，旧数据没有任何用处。
    ///
    /// # Errors
    /// 删除或创建目录失败。
    pub fn reset_work_dirs(&self) -> Result<(), ConfigError> {
        for dir in [self.engine_dir(), self.tasks_dir(), self.upgrade_dir()] {
            match std::fs::remove_dir_all(&dir) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => return Err(ConfigError::Write { path: dir, source }),
            }
            std::fs::create_dir_all(&dir)
                .map_err(|source| ConfigError::Write { path: dir, source })?;
        }
        Ok(())
    }
}

/// 以 0600 原子写入（先写同目录临时文件，再 rename）。
///
/// # Errors
/// 创建目录、写入或改名失败。
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<(), ConfigError> {
    use std::io::Write as _;

    let wrap = |source| ConfigError::Write {
        path: path.to_path_buf(),
        source,
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(wrap)?;
    }
    let tmp = path.with_extension("tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp).map_err(wrap)?;
    file.write_all(bytes).map_err(wrap)?;
    file.sync_all().map_err(wrap)?;
    drop(file);
    std::fs::rename(&tmp, path).map_err(wrap)
}

/// 读取节点私钥；不存在则生成并落盘。
///
/// # Errors
/// 读写失败，或已有文件不是 32 字节种子。
pub fn load_or_create_key(path: &Path) -> Result<SigningKey, ConfigError> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let raw = STANDARD
                .decode(text.trim())
                .map_err(|error| ConfigError::Invalid {
                    path: path.to_path_buf(),
                    reason: error.to_string(),
                })?;
            let seed: [u8; 32] = raw.try_into().map_err(|_| ConfigError::Invalid {
                path: path.to_path_buf(),
                reason: "私钥种子不是 32 字节".to_owned(),
            })?;
            Ok(SigningKey::from_bytes(&seed))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut seed = [0u8; 32];
            rand::rng().fill(&mut seed);
            write_private(path, STANDARD.encode(seed).as_bytes())?;
            Ok(SigningKey::from_bytes(&seed))
        }
        Err(source) => Err(ConfigError::Read {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// 读取 join 后的节点状态；还没 join 过返回 `None`。
///
/// # Errors
/// 文件存在但读不出来 / 解析失败。
pub fn load_node_state(path: &Path) -> Result<Option<NodeState>, ConfigError> {
    match std::fs::read(path) {
        Ok(raw) => serde_json::from_slice(&raw)
            .map(Some)
            .map_err(|source| ConfigError::Parse {
                path: path.to_path_buf(),
                source,
            }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(ConfigError::Read {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// # Errors
/// 序列化或写入失败。
pub fn save_node_state(path: &Path, state: &NodeState) -> Result<(), ConfigError> {
    let raw = serde_json::to_vec_pretty(state).map_err(|source| ConfigError::Parse {
        path: path.to_path_buf(),
        source,
    })?;
    write_private(path, &raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> WorkerCloudProfile {
        WorkerCloudProfile {
            metadata_base: "http://100.100.100.200".to_owned(),
            metadata_token: None,
            instance_id_path: "/latest/meta-data/instance-id".to_owned(),
            spot_notice: None,
            deny_extra: Vec::new(),
            allow_platform: Vec::new(),
        }
    }

    #[test]
    fn key_is_generated_once_and_stable_across_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("identity.key");
        let first = load_or_create_key(&path).unwrap();
        let second = load_or_create_key(&path).unwrap();
        assert_eq!(first.to_bytes(), second.to_bytes());
    }

    #[cfg(unix)]
    #[test]
    fn private_files_are_mode_0600() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("identity.key");
        load_or_create_key(&key_path).unwrap();
        let node_path = dir.path().join("node.json");
        let state = NodeState {
            node_id: "n1".to_owned(),
            api_hosts: vec!["https://a.example".to_owned()],
            heartbeat_secs: 15,
            profile: profile(),
        };
        save_node_state(&node_path, &state).unwrap();
        for path in [&key_path, &node_path] {
            let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{}", path.display());
        }
        assert_eq!(load_node_state(&node_path).unwrap(), Some(state));
    }

    #[test]
    fn corrupt_key_is_rejected_instead_of_regenerated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("identity.key");
        std::fs::write(&path, "AAAA").unwrap();
        assert!(matches!(
            load_or_create_key(&path),
            Err(ConfigError::Invalid { .. })
        ));
    }

    #[test]
    fn config_requires_hosts_and_valid_release_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let good = serde_json::json!({
            "apiHosts": ["https://api.example"],
            "joinToken": "tok",
            "profile": profile(),
            "workerVersion": "1.0.0",
            "releasePubkey": STANDARD.encode([9u8; 32]),
        });
        std::fs::write(&path, good.to_string()).unwrap();
        let config = WorkerConfig::load(&path).unwrap();
        assert_eq!(config.api_hosts, vec!["https://api.example"]);
        assert!(config.slot_count() >= 2);

        let mut bad = good.clone();
        bad["releasePubkey"] = serde_json::json!("not-base64!");
        std::fs::write(&path, bad.to_string()).unwrap();
        assert!(matches!(
            WorkerConfig::load(&path),
            Err(ConfigError::Invalid { .. })
        ));

        let mut empty = good;
        empty["apiHosts"] = serde_json::json!([]);
        std::fs::write(&path, empty.to_string()).unwrap();
        assert!(matches!(
            WorkerConfig::load(&path),
            Err(ConfigError::Invalid { .. })
        ));
    }

    #[test]
    fn configured_slots_win_over_the_cpu_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let config = serde_json::json!({
            "apiHosts": ["https://api.example"],
            "joinToken": "tok",
            "profile": profile(),
            "workerVersion": "1.0.0",
            "releasePubkey": STANDARD.encode([9u8; 32]),
            "slots": 3,
        });
        std::fs::write(&path, config.to_string()).unwrap();
        assert_eq!(WorkerConfig::load(&path).unwrap().slot_count(), 3);
    }

    #[test]
    fn reset_work_dirs_clears_previous_task_data() {
        let dir = tempfile::tempdir().unwrap();
        let state = StateDirs::new(dir.path());
        state.reset_work_dirs().unwrap();
        std::fs::write(state.tasks_dir().join("stale"), b"x").unwrap();
        std::fs::write(state.key_path(), b"keep").unwrap();
        state.reset_work_dirs().unwrap();
        assert!(!state.tasks_dir().join("stale").exists());
        assert!(state.key_path().exists());
    }
}
