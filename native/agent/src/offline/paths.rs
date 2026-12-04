//! 取回文件的本机落点。离线任务的文件路径来自来源元数据（种子里的 `path` 列表、HTTP 响应推断的
//! 文件名），对本机而言完全不可信：可能含 `..`、绝对路径、盘符、保留设备名、控制字符或超长名。
//! 这里把它们折算成「基准目录下的若干安全目录层级 + 一个安全文件名」，保证落点永远在基准目录内。

use std::path::{Path, PathBuf};

/// 单个路径段的字节上限（主流文件系统单段上限 255 字节，留出重命名后缀的余量）。
const MAX_SEGMENT_BYTES: usize = 200;
/// 保留扩展名时扩展名的字节上限；更长的当作名字的一部分截断。
const MAX_EXTENSION_BYTES: usize = 16;
/// 目录层级上限：更深的路径整体拒绝，不在本机造出无法访问的深目录。
const MAX_DEPTH: usize = 32;

/// 一个文件在本机的落点。
#[derive(Debug, Eq, PartialEq)]
pub(super) struct Target {
    /// 保存目录；`None` = 交给 daemon 的默认目录（及分类路由）。
    pub dir: Option<PathBuf>,
    pub file_name: String,
}

/// 一个离线任务的本机布局：多文件任务整体放进一个目录，并保留文件的相对目录层级。
pub(super) struct Layout {
    /// 多文件任务的包裹目录名；`None` = 单文件，或文件路径本身已有共同的顶层目录。
    wrapper: Option<String>,
    multi: bool,
}

impl Layout {
    /// `paths` 是任务的全部文件路径（不只本次取回的），保证分批取回时落点一致。
    pub(super) fn new<'a>(
        task_name: &str,
        task_id: &str,
        paths: impl Iterator<Item = &'a str>,
    ) -> Self {
        let mut count = 0usize;
        let mut common_root: Option<Option<String>> = None;
        for path in paths {
            count += 1;
            let segments = segments(path);
            let root = (segments.len() > 1)
                .then(|| segments.first().cloned())
                .flatten();
            common_root = Some(match common_root {
                None => root,
                Some(Some(previous)) if root.as_deref() == Some(previous.as_str()) => {
                    Some(previous)
                }
                Some(_) => None,
            });
        }
        let multi = count > 1;
        let wrapper = if multi && !matches!(common_root, Some(Some(_))) {
            Some(safe_segment(task_name).unwrap_or_else(|| fallback_name(task_id)))
        } else {
            None
        };
        Self { wrapper, multi }
    }

    /// 文件的落点；路径里没有可用的文件名或层级过深时返回 `None`。
    ///
    /// `base` 为用户选的保存目录；`None` = daemon 默认目录，此时多文件任务需要 `default_base`
    /// （本机默认下载目录）才能建子目录。
    pub(super) fn target(
        &self,
        path: &str,
        base: Option<&Path>,
        default_base: impl FnOnce() -> Option<PathBuf>,
    ) -> Option<Target> {
        let (dirs, file_name) = self.relative(path)?;
        if !self.multi {
            return Some(Target {
                dir: base.map(Path::to_path_buf),
                file_name,
            });
        }
        let mut dir = match base {
            Some(base) => base.to_path_buf(),
            None => default_base()?,
        };
        dir.extend(dirs);
        Some(Target {
            dir: Some(dir),
            file_name,
        })
    }

    /// 文件相对保存目录的落点：目录段（多文件任务含包裹目录与原层级，单文件为空）+ 文件名；
    /// 路径里没有可用的文件名或层级过深时返回 `None`。
    pub(super) fn relative(&self, path: &str) -> Option<(Vec<String>, String)> {
        let mut segments = segments(path);
        if segments.len() > MAX_DEPTH {
            return None;
        }
        let file_name = segments.pop()?;
        if !self.multi {
            return Some((Vec::new(), file_name));
        }
        let mut dirs = Vec::with_capacity(segments.len() + 1);
        dirs.extend(self.wrapper.iter().cloned());
        dirs.extend(segments);
        Some((dirs, file_name))
    }
}

/// 拆成安全路径段：`/` 与 `\` 都是分隔符，空段、`.`、`..` 与清洗后为空的段丢弃。
fn segments(path: &str) -> Vec<String> {
    path.split(['/', '\\']).filter_map(safe_segment).collect()
}

/// 把一个不可信路径段清洗成可在 Windows / macOS / Linux 上安全使用的文件或目录名。
pub(super) fn safe_segment(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .map(|ch| match ch {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            ch if ch.is_control() => '_',
            ch => ch,
        })
        .collect();
    // Windows 会静默去掉末尾的点与空格；首尾空白也没有意义。
    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        return None;
    }
    let mut name = truncate_keeping_extension(trimmed, MAX_SEGMENT_BYTES);
    if is_windows_reserved(&name) {
        name.insert(0, '_');
    }
    Some(name)
}

/// 按字节截断到 `limit`（字符边界），尽量保留扩展名。
fn truncate_keeping_extension(name: &str, limit: usize) -> String {
    if name.len() <= limit {
        return name.to_owned();
    }
    let extension = name
        .rfind('.')
        .filter(|&dot| dot > 0 && name.len() - dot <= MAX_EXTENSION_BYTES)
        .and_then(|dot| name.get(dot..))
        .unwrap_or("");
    let stem_limit = limit.saturating_sub(extension.len());
    let mut end = stem_limit.min(name.len() - extension.len());
    while end > 0 && !name.is_char_boundary(end) {
        end -= 1;
    }
    let stem = name.get(..end).unwrap_or("");
    format!("{}{extension}", stem.trim_end_matches(['.', ' ']))
}

/// Windows 保留设备名（不分大小写，带不带扩展名都算）。
fn is_windows_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        upper.strip_prefix(prefix).is_some_and(|rest| {
            matches!(
                rest,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    })
}

/// 任务名清洗后为空时的包裹目录名。
fn fallback_name(task_id: &str) -> String {
    let short: String = task_id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .collect();
    if short.is_empty() {
        "offline".to_owned()
    } else {
        format!("offline-{short}")
    }
}
