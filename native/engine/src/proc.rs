//! 进程级跨平台辅助：子进程生成与文件描述符软限制。
//!
//! 引擎会拉起若干**控制台子进程**（ffmpeg / ffprobe / yt-dlp / tar，以及组件
//! 版本探测 `-version` / `--version`）。在 Windows 上，若不显式设置
//! `CREATE_NO_WINDOW`，每次拉起都会闪现一个黑色控制台窗口——打开设置「组件」
//! 页做版本探测时尤其高频、肉眼可见。
//!
//! 因此引擎内所有经 [`tokio::process::Command`] 拉起控制台程序的调用点都
//! **必须**先经 [`no_console_window`] 处理，切勿直接 `.spawn()` / `.output()`。

#[cfg(feature = "bt")]
use crate::logger::log_info;

/// 守卫：没有正常结束就丢弃（超时、取消）时，连同它启动的程序一起结束子进程。
///
/// `kill_on_drop` 只结束直接子进程，而官方 yt-dlp 是 PyInstaller 单文件包，外层进程会再启动
/// 真正的 yt-dlp，后者又启动 ffmpeg。结束时外层必须还在（`taskkill` 靠它找到其余进程），所以
/// 守卫要在 `Child` 之后声明，先于它丢弃。
#[cfg(feature = "plugins")]
pub(crate) struct ProcessTree(Option<u32>);

#[cfg(feature = "plugins")]
impl ProcessTree {
    /// 启动前调用：Unix 上放进自己的进程组。
    pub(crate) fn isolate(cmd: &mut tokio::process::Command) {
        #[cfg(unix)]
        cmd.process_group(0);
        #[cfg(not(unix))]
        let _ = cmd;
    }

    /// `pid` = 刚启动的子进程的 `Child::id()`。
    pub(crate) fn new(pid: Option<u32>) -> Self {
        Self(pid)
    }

    /// 子进程已自行结束。
    pub(crate) fn exited(mut self) {
        self.0 = None;
    }
}

#[cfg(feature = "plugins")]
impl Drop for ProcessTree {
    fn drop(&mut self) {
        let Some(pid) = self.0 else { return };
        // `kill` 用 shell 内建的：精简的容器镜像里没有单独的程序。
        #[cfg(unix)]
        let mut cmd = {
            let mut cmd = std::process::Command::new("sh");
            cmd.args(["-c", &format!("kill -s KILL -- -{pid}")]);
            cmd
        };
        #[cfg(windows)]
        let mut cmd = {
            use std::os::windows::process::CommandExt as _;
            let mut cmd = std::process::Command::new("taskkill");
            cmd.args(["/T", "/F", "/PID", &pid.to_string()]);
            cmd.creation_flags(CREATE_NO_WINDOW);
            cmd
        };
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        // 退出码不为 0 表示已经没有进程可结束。
        if let Err(error) = cmd.status() {
            crate::logger::report_warning("proc", "kill_process_tree", &error);
        }
    }
}

/// `CREATE_NO_WINDOW`：不为控制台子进程分配/闪现窗口。
#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 进程级只提升一次 `RLIMIT_NOFILE` 软限制（至硬限制）。
///
/// BT（每文件 / 每 peer 常驻 FD）与高线程 HTTP 任务（单任务最多 512 条连接）
/// 都会撞 Linux 默认 1024 / macOS GUI 默认 256 的软限制，EMFILE 会连带拖垮同进程
/// 的 SQLite 与其他下载。失败（硬限制更低等）只记日志，不影响下载继续。
///
/// 提升动作由 librqbit 提供（内部用 `rlimit`）；没有 `bt` feature 的构建不链接
/// librqbit，也没有其它直接依赖或 std API 能不借 `unsafe` 完成 `setrlimit`，
/// 故此时为空操作（沿用系统默认软限制）。
#[cfg(feature = "bt")]
pub(crate) fn raise_nofile_limit_once() {
    static NOFILE_LIMIT_ONCE: std::sync::Once = std::sync::Once::new();
    NOFILE_LIMIT_ONCE.call_once(|| match librqbit::try_increase_nofile_limit() {
        Ok(limit) => log_info!("[proc] RLIMIT_NOFILE soft limit raised to {limit}"),
        Err(e) => log_info!("[proc] failed to raise RLIMIT_NOFILE: {e:#}"),
    });
}

/// 无 `bt` feature 时的空操作，见上方说明。
#[cfg(not(feature = "bt"))]
pub(crate) fn raise_nofile_limit_once() {}

/// 为控制台子进程设置 Windows `CREATE_NO_WINDOW`，避免闪现黑色控制台窗口。
///
/// GUI 子系统的可执行程序不受此标志影响；非 Windows 平台为空操作。
/// 引擎内所有拉起外部控制台程序（ffmpeg/ffprobe/yt-dlp/tar/版本探测）的
/// [`tokio::process::Command`] **必须**先经此函数处理，否则会在 Windows 上闪窗。
pub(crate) fn no_console_window(cmd: &mut tokio::process::Command) {
    #[cfg(target_os = "windows")]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = cmd;
    }
}
