//! BT 各模块共用的句柄类型与路径检查。

use librqbit::ManagedTorrent;
use std::path::Path;
use std::sync::Arc;

/// Alias for librqbit's `BtHandle` (`Arc<ManagedTorrent>`).
/// The upstream type is not re-exported, so we define it locally.
pub type BtHandle = Arc<ManagedTorrent>;

/// 种子内文件相对路径是否可安全落盘：非空、仅 `Normal` 组件。
/// `windows_rules` 额外拒绝组件内的 `:`（盘符前缀 / ADS）、控制字符与
/// 设备保留名——这些在 Windows 上会改写基路径或落到设备，而在其他平台
/// 是合法文件名，故不对非 Windows 强加。
pub(crate) fn torrent_relative_path_is_safe(rel: &Path, windows_rules: bool) -> bool {
    use std::path::Component;
    if rel.as_os_str().is_empty() || rel.is_absolute() {
        return false;
    }
    rel.components().all(|c| {
        let Component::Normal(part) = c else {
            return false;
        };
        if !windows_rules {
            return true;
        }
        let Some(name) = part.to_str() else {
            return false;
        };
        if name.contains(':') || name.chars().any(|ch| ch.is_control()) {
            return false;
        }
        let stem = name.split('.').next().unwrap_or(name).trim_end();
        let upper = stem.to_ascii_uppercase();
        !(matches!(
            upper.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || ((upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.len() == 4
            && upper.as_bytes()[3].is_ascii_digit()
            && upper.as_bytes()[3] != b'0'))
    })
}
