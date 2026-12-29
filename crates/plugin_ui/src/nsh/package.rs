//! 取得插件 NSH 应用的文件：一律经 `daemon.plugin.ui.package`（授权在那里检查）。本机插件
//! 目录里就是同一份时直接用它；否则（连着远端主机）写进本机缓存目录供 `asset:/` 使用。

use std::{
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use base64::Engine as _;
use fluxdown_protocol::{PluginUiPackageDto, PluginUiPackageParams, method};
use gpui::AsyncApp;

use crate::{PluginUiPort, PluginWindowSpec, portable::error_text};

/// 可以运行的应用：代码与其所在目录。
pub(super) struct LoadedApp {
    pub code: String,
    /// `nsh build` 输出目录里的 `assets/`。
    pub assets: PathBuf,
    /// 运行的就是本机插件目录里的文件。为 `false` 时代码来自远端主机，用户只在那台主机上授权过。
    pub local: bool,
}

pub(super) async fn load(
    spec: PluginWindowSpec,
    port: Arc<dyn PluginUiPort>,
    cache_dir: PathBuf,
    cx: &AsyncApp,
) -> Result<LoadedApp, String> {
    let installed = spec.package_dir.join(&spec.entry.entry);
    let params = serde_json::to_value(PluginUiPackageParams {
        identity: spec.identity,
        view: spec.view_id,
    })
    .map_err(|error| error.to_string())?;
    let reply = port
        .call(method::DAEMON_PLUGIN_UI_PACKAGE.to_owned(), params)
        .await
        .map_err(|error| error_text(&error))?;
    let package: PluginUiPackageDto =
        serde_json::from_value(reply).map_err(|error| error.to_string())?;
    cx.background_executor()
        .spawn(async move {
            if is_installed_here(&package, &installed) {
                return read_app(&installed, true);
            }
            let entry = unpack(&package, &cache_dir)?;
            read_app(&entry, false)
        })
        .await
}

/// 连着远端主机时本机可能有同路径的另一份插件，所以比对入口内容，不只看文件是否存在。
pub(super) fn is_installed_here(package: &PluginUiPackageDto, installed: &Path) -> bool {
    let entry = package
        .files
        .iter()
        .find(|file| file.path == package.entry && file.encoding == "utf8");
    match (entry, std::fs::read(installed)) {
        (Some(entry), Ok(bytes)) => entry.data.as_bytes() == bytes,
        _ => false,
    }
}

fn read_app(entry: &Path, local: bool) -> Result<LoadedApp, String> {
    let code =
        std::fs::read_to_string(entry).map_err(|error| format!("{}: {error}", entry.display()))?;
    let assets = entry
        .parent()
        .map(|dir| dir.join("assets"))
        .unwrap_or_default();
    Ok(LoadedApp {
        code,
        assets,
        local,
    })
}

/// 把界面包写进 `dir`（先清空旧内容），返回入口文件路径。
pub(super) fn unpack(package: &PluginUiPackageDto, dir: &Path) -> Result<PathBuf, String> {
    let entry = safe_join(dir, &package.entry)?;
    let mut files = Vec::with_capacity(package.files.len());
    for file in &package.files {
        let bytes = match file.encoding.as_str() {
            "utf8" => file.data.as_bytes().to_vec(),
            "base64" => base64::engine::general_purpose::STANDARD
                .decode(&file.data)
                .map_err(|error| format!("{}: {error}", file.path))?,
            other => return Err(format!("{}: unknown encoding {other}", file.path)),
        };
        files.push((safe_join(dir, &file.path)?, bytes));
    }
    match std::fs::remove_dir_all(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("{}: {error}", dir.display())),
    }
    for (path, bytes) in files {
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&path, bytes));
        written.map_err(|error| format!("{}: {error}", path.display()))?;
    }
    Ok(entry)
}

/// 路径来自远端主机：只接受普通的相对路径，不得离开 `dir`。
fn safe_join(dir: &Path, relative: &str) -> Result<PathBuf, String> {
    let path = Path::new(relative);
    if relative.is_empty()
        || relative.contains(['\\', ':', '\0'])
        || !path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(format!("unsafe path in plugin UI package: {relative}"));
    }
    Ok(dir.join(path))
}
