//! 插件界面包：把运行某个视图所需的包内文件交给读不到插件目录的客户端（Web、远端主机的桌面端）。
//!
//! - `app`：manifest `nsh.entry` 所在目录的全部文件（`nsh build` 的产物：bundle 与 `assets/`）。
//! - `gpui`：旧的 GPUI Shell 脚本是散装 ES 模块，可相对导入包内任意脚本与图片，因此给出包内
//!   全部界面可用的文件（脚本、JSON、图片），由客户端按 import 链接。
//!
//! 只读普通文件，不跟随符号链接；数量、深度与总大小都有上限。SDK 在打包与市场准入时用同一组
//! 上限拒绝超限的 NSH 界面目录（`packages/plugin-sdk/src/manifest.ts` 的 `checkUiPackages`），
//! 改动须两侧一起改。

use std::path::{Path, PathBuf};

use super::runtime::PluginError;
use crate::model::{PluginInfo, UiEntryDecl};

/// 总字节数上限（原始大小）。
pub const MAX_BYTES: u64 = 4 * 1024 * 1024;
/// 文件数上限。
pub const MAX_FILES: usize = 512;
/// 目录深度上限。
const MAX_DEPTH: usize = 8;
/// `gpui` 模式给出的文件类型。
const SCRIPT_VIEW_EXTENSIONS: &[&str] = &[
    "js", "mjs", "json", "svg", "png", "jpg", "jpeg", "gif", "webp",
];

/// 视图由哪种运行时承载。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiMode {
    /// 插件自带的 NSH 应用。
    App,
    /// GPUI Shell 脚本，由兼容层运行。
    Gpui,
}

impl UiMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::App => "app",
            Self::Gpui => "gpui",
        }
    }
}

#[derive(Debug)]
pub struct UiPackageFile {
    /// `app` 模式相对入口所在目录，`gpui` 模式相对包根；一律 `/` 分隔。
    pub path: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug)]
pub struct UiPackage {
    pub mode: UiMode,
    pub entry: String,
    pub network_hosts: Vec<String>,
    /// 插件是否有 `desktop` 权限。
    pub privileged: bool,
    pub revision: u64,
    pub files: Vec<UiPackageFile>,
}

/// 读取视图的界面包；插件未启用、待授权或视图没有自带界面时报错。
pub async fn load(
    plugins: &[PluginInfo],
    identity: &str,
    view: &str,
) -> Result<UiPackage, PluginError> {
    let info = plugins
        .iter()
        .find(|p| {
            p.identity == identity
                && p.enabled
                && p.load_status == "Loaded"
                && p.consent_pending.is_empty()
                && p.consent_pending_hosts.is_empty()
        })
        .ok_or_else(|| PluginError::Runtime(format!("plugin not available: {identity}")))?;
    let decl = info
        .contributions
        .views
        .iter()
        .find(|v| v.id == view)
        .ok_or_else(|| PluginError::Runtime(format!("view not declared: {view}")))?;
    let (mode, entry): (UiMode, &UiEntryDecl) = match (&decl.nsh, &decl.desktop) {
        (Some(entry), _) => (UiMode::App, entry),
        (None, Some(entry)) => (UiMode::Gpui, entry),
        (None, None) => {
            return Err(PluginError::Runtime(format!(
                "view has no interface files: {view}"
            )));
        }
    };
    let package = info
        .package_dir
        .as_deref()
        .map(PathBuf::from)
        .ok_or_else(|| PluginError::Runtime(format!("plugin has no package: {identity}")))?;
    let (root, entry_path) = match mode {
        UiMode::Gpui => (package, entry.entry.clone()),
        UiMode::App => match entry.entry.rsplit_once('/') {
            Some((dir, file)) => (package.join(dir), file.to_owned()),
            None => (package, entry.entry.clone()),
        },
    };
    let files = tokio::task::spawn_blocking(move || collect(&root, mode))
        .await
        .map_err(|e| PluginError::Runtime(format!("读取界面包失败: {e}")))??;
    Ok(UiPackage {
        mode,
        entry: entry_path,
        network_hosts: entry.network_hosts.clone(),
        privileged: info
            .permissions
            .iter()
            .any(|p| p == super::manifest::PERMISSION_DESKTOP),
        revision: info.package_revision,
        files,
    })
}

