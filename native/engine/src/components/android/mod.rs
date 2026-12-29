//! 在 Android 上运行外部组件。iOS 不允许应用启动别的程序，没有对应实现。
//!
//! Android 10 起，应用不能直接执行自己数据目录里的文件，但可以让系统链接器加载它
//! （`/system/bin/linker64 <程序>`）；更早的系统可以直接执行，链接器反而不支持这种用法。
//! 组件的动态库随程序放在旁边，靠 `LD_LIBRARY_PATH` 找到。
//!
//! 目录（`<data_dir>/bin`）：
//! - `ffmpeg`、`ffprobe`，动态库在 `ffmpeg-lib/`
//! - `yt-dlp`：官方与平台无关的 zipapp，由 `python/python3` 运行；`python/qjs` 是它解 YouTube
//!   签名要用的 JS 运行时，两者的动态库与标准库在 `python/usr/`

#[cfg(feature = "components")]
mod elf;
#[cfg(feature = "components")]
pub(super) mod install;

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// FFmpeg 的动态库目录名。
const FFMPEG_LIB_DIR: &str = "ffmpeg-lib";
/// Python 运行时目录名。
const PYTHON_DIR: &str = "python";
const PYTHON_BINARY: &str = "python3";
const QUICKJS_BINARY: &str = "qjs";
/// 先让 Python 里启动的子进程（ffmpeg、qjs）也走链接器，再运行 yt-dlp。
const BOOTSTRAP: &str = include_str!("bootstrap.py");

/// 系统链接器；`None` 表示这个系统可以直接执行数据目录里的文件。
#[cfg(target_os = "android")]
static LINKER: std::sync::LazyLock<Option<&'static Path>> = std::sync::LazyLock::new(|| {
    // 这个目录从 Android 10 开始有，与禁止直接执行、链接器支持直接启动程序是同一个版本。
    Path::new("/apex/com.android.runtime")
        .exists()
        .then_some(Path::new(if cfg!(target_pointer_width = "64") {
            "/system/bin/linker64"
        } else {
            "/system/bin/linker"
        }))
});

/// 启动一个组件所需的程序、参数与环境变量。
struct Launch {
    program: PathBuf,
    args: Vec<OsString>,
    env: Vec<(&'static str, OsString)>,
}

fn launch(tool: &Path, linker: Option<&Path>) -> Launch {
    let Some(dir) = tool.parent().filter(|_| tool.is_absolute()) else {
        // 只有名字：没有安装，交给系统报「找不到」。
        return Launch {
            program: tool.to_path_buf(),
            args: Vec::new(),
            env: Vec::new(),
        };
    };
    let is_ytdlp = tool
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("yt-dlp"));
    let (binary, args, env) = if is_ytdlp {
        python_launch(tool, dir, linker)
    } else {
        let libraries = dir.join(FFMPEG_LIB_DIR).into_os_string();
        (
            tool.to_path_buf(),
            Vec::new(),
            vec![("LD_LIBRARY_PATH", libraries)],
        )
    };
    match linker {
        Some(linker) => Launch {
            program: linker.to_path_buf(),
            args: std::iter::once(binary.into_os_string())
                .chain(args)
                .collect(),
            env,
        },
        None => Launch {
            program: binary,
            args,
            env,
        },
    }
}

