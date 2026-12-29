//! 用户自定义的「文件管理器命令」（设备本地偏好 [`REVEAL_FILE_CMD_PREF`]）：占位符展开与拉起。
//!
//! 命令直接启动，不经 shell：文件名来自远端服务器，不能让其中的引号 / `$()` / `&` 被解释。
//! 占位符 `{path}` = 当前路径，`{dir}` = 所在目录（目录场景为其自身），含空格时用户不必加引号；
//! 已写在引号里（如 Total Commander 的 `/R="{path}"`）同样有效。

use std::path::Path;
use std::process::{Command, Stdio};

/// 设置页「文件管理器命令」的偏好键；空白 = 使用平台默认。
pub(crate) const REVEAL_FILE_CMD_PREF: &str = "reveal_file_cmd";

/// 用户设置的命令。从已落盘的 agent 状态读取：Windows 打开文件夹的一次性进程与系统通知回调
/// 都没有内存中的 agent 状态，各入口走同一来源才不会漏掉设置。`data_dir` 为 `None` 时按本进程的
/// 环境推断；由系统拉起的进程不继承 agent 的环境变量，须传入 agent 登记的目录。
pub(super) fn configured(data_dir: Option<&Path>) -> Option<String> {
    let resolved;
    let data_dir = match data_dir {
        Some(dir) => dir,
        None => match crate::runtime::resolve_agent_data_dir() {
            Ok(dir) => {
                resolved = dir;
                resolved.as_path()
            }
            Err(error) => {
                tracing::warn!(%error, "could not locate the file manager setting");
                return None;
            }
        },
    };
    crate::state::persisted_text_preference(data_dir, REVEAL_FILE_CMD_PREF)
        .filter(|command| !command.trim().is_empty())
}

/// 用自定义命令打开目录 / 定位文件。只报告「没有启动」，不等待文件管理器退出。
pub(super) fn launch(template: &str, path: &Path) -> std::io::Result<()> {
    let dir = if path.is_dir() {
        path
    } else {
        path.parent().unwrap_or(path)
    };
    let mut command = command(template, &path.to_string_lossy(), &dir.to_string_lossy())
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "the file manager command is incomplete, or is a batch file that cannot take this path",
            )
        })?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    super::detach_from_agent(&mut command);
    let mut child = command.spawn()?;
    // 回收子进程，常驻 agent 不积累僵尸进程。文件管理器已启动，回收线程建不起来不算失败。
    if let Err(error) = std::thread::Builder::new()
        .name("fluxdown-file-manager".to_owned())
        .spawn(move || match child.wait() {
            // 有些文件管理器正常使用也返回非零码：只记录，不据此改用系统默认。
            Ok(status) if !status.success() => {
                tracing::warn!(%status, "custom file manager exited unsuccessfully");
            }
            Ok(status) => tracing::debug!(%status, "custom file manager exited"),
            Err(error) => tracing::warn!(%error, "failed to reap the custom file manager"),
        })
    {
        tracing::warn!(%error, "could not start the file manager reaper");
    }
    Ok(())
}

#[cfg(not(windows))]
fn command(template: &str, path: &str, dir: &str) -> Option<Command> {
    let mut arguments = split_arguments(template, path, dir)?.into_iter();
    let mut command = Command::new(arguments.next()?);
    command.args(arguments);
    Some(command)
}

/// Windows 程序各自解析命令行，`/R="D:\a b"`、`/select,"D:\a b"` 的引号位置有意义：参数部分按
/// 用户所写原样传递，不能经 std 重新加引号。
#[cfg(windows)]
fn command(template: &str, path: &str, dir: &str) -> Option<Command> {
    use std::os::windows::process::CommandExt as _;

    let (program, arguments) = split_command_line(template, path, dir)?;
    let mut command = Command::new(program);
    command.raw_arg(arguments);
    Some(command)
}

/// `text` 以占位符开头时返回其值与余下文本。逐个展开，路径自身含 `{dir}` 时不会被二次替换。
fn placeholder<'a>(text: &'a str, path: &'a str, dir: &'a str) -> Option<(&'a str, &'a str)> {
    [("{path}", path), ("{dir}", dir)]
        .into_iter()
        .find_map(|(name, value)| Some((value, text.strip_prefix(name)?)))
}

/// 按空白拆成参数并展开占位符；单 / 双引号内与反斜杠后的空白保留。引号未闭合时返回 `None`。
#[cfg(any(not(windows), test))]
fn split_arguments(template: &str, path: &str, dir: &str) -> Option<Vec<String>> {
    let mut arguments = Vec::new();
    let mut current: Option<String> = None;
    let mut quote = None;
    let mut rest = template.chars();
    loop {
        if let Some((value, tail)) = placeholder(rest.as_str(), path, dir) {
            current.get_or_insert_default().push_str(value);
            rest = tail.chars();
            continue;
        }
        let Some(c) = rest.next() else { break };
        match quote {
            Some(open) if c == open => quote = None,
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                current.get_or_insert_default();
            }
            None if c == '\\' => current.get_or_insert_default().push(rest.next()?),
            None if c.is_whitespace() => arguments.extend(current.take()),
            _ => current.get_or_insert_default().push(c),
        }
    }
    arguments.extend(current);
    quote.is_none().then_some(arguments)
}

/// 拆出程序路径，其余作为原始命令行并展开占位符；不在引号内的值自动加引号（Windows 文件名
/// 不可能含 `"`）。程序为空或引号未闭合时返回 `None`；批处理文件由 cmd.exe 解释，引号内的
/// `%NAME%` 仍会被展开，因此路径含 `%` 时同样返回 `None`。
#[cfg(any(windows, test))]
fn split_command_line(template: &str, path: &str, dir: &str) -> Option<(String, String)> {
    let template = template.trim();
    let (program, arguments) = match template.strip_prefix('"') {
        Some(quoted) => quoted.split_once('"')?,
        None => template
            .split_once(char::is_whitespace)
            .unwrap_or((template, "")),
    };
    // Windows 忽略文件名末尾的点和空格。
    let name = program.trim_end_matches(['.', ' ']).to_ascii_lowercase();
    if path.contains('%') && (name.ends_with(".bat") || name.ends_with(".cmd")) {
        return None;
    }
    let mut rest = arguments.trim_start().chars();
    let mut line = String::new();
    let mut quoted = false;
    loop {
        if let Some((value, tail)) = placeholder(rest.as_str(), path, dir) {
            let quote = if quoted { "" } else { "\"" };
            // 盘符根目录 `D:\` 的末尾反斜杠会转义紧随的引号，须写成两个。
            let slash = if value.ends_with('\\') && (!quoted || tail.starts_with('"')) {
                "\\"
            } else {
                ""
            };
            line.extend([quote, value, slash, quote]);
            rest = tail.chars();
            continue;
        }
        let Some(c) = rest.next() else { break };
        quoted ^= c == '"';
        line.push(c);
    }
    (!quoted && !program.is_empty()).then(|| (program.to_owned(), line))
}

#[cfg(test)]
mod tests;