fn collect(root: &Path, mode: UiMode) -> Result<Vec<UiPackageFile>, PluginError> {
    let mut files = Vec::new();
    let mut total = 0u64;
    let mut pending = vec![(root.to_path_buf(), String::new(), 0usize)];
    while let Some((dir, prefix, depth)) = pending.pop() {
        let entries = std::fs::read_dir(&dir).map_err(|e| read_error(&dir, &e))?;
        for entry in entries {
            let entry = entry.map_err(|e| read_error(&dir, &e))?;
            let name = entry.file_name();
            let Some(name) = name.to_str().filter(|n| !n.starts_with('.')) else {
                continue;
            };
            // `DirEntry::file_type` 不跟随符号链接：链接既非目录也非普通文件，在此跳过。
            let kind = entry.file_type().map_err(|e| read_error(&dir, &e))?;
            let path = format!("{prefix}{name}");
            if kind.is_dir() {
                if depth + 1 >= MAX_DEPTH {
                    return Err(PluginError::Runtime(format!("界面目录过深: {path}")));
                }
                pending.push((entry.path(), format!("{path}/"), depth + 1));
                continue;
            }
            if !kind.is_file() || (mode == UiMode::Gpui && !is_script_view_file(name)) {
                continue;
            }
            total += entry.metadata().map_err(|e| read_error(&dir, &e))?.len();
            if total > MAX_BYTES || files.len() >= MAX_FILES {
                return Err(PluginError::Runtime(format!(
                    "界面文件超出上限（{MAX_FILES} 个 / {} MiB）",
                    MAX_BYTES / 1024 / 1024
                )));
            }
            let bytes = std::fs::read(entry.path()).map_err(|e| read_error(&entry.path(), &e))?;
            files.push(UiPackageFile { path, bytes });
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

fn is_script_view_file(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| {
        SCRIPT_VIEW_EXTENSIONS
            .iter()
            .any(|known| ext.eq_ignore_ascii_case(known))
    })
}

fn read_error(path: &Path, error: &std::io::Error) -> PluginError {
    PluginError::Runtime(format!("读取 {} 失败: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, body) in [
            ("ui/home/bundle.js", "app"),
            ("ui/home/assets/logo.png", "png"),
            ("ui/panel.js", "panel"),
            ("notes.txt", "secret"),
            (".hidden/x.js", "hidden"),
        ] {
            let file = dir.path().join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, body).unwrap();
        }
        dir
    }

    fn paths(files: &[UiPackageFile]) -> Vec<&str> {
        files.iter().map(|f| f.path.as_str()).collect()
    }

    #[test]
    fn app_view_ships_only_its_own_directory() {
        let dir = tree();
        let files = collect(&dir.path().join("ui/home"), UiMode::App).unwrap();
        assert_eq!(paths(&files), ["assets/logo.png", "bundle.js"]);
    }

    #[test]
    fn script_view_ships_ui_files_without_hidden_or_unknown_ones() {
        let dir = tree();
        let files = collect(dir.path(), UiMode::Gpui).unwrap();
        assert_eq!(
            paths(&files),
            [
                "ui/home/assets/logo.png",
                "ui/home/bundle.js",
                "ui/panel.js"
            ]
        );
    }

    #[test]
    fn oversized_package_is_rejected() {
        let dir = tree();
        let big = std::fs::File::create(dir.path().join("ui/home/big.js")).unwrap();
        big.set_len(MAX_BYTES + 1).unwrap();
        assert!(collect(&dir.path().join("ui/home"), UiMode::App).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_never_leave_the_package() {
        let dir = tree();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("key.js"), "key").unwrap();
        let home = dir.path().join("ui/home");
        std::os::unix::fs::symlink(outside.path().join("key.js"), home.join("key.js")).unwrap();
        std::os::unix::fs::symlink(outside.path(), home.join("dir")).unwrap();
        let files = collect(&home, UiMode::App).unwrap();
        assert_eq!(paths(&files), ["assets/logo.png", "bundle.js"]);
    }
}