fn python_launch(
    ytdlp: &Path,
    dir: &Path,
    linker: Option<&Path>,
) -> (PathBuf, Vec<OsString>, Vec<(&'static str, OsString)>) {
    let runtime = dir.join(PYTHON_DIR);
    let prefix = runtime.join("usr");
    let mut path = runtime.clone().into_os_string();
    if let Some(inherited) = std::env::var_os("PATH") {
        path.push(":");
        path.push(inherited);
    }
    let mut env = vec![
        ("LD_LIBRARY_PATH", prefix.join("lib").into_os_string()),
        ("PYTHONHOME", prefix.clone().into_os_string()),
        // 应用进程没有可写的 HOME。
        ("HOME", runtime.clone().into_os_string()),
        (
            "SSL_CERT_FILE",
            prefix.join("etc/tls/cert.pem").into_os_string(),
        ),
        ("PATH", path),
        ("FLUXDOWN_BIN", dir.as_os_str().to_owned()),
        (
            "FLUXDOWN_FFMPEG_LIB",
            dir.join(FFMPEG_LIB_DIR).into_os_string(),
        ),
    ];
    if let Some(linker) = linker {
        env.push(("FLUXDOWN_LINKER", linker.as_os_str().to_owned()));
    }
    // `-P`：不从当前目录导入模块。那是插件可写的工作区，否则同名文件会被当成标准库执行。
    let args = vec![
        "-P".into(),
        "-c".into(),
        BOOTSTRAP.into(),
        ytdlp.as_os_str().to_owned(),
    ];
    (runtime.join(PYTHON_BINARY), args, env)
}

/// 运行组件 `tool`（ffmpeg / ffprobe / yt-dlp 的绝对路径）的命令，调用方接着加参数。
#[cfg(target_os = "android")]
pub(crate) fn command(tool: &Path) -> tokio::process::Command {
    let launch = launch(tool, *LINKER);
    let mut cmd = tokio::process::Command::new(launch.program);
    cmd.args(launch.args).envs(launch.env);
    cmd
}

/// 随 yt-dlp 安装的 JS 运行时，写成 `--js-runtimes` 的取值。
#[cfg(any(all(target_os = "android", feature = "plugins"), test))]
pub(crate) fn js_runtime(ytdlp: &Path) -> Option<OsString> {
    let binary = ytdlp.parent()?.join(PYTHON_DIR).join(QUICKJS_BINARY);
    binary.is_file().then(|| {
        let mut value = OsString::from("quickjs:");
        value.push(binary);
        value
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // `/data/…` 在 Windows 上不是绝对路径，断言它的用例只在 unix 上有意义。
    #[cfg(unix)]
    fn env<'a>(launch: &'a Launch, key: &str) -> Option<&'a OsString> {
        launch
            .env
            .iter()
            .find_map(|(name, value)| (*name == key).then_some(value))
    }

    #[cfg(unix)]
    #[test]
    fn ffmpeg_runs_through_the_linker_with_its_own_libraries() {
        let linker = Path::new("/system/bin/linker64");
        let started = launch(Path::new("/data/x/bin/ffmpeg"), Some(linker));
        assert_eq!(started.program, linker);
        assert_eq!(started.args, ["/data/x/bin/ffmpeg"]);
        assert_eq!(
            env(&started, "LD_LIBRARY_PATH"),
            Some(&"/data/x/bin/ffmpeg-lib".into())
        );
    }

    #[cfg(unix)]
    #[test]
    fn older_android_executes_the_binary_directly() {
        let started = launch(Path::new("/data/x/bin/ffprobe"), None);
        assert_eq!(started.program, Path::new("/data/x/bin/ffprobe"));
        assert!(started.args.is_empty());
        let ytdlp = launch(Path::new("/data/x/bin/yt-dlp"), None);
        assert_eq!(ytdlp.program, Path::new("/data/x/bin/python/python3"));
        assert_eq!(env(&ytdlp, "FLUXDOWN_LINKER"), None);
    }

    /// 安装时先以临时名探版，也要由 Python 运行。
    #[cfg(unix)]
    #[test]
    fn ytdlp_and_its_download_run_in_python() {
        for name in ["yt-dlp", "yt-dlp.download"] {
            let tool = Path::new("/data/x/bin").join(name);
            let started = launch(&tool, Some(Path::new("/system/bin/linker64")));
            assert_eq!(
                started.args.first(),
                Some(&"/data/x/bin/python/python3".into())
            );
            assert_eq!(started.args.last(), Some(&tool.into_os_string()));
            // 工作目录由插件写入，不能从那里导入模块。
            assert!(started.args.contains(&"-P".into()));
            assert_eq!(
                env(&started, "PYTHONHOME"),
                Some(&"/data/x/bin/python/usr".into())
            );
        }
    }

    #[test]
    fn a_bare_name_is_left_to_the_system() {
        let started = launch(Path::new("ffmpeg"), Some(Path::new("/system/bin/linker64")));
        assert_eq!(started.program, Path::new("ffmpeg"));
        assert!(started.args.is_empty());
        assert!(started.env.is_empty());
    }

    #[test]
    fn js_runtime_needs_the_installed_binary() {
        assert_eq!(js_runtime(Path::new("/nonexistent/bin/yt-dlp")), None);
    }
}
