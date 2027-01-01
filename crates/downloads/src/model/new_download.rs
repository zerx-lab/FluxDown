//! 「新建下载」表单的纯模型：链接解析、代理 / UA / 线程预设与请求构建。
//!
//! 链接解析、任务代理、UA 预设与线程选择的纯规则，不依赖 GPUI。

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
};

use fluxdown_protocol::file_name::reference_extension;
use fluxdown_protocol::{
    CategoryRouteDto, CreateTaskItem, CreateTaskRequest, MAX_TASK_SEGMENTS, OfflineHttpRequestDto,
    PendingCaptureDto, TaskCreatePreflightParams,
};

use crate::submission::{OfflineItem, RemoteItem};

use super::aria2c::{RequestHints, input_lines, parse_command};
use super::file_hash::is_expected_hash;
use super::save_dir_category::predict_save_dir;
use super::series_title::series_title;
use super::url_range::{UrlRangeExpansion, parse_decimal_bounds};

/// 一条解析出的下载条目（aria2 风格：URL + 可选 `out=` / `checksum=` 选项行）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct UrlEntry {
    pub(crate) url: String,
    pub(crate) file_name: String,
    pub(crate) file_name_prefilled: bool,
    pub(crate) checksum: String,
}

impl UrlEntry {
    fn with_url(url: &str) -> Self {
        Self {
            url: url.to_owned(),
            ..Self::default()
        }
    }

    pub(crate) fn effective_name<'a>(&'a self, rename: &'a str) -> (&'a str, bool) {
        if !rename.is_empty() {
            (rename, true)
        } else {
            (
                &self.file_name,
                !self.file_name.is_empty() && !self.file_name_prefilled,
            )
        }
    }
}

/// 外部捕获 → 条目：捕获文件名与链接路径末段（百分号解码后）逐字相同时省略 `out=`。
///
/// 这种 `out=` 与自动识别结果一致，却会在链接框里多出一行缩进的选项行，看起来像链接
/// 被错误折行，还会把自动名变成显式名而阻断引擎完成期定名；只有真正改名（如
/// Content-Disposition 给出的名字）才保留。
pub(crate) fn capture_entry(url: &str, file_name: &str) -> UrlEntry {
    let file_name = file_name.trim();
    let redundant = url_file_segment(url).is_some_and(|segment| {
        segment == file_name
            || percent_decode_utf8(segment).is_some_and(|decoded| decoded == file_name)
    });
    UrlEntry {
        url: url.to_owned(),
        file_name: if redundant {
            String::new()
        } else {
            file_name.to_owned()
        },
        ..UrlEntry::default()
    }
}

/// Alternative names offered by the capture page, never automatically added to the request.
pub(crate) struct CaptureNameCandidates {
    pub(crate) link_text: Option<String>,
    pub(crate) page_title: Option<String>,
}

pub(crate) fn capture_name_candidates(
    capture: &PendingCaptureDto,
    probed_file_name: Option<&str>,
    allow_anonymous_evidence: bool,
) -> Option<CaptureNameCandidates> {
    let hints = capture.name_hints.as_ref()?;
    let url_name;
    let extension = reference_extension(&capture.file_name);
    let extension = if extension.is_some() || !allow_anonymous_evidence || !capture.plain_get {
        extension
    } else if let Some(extension) = probed_file_name.and_then(reference_extension) {
        Some(extension)
    } else {
        url_name = url_file_segment(&capture.url).and_then(percent_decode_utf8);
        url_name.as_deref().and_then(reference_extension)
    };
    Some(CaptureNameCandidates {
        link_text: hints
            .link_text
            .as_deref()
            .and_then(|hint| clean_name_candidate(hint, extension)),
        page_title: hints
            .page_title
            .as_deref()
            .and_then(|hint| clean_name_candidate(hint, extension)),
    })
}

fn clean_name_candidate(hint: &str, extension: Option<&str>) -> Option<String> {
    let cleaned: String = hint
        .chars()
        .filter(|ch| {
            !ch.is_control()
                && !matches!(*ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .map(|ch| if "/\\:*?\"<>|".contains(ch) { '_' } else { ch })
        .collect();
    let stem = cleaned.trim();
    if stem.is_empty() || stem.chars().all(|ch| ch == '.' || ch.is_whitespace()) {
        return None;
    }
    let already_has_extension = |extension: &str| {
        stem.len()
            .checked_sub(extension.len() + 1)
            .and_then(|start| stem.get(start..))
            .and_then(|suffix| suffix.strip_prefix('.'))
            .is_some_and(|suffix| suffix.eq_ignore_ascii_case(extension))
    };
    if let Some(extension) = extension.filter(|extension| !already_has_extension(extension)) {
        Some(format!("{stem}.{extension}"))
    } else if stem.len() == cleaned.len() {
        Some(cleaned)
    } else {
        Some(stem.to_owned())
    }
}

/// Send the submission base and let the host route the completed filename.
/// An empty name or directory still permits the daemon to check for an active duplicate.
pub(crate) fn preflight_params(
    entry: &UrlEntry,
    file_name: &str,
    directory: &str,
    offered_directory: &str,
    route: Option<&CategoryRouteDto>,
) -> Option<TaskCreatePreflightParams> {
    let (scheme, _) = entry.url.split_once("://")?;
    if !["http", "https", "ftp"]
        .into_iter()
        .any(|allowed| scheme.eq_ignore_ascii_case(allowed))
    {
        return None;
    }
    let route = route.filter(|route| route.follows(directory, offered_directory));
    let save_dir = route.map_or_else(
        || directory.trim().to_owned(),
        |route| route.base_dir(directory, offered_directory),
    );
    Some(TaskCreatePreflightParams {
        url: entry.url.clone(),
        file_name: file_name.to_owned(),
        save_dir,
        name_hint: String::new(),
        category_route: route.cloned(),
    })
}

/// 百分号解码为字节；非法 `%` 序列按字面保留。
fn percent_decode_bytes(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| char::from(b).to_digit(16);
        if bytes[i] == b'%'
            && let (Some(&hi), Some(&lo)) = (bytes.get(i + 1), bytes.get(i + 2))
            && let (Some(hi), Some(lo)) = (hex(hi), hex(lo))
        {
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

/// 百分号解码为 UTF-8；解码结果不是合法 UTF-8 时返回 `None`。非法 `%` 序列按字面保留。
pub(crate) fn percent_decode_utf8(text: &str) -> Option<String> {
    String::from_utf8(percent_decode_bytes(text)).ok()
}

/// 百分号解码为 UTF-8，非法字节以 U+FFFD 替换（与 agent 分类目录解析的 URL 末段解码一致）。
pub(crate) fn percent_decode_lossy(text: &str) -> String {
    String::from_utf8_lossy(&percent_decode_bytes(text)).into_owned()
}

/// `scheme://host/a/b.zip?x#y` → `b.zip`；无路径或以 `/` 结尾时为 `None`。
pub(crate) fn url_file_segment(url: &str) -> Option<&str> {
    let rest = &url[url.find("://")? + 3..];
    let rest = &rest[..rest.find(['?', '#']).unwrap_or(rest.len())];
    let path = &rest[rest.find('/')?..];
    path.rsplit('/')
        .next()
        .filter(|segment| !segment.is_empty())
}

pub(crate) fn suggested_subfolder(base: &str, url: &str, file_name: &str) -> Option<String> {
    let base = std::path::Path::new(base.trim());
    if !base.is_absolute() {
        return None;
    }
    let (scheme, rest) = url.split_once(':')?;
    let magnet = scheme.eq_ignore_ascii_case("magnet");
    if !magnet
        && !["http", "https", "ftp", "ftps"]
            .iter()
            .any(|s| scheme.eq_ignore_ascii_case(s))
    {
        return None;
    }
    let decoded;
    let name = if !file_name.trim().is_empty() {
        file_name.trim()
    } else if magnet {
        let query = rest.strip_prefix('?')?;
        let query = query.split_once('#').map_or(query, |(query, _)| query);
        let (_, value) = query
            .split('&')
            .filter_map(|part| part.split_once('='))
            .find(|(key, value)| key.eq_ignore_ascii_case("dn") && !value.is_empty())?;
        decoded = percent_decode_utf8(&value.replace('+', " "))?;
        decoded.as_str()
    } else {
        decoded = percent_decode_utf8(url_file_segment(url)?)?;
        decoded.as_str()
    };
    if name.ends_with([' ', '.'])
        || name
            .chars()
            .any(|ch| ch.is_control() || "/\\:<>\"|?*".contains(ch))
    {
        return None;
    }
    let name = name.trim_start();
    let stem = series_title(name).unwrap_or_else(|| {
        if magnet {
            name
        } else {
            subfolder_file_stem(name)
        }
    });
    let device = stem.split('.').next()?.trim_end();
    if stem.is_empty()
        || stem.starts_with('.')
        || stem.ends_with('.')
        || stem.len() > 255
        || ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"]
            .iter()
            .any(|reserved| device.eq_ignore_ascii_case(reserved))
        || device.get(..3).is_some_and(|prefix| {
            (prefix.eq_ignore_ascii_case("COM") || prefix.eq_ignore_ascii_case("LPT"))
                && matches!(
                    device.get(3..),
                    Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
                )
        })
    {
        return None;
    }
    base.join(stem).to_str().map(str::to_owned)
}

fn subfolder_file_stem(name: &str) -> &str {
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return name;
    };
    if ["gz", "bz2", "xz", "zst"]
        .iter()
        .any(|suffix| extension.eq_ignore_ascii_case(suffix))
        && let Some((archive, suffix)) = stem.rsplit_once('.')
        && suffix.eq_ignore_ascii_case("tar")
    {
        return archive;
    }
    if extension.len() <= 8
        && extension.bytes().all(|b| b.is_ascii_alphanumeric())
        && extension.bytes().any(|b| b.is_ascii_alphabetic())
    {
        stem.trim_end()
    } else {
        name
    }
}

#[derive(Debug)]
pub(crate) enum SubfolderError {
    Occupied,
    BrokenLink,
    Io(std::io::Error),
}

pub(crate) fn check_subfolder(path: &std::path::Path) -> Result<(), SubfolderError> {
    use std::{fs, io::ErrorKind::NotFound};

    match fs::metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Err(error) if error.kind() == NotFound => match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_symlink() => Err(SubfolderError::BrokenLink),
            // The directory may have been created between the two lookups.
            Ok(metadata) if metadata.is_dir() => Ok(()),
            Ok(_) => Err(SubfolderError::Occupied),
            // Only a missing entry can be created by the engine when it opens the output.
            Err(error) if error.kind() == NotFound => Ok(()),
            Err(error) => Err(SubfolderError::Io(error)),
        },
        Ok(_) => Err(SubfolderError::Occupied),
        Err(error) => Err(SubfolderError::Io(error)),
    }
}

/// 解析多行文本为下载条目。
///
/// - 原始行以空格 / Tab 开头且不以链接开头 = 选项行，附着到上一条（`out=` / `checksum=`）；
///   以链接开头的缩进行（从网页 / 聊天复制常带前导空白）按普通行解析；
/// - 零宽字符与 BOM（U+200B/C/D、U+2060、U+FEFF）先整体剔除，它们不可见且不属于链接；
/// - `#` 开头为注释，空行跳过；
/// - 独占一行的 40 位十六进制 BT 哈希补全为磁力链接；
/// - 手动输入的完整 URL 原样保留；混合文本中含 `magnet:?` / `ed2k://` 时从该位置截取到行尾；
/// - 其余行：`loose` 为 true 时取行内首个 `http(s)/ftp/thunder` 链接并去掉尾部标点
///   （TXT 导入），否则要求链接位于行首（手动输入）。`thunder://` 原样保留，由引擎
///   建任务时解出真实地址（#696）。
/// - 行首为 `aria2c` 的命令（可带路径 / 引号，续行已合并）提取其中的链接与 `-o` /
///   `--checksum`（#299，见 [`crate::model::aria2c`]）；不是 aria2c 的行不受影响。
pub(crate) fn parse_entries(text: &str, loose: bool) -> Vec<UrlEntry> {
    parse_input(text, loose).entries
}

/// [`parse_entries`] 的完整结果：条目 + 首条 aria2c 命令带出的请求信息。
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ParsedInput {
    pub(crate) entries: Vec<UrlEntry>,
    /// 第一条产出了条目的 aria2c 命令的头部信息（其余命令的不采用）；没有时为空。
    pub(crate) hints: RequestHints,
    pub(crate) ranges: UrlRangeExpansion,
}

/// 解析规则见 [`parse_entries`]。行首为 `aria2c` 的命令（先合并其续行）按 shell 规则切词，
/// 提取链接 / `-o` / `--checksum`（#299，详见 [`crate::model::aria2c`]），头部信息随结果
/// 返回；其余行的行为不变。
pub(crate) fn parse_input(text: &str, loose: bool) -> ParsedInput {
    parse_input_impl(text, loose, None, |_| false)
}

/// 只展开手动输入的链接行；外部导入和 aria2c 命令里的链接保持字面值。
pub(crate) fn parse_manual_input(
    text: &str,
    literal_urls: &HashSet<String>,
    is_prefilled_line: impl FnMut(usize) -> bool,
) -> ParsedInput {
    parse_input_impl(text, false, Some(literal_urls), is_prefilled_line)
}

fn parse_input_impl(
    text: &str,
    loose: bool,
    literal_urls: Option<&HashSet<String>>,
    mut is_prefilled_line: impl FnMut(usize) -> bool,
) -> ParsedInput {
    let visible = strip_invisible(text);
    let mut entries = Vec::new();
    let mut hints: Option<RequestHints> = None;
    let mut current: Option<UrlEntry> = None;
    let mut current_manual = false;
    let mut ranges = UrlRangeExpansion::default();
    for (row, line) in input_lines(&visible) {
        let trimmed = line.trim();
        let bare_btih = is_expected_hash("sha1", trimmed);
        if line.starts_with([' ', '\t']) && !bare_btih && !starts_with_link(trimmed) {
            let Some(entry) = current.as_mut() else {
                continue;
            };
            if let Some(name) = trimmed.strip_prefix("out=") {
                entry.file_name = name.to_owned();
                entry.file_name_prefilled = entry.file_name_prefilled && is_prefilled_line(row);
            } else if let Some(checksum) = trimmed.strip_prefix("checksum=") {
                entry.checksum = checksum.to_owned();
            }
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(entry) = current.take() {
            ranges.push(&mut entries, entry, current_manual);
            if ranges.limit_exceeded {
                break;
            }
        }
        current_manual = false;
        if let Some(command) = parse_command(trimmed) {
            let mut produced = command.entries;
            if !produced.is_empty() && hints.is_none() {
                hints = Some(command.hints);
            }
            current = produced.pop();
            entries.extend(produced);
            continue;
        }
        // Preserve complete capture URLs before looking for schemes embedded in prose.
        if !loose && leading_url(trimmed) == Some(trimmed) {
            current = Some(UrlEntry {
                file_name_prefilled: is_prefilled_line(row),
                ..UrlEntry::with_url(trimmed)
            });
            current_manual = literal_urls.is_some_and(|urls| !urls.contains(trimmed));
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if bare_btih {
            current = Some(UrlEntry::with_url(&format!(
                "magnet:?xt=urn:btih:{trimmed}"
            )));
        } else if let Some(index) = lower.find("magnet:?") {
            current = Some(UrlEntry::with_url(&trimmed[index..]));
        } else if let Some(index) = lower.find("ed2k://") {
            current = Some(UrlEntry::with_url(&trimmed[index..]));
        } else if loose {
            if let Some(url) = find_url(trimmed) {
                let url = trim_url_tail(url);
                if !url.is_empty() {
                    current = Some(UrlEntry::with_url(url));
                }
            }
        } else if let Some(url) = leading_manual_url(trimmed) {
            current = Some(UrlEntry::with_url(url));
            current_manual = literal_urls.is_some_and(|urls| !urls.contains(url));
        }
        if let Some(entry) = current.as_mut() {
            entry.file_name_prefilled = is_prefilled_line(row);
        }
    }
    if let Some(entry) = current {
        ranges.push(&mut entries, entry, current_manual);
    }
    if literal_urls.is_some() {
        ranges.deduplicate(&mut entries);
    }
    ParsedInput {
        entries,
        hints: hints.unwrap_or_default(),
        ranges,
    }
}

/// 剔除零宽字符与 BOM；无此类字符时不分配。
fn strip_invisible(text: &str) -> std::borrow::Cow<'_, str> {
    const INVISIBLE: [char; 5] = ['\u{200B}', '\u{200C}', '\u{200D}', '\u{2060}', '\u{FEFF}'];
    if text.contains(INVISIBLE) {
        std::borrow::Cow::Owned(text.replace(INVISIBLE, ""))
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}

/// `^(https?|ftp|thunder)://\S+`（忽略大小写）。
fn leading_url(text: &str) -> Option<&str> {
    let scheme = ["https://", "http://", "ftp://", "thunder://"]
        .into_iter()
        .find(|scheme| {
            text.len() >= scheme.len()
                && text.as_bytes()[..scheme.len()].eq_ignore_ascii_case(scheme.as_bytes())
        })?;
    let rest = &text[scheme.len()..];
    let body = rest.find(char::is_whitespace).unwrap_or(rest.len());
    (body > 0).then(|| &text[..scheme.len() + body])
}

/// 手动输入：行首链接。查询串里未编码的空格属于链接本身（`a.zip?n=aaa bbb`，浏览器
/// 照常请求，服务器据此命名，#131），所以链接已进入查询串时延伸到行尾或下一个链接
/// 之前；没有查询串时空白之后的内容仍视为附注丢弃。
fn leading_manual_url(text: &str) -> Option<&str> {
    let head = leading_url(text)?;
    if !head.contains('?') || head.len() == text.len() {
        return Some(head);
    }
    let end = text[head.len()..]
        .char_indices()
        .map(|(index, _)| head.len() + index)
        .find(|&index| {
            text[..index].ends_with(char::is_whitespace) && starts_with_link(&text[index..])
        })
        .unwrap_or(text.len());
    Some(text[..end].trim_end())
}

/// 是否以可建任务的链接开头（`http(s)://` / `ftp://` / `thunder://` / `magnet:?` /
/// `ed2k://`，忽略大小写）。
pub(super) fn starts_with_link(text: &str) -> bool {
    [
        "https://",
        "http://",
        "ftp://",
        "thunder://",
        "magnet:?",
        "ed2k://",
    ]
    .into_iter()
    .any(|scheme| {
        text.len() >= scheme.len()
            && text.as_bytes()[..scheme.len()].eq_ignore_ascii_case(scheme.as_bytes())
    })
}

/// 行内首个 `(https?|ftp|thunder)://\S+` 匹配（忽略大小写）。
fn find_url(line: &str) -> Option<&str> {
    line.char_indices()
        .find_map(|(index, _)| leading_url(&line[index..]))
}

/// 去掉 URL 末尾常见标点（TXT 文本中 URL 后可能跟随句号 / 逗号等）。
fn trim_url_tail(url: &str) -> &str {
    let trimmed = url.trim_end_matches(|c: char| ".,;:!?()[]{}".contains(c));
    // 数字范围的闭括号属于链接，而不是链接之后的正文标点。
    if url.as_bytes().get(trimmed.len()) == Some(&b']')
        && trimmed
            .rsplit_once('[')
            .is_some_and(|(_, bounds)| parse_decimal_bounds(bounds).is_some())
    {
        return url.get(..trimmed.len() + 1).unwrap_or(trimmed);
    }
    trimmed
}

/// Append external entries without marking them as capture prefills.
pub(crate) fn append_entries(
    existing_text: &str,
    entries: impl IntoIterator<Item = UrlEntry>,
    literal_urls: &mut HashSet<String>,
) -> String {
    append_entries_tracking_prefills(existing_text, entries, literal_urls, None)
}

/// 追加外部条目并记住新加入的潜在模板：已有文本原样保留，重复 URL 跳过。
pub(crate) fn append_entries_tracking_prefills(
    existing_text: &str,
    entries: impl IntoIterator<Item = UrlEntry>,
    literal_urls: &mut HashSet<String>,
    mut prefills: Option<&mut Vec<Range<usize>>>,
) -> String {
    let mut seen = parse_entries(existing_text, false)
        .into_iter()
        .map(|entry| entry.url)
        .collect::<HashSet<_>>();
    let mut text = existing_text.trim_end().to_owned();
    for entry in entries {
        if seen.contains(&entry.url) {
            continue;
        }
        if !text.is_empty() {
            text.push('\n');
        }
        let start = text.len();
        text.push_str(&entry.url);
        if !entry.file_name.is_empty() {
            text.push_str("\n  out=");
            text.push_str(&entry.file_name);
        }
        if let Some(prefills) = prefills.as_deref_mut() {
            prefills.push(start..text.len());
        }
        if !entry.checksum.is_empty() {
            text.push_str("\n  checksum=");
            text.push_str(&entry.checksum);
        }
        if entry.url.contains('[') && !literal_urls.contains(&entry.url) {
            literal_urls.insert(entry.url.clone());
        }
        seen.insert(entry.url);
    }
    text
}

/// A disappeared capture's standalone link is already resolved or no longer has
/// its original request context. Do not downgrade it into an ordinary download.
pub(crate) fn remove_resolved_capture_lines(
    text: &str,
    removed_urls: &HashSet<String>,
    prefills: &mut Vec<Range<usize>>,
) -> Option<String> {
    let mut result = None::<String>;
    let mut deleted = Vec::<Range<usize>>::new();
    let mut offset = 0;
    let mut removing = false;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        removing = removed_urls.contains(trimmed)
            || (removing
                && line.starts_with([' ', '\t'])
                && (trimmed.starts_with("out=") || trimmed.starts_with("checksum=")));
        if removing {
            result.get_or_insert_with(|| text[..offset].to_owned());
            let end = offset + line.len();
            if let Some(last) = deleted.last_mut().filter(|last| last.end == offset) {
                last.end = end;
            } else {
                deleted.push(offset..end);
            }
        } else if let Some(result) = &mut result {
            result.push_str(line);
        }
        offset += line.len();
    }
    let result = result?;
    let mut deleted = deleted.into_iter().peekable();
    let mut bytes_removed = 0;
    prefills.retain_mut(|range| {
        while let Some(previous) = deleted.next_if(|span| span.end <= range.start) {
            bytes_removed += previous.len();
        }
        if deleted.peek().is_some_and(|span| span.start < range.end) {
            return false;
        }
        *range = range.start - bytes_removed..range.end - bytes_removed;
        true
    });
    Some(result)
}

/// 删除了外部链接行后，再手动输入同一链接时允许展开。
pub(crate) fn retain_literal_urls(text: &str, literal_urls: &mut HashSet<String>) {
    if literal_urls.is_empty() {
        return;
    }
    let present: HashSet<_> = parse_entries(text, false)
        .into_iter()
        .map(|entry| entry.url)
        .collect();
    literal_urls.retain(|url| present.contains(url));
}

/// 强制直连哨兵值。
pub(crate) const PROXY_DIRECT_SENTINEL: &str = "direct://";
/// 跟随系统代理哨兵值。
pub(crate) const PROXY_SYSTEM_SENTINEL: &str = "system://";

/// 任务代理选择项。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProxyChoice {
    FollowGlobal,
    Direct,
    System,
    GlobalManual,
    Custom,
}

impl ProxyChoice {
    /// 下拉顺序。
    pub(crate) const ALL: [Self; 5] = [
        Self::FollowGlobal,
        Self::Direct,
        Self::System,
        Self::GlobalManual,
        Self::Custom,
    ];

    /// 生成 `proxy_url` wire 值；`manual_url` 为全局手动代理 URL（空 = 未配置）。
    pub(crate) fn wire(self, manual_url: &str, custom_url: &str) -> String {
        match self {
            Self::FollowGlobal => String::new(),
            Self::Direct => PROXY_DIRECT_SENTINEL.to_owned(),
            Self::System => PROXY_SYSTEM_SENTINEL.to_owned(),
            Self::GlobalManual => manual_url.to_owned(),
            Self::Custom => custom_url.trim().to_owned(),
        }
    }
}

/// 从 daemon 配置拼出全局手动代理 URL：`type://[user[:pass]@]host:port`。
///
/// host 为空或端口解析为 0 / 非法时返回空串（= 未配置），userinfo 百分号编码。
pub(crate) fn manual_proxy_url(config: &BTreeMap<String, String>) -> String {
    let trimmed = |key: &str| config.get(key).map_or("", |value| value.trim());
    let host = trimmed("proxy_host");
    let port = trimmed("proxy_port").parse::<u32>().unwrap_or(0);
    if host.is_empty() || port == 0 {
        return String::new();
    }
    let proxy_type = match trimmed("proxy_type") {
        "" => "http",
        value => value,
    };
    let user = config.get("proxy_username").map_or("", String::as_str);
    let password = config.get("proxy_password").map_or("", String::as_str);
    let mut url = format!("{proxy_type}://");
    if !user.is_empty() {
        encode_component(user, &mut url);
        if !password.is_empty() {
            url.push(':');
            encode_component(password, &mut url);
        }
        url.push('@');
    }
    url.push_str(host);
    url.push(':');
    url.push_str(&port.to_string());
    url
}

/// URI 组件编码：除 `A-Za-z0-9-_.!~*'()` 外全部按 UTF-8 百分号编码。
fn encode_component(value: &str, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
}

/// 预设 UA（key → UA 字符串）。
pub(crate) const UA_PRESETS: &[(&str, &str)] = &[
    (
        "chrome",
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36",
    ),
    (
        "firefox",
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:147.0) Gecko/20100101 Firefox/147.0",
    ),
    (
        "edge",
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36 Edg/145.0.3800.70",
    ),
    (
        "safari",
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.3.1 Safari/605.1.15",
    ),
];

/// 继承全局 UA 的预设键（输入框留空）。
pub(crate) const UA_PRESET_DEFAULT: &str = "default";
/// 自定义 UA 的预设键（输入框自由填写）。
pub(crate) const UA_PRESET_CUSTOM: &str = "custom";

/// UA 预设下拉顺序：继承全局 → 各浏览器 → 自定义。
pub(crate) fn ua_preset_keys() -> impl Iterator<Item = &'static str> {
    std::iter::once(UA_PRESET_DEFAULT)
        .chain(UA_PRESETS.iter().map(|(key, _)| *key))
        .chain(std::iter::once(UA_PRESET_CUSTOM))
}

/// UA 字符串 → 预设键；空 = `default`，未命中 = `custom`。
pub(crate) fn detect_ua_preset(ua: &str) -> &'static str {
    if ua.is_empty() {
        return UA_PRESET_DEFAULT;
    }
    UA_PRESETS
        .iter()
        .find(|(_, value)| *value == ua)
        .map_or(UA_PRESET_CUSTOM, |(key, _)| key)
}

/// 预设键 → UA 字符串（`default` → 空）。
pub(crate) fn ua_preset_value(key: &str) -> &'static str {
    UA_PRESETS
        .iter()
        .find(|(preset, _)| *preset == key)
        .map_or("", |(_, value)| value)
}

/// 线程数下拉预设（`自动` 与 `自定义` 之间的固定档位）。
pub(crate) const THREAD_PRESETS: &[i32] = &[1, 4, 8, 16, 32, 64];
/// 自定义线程数上限（= 引擎单任务连接上限）。
pub(crate) const MAX_THREADS: i32 = MAX_TASK_SEGMENTS;

/// 线程数选择：自动 / 预设档位 / 自定义输入。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ThreadChoice {
    Auto,
    Preset(i32),
    Custom,
}

impl ThreadChoice {
    /// 由默认分段数推导初始选择：0 = 自动，预设内 = 预设，其余 = 自定义。
    pub(crate) fn from_segments(segments: i32) -> Self {
        if segments <= 0 {
            Self::Auto
        } else if THREAD_PRESETS.contains(&segments) {
            Self::Preset(segments)
        } else {
            Self::Custom
        }
    }
}

/// 自定义输入 → `segments`：非法 / 小于 1 = 0（自动），上限 [`MAX_THREADS`]。
pub(crate) fn custom_segments(text: &str) -> i32 {
    match text.trim().parse::<i32>() {
        Ok(value) if value >= 1 => value.min(MAX_THREADS),
        _ => 0,
    }
}

/// 哈希校验算法（wire 字面量，无本地化），默认 `sha-256`。
pub(crate) const HASH_ALGORITHMS: &[&str] = &["md5", "sha-1", "sha-256", "sha-512"];
pub(crate) const DEFAULT_HASH_ALGORITHM: &str = "sha-256";

/// `algo=hexhash`；哈希值为空时返回空串（跳过校验）。
pub(crate) fn checksum_spec(algorithm: &str, hash: &str) -> String {
    let hash = hash.trim();
    if hash.is_empty() {
        String::new()
    } else {
        format!("{algorithm}={hash}")
    }
}

/// 新建框「来源页」的自动带入值：仅「单条链接且是带 http(s) 来源页的外部捕获」时取捕获的
/// 来源页；批量时返回空，各捕获由 agent 沿用自己的来源页（表单填了值才整批覆盖）。
/// `about:client` 之类非 http(s) 的占位值、`://` 后为空的值不是真实来源页，不带入。
pub(crate) fn captured_referrer<'a>(
    entries: &[UrlEntry],
    captures: &'a [PendingCaptureDto],
) -> &'a str {
    let [entry] = entries else { return "" };
    captures
        .iter()
        .find(|capture| capture.url == entry.url)
        .map(|capture| capture.referrer.trim())
        .filter(|referrer| {
            referrer.split_once("://").is_some_and(|(scheme, rest)| {
                (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
                    && !rest.is_empty()
            })
        })
        .unwrap_or("")
}

/// 整批共享的表单选项。`rename` / HTTP 认证 / 高级面板校验值只作用于单条提交。
#[derive(Clone, Debug, Default)]
pub(crate) struct DraftOptions {
    pub(crate) save_dir: String,
    pub(crate) segments: i32,
    pub(crate) cookies: String,
    pub(crate) referrer: String,
    pub(crate) proxy_url: String,
    pub(crate) user_agent: String,
    pub(crate) queue_id: String,
    pub(crate) checksum: String,
    pub(crate) ignore_tls_errors: bool,
    pub(crate) headers: HashMap<String, String>,
    pub(crate) start_paused: bool,
    pub(crate) rename: String,
    pub(crate) http_user: String,
    pub(crate) http_password: String,
    pub(crate) save_site_auth: bool,
}

/// 一次提交的建任务请求：整批共享的 `common`（`url` / `fileName` / `checksum` 为空）+
/// 逐条链接。共享选项只存一份，不随条目复制。
#[derive(Clone, Debug)]
pub(crate) struct BuiltRequests {
    pub(crate) common: CreateTaskRequest,
    pub(crate) items: Vec<BuiltRequestItem>,
}

#[derive(Clone, Debug)]
pub(crate) struct CaptureNameChoice {
    pub(crate) transaction_id: String,
    pub(crate) name: gpui::SharedString,
}

#[derive(Clone, Debug)]
pub(crate) struct BuiltRequestItem {
    pub(crate) request: CreateTaskItem,
    pub(crate) file_name_explicit: bool,
    pub(crate) capture_name: Option<CaptureNameChoice>,
}

impl BuiltRequests {
    /// 条目还原成完整的单条请求（单条预解析 / 外部捕获确认需要完整请求）。
    pub(crate) fn request_for(&self, item: &BuiltRequestItem) -> CreateTaskRequest {
        let mut request = compose_request(&self.common, item.request.clone());
        if let Some(choice) = &item.capture_name {
            request.file_name = choice.name.to_string();
        }
        request
    }
}

/// 共享选项 + 一条链接 → 完整请求。
pub(crate) fn compose_request(
    common: &CreateTaskRequest,
    item: CreateTaskItem,
) -> CreateTaskRequest {
    let mut request = common.clone();
    request.url = item.url;
    request.file_name = item.file_name;
    request.checksum = item.checksum;
    request
}

pub(crate) fn capture_task_request(
    common: &CreateTaskRequest,
    item: CreateTaskItem,
    capture: &PendingCaptureDto,
    offered_save_dir: &str,
    category_route: Option<&CategoryRouteDto>,
    follows_category: bool,
) -> (CreateTaskRequest, bool) {
    let mut request = compose_request(common, item);
    let (save_dir, disable_intake_route) = capture_task_destination(
        &request.save_dir,
        &request.file_name,
        capture,
        offered_save_dir,
        category_route.filter(|_| follows_category),
    );
    if save_dir != request.save_dir {
        request.save_dir = save_dir.to_owned();
    }
    (request, disable_intake_route)
}

pub(crate) fn capture_task_destination<'a>(
    directory: &'a str,
    file_name: &str,
    capture: &PendingCaptureDto,
    offered_save_dir: &'a str,
    category_route: Option<&'a CategoryRouteDto>,
) -> (&'a str, bool) {
    let Some(route) = category_route.filter(|_| !capture.save_dir_explicit) else {
        return (directory, true);
    };

    // The shared field predicts the first row's category. Use the current rules
    // for this row, including URL rules added after the agent captured it.
    let name = if file_name.is_empty() {
        &capture.file_name
    } else {
        file_name
    };
    let prediction = predict_save_dir(route, name, &capture.url);

    // The agent still has the intake route. Let it recheck final filenames only
    // when its original prediction agrees; otherwise keep the form's current choice.
    (
        prediction.unwrap_or_else(|| offered_save_dir.trim()),
        prediction.unwrap_or_default() != capture.save_dir.trim(),
    )
}

/// 每条条目一个 [`CreateTaskItem`]，共享字段来自 [`DraftOptions`]。
///
/// 单条时重命名优先于 `out=`、高级面板校验值优先于
/// `checksum=`、附带 HTTP 认证；多条时仅使用条目自带的文件名 / 校验值。
pub(crate) fn build_requests(entries: &[UrlEntry], options: &DraftOptions) -> BuiltRequests {
    let single = entries.len() == 1;
    let rename = if single { options.rename.as_str() } else { "" };
    let items = entries
        .iter()
        .map(|entry| {
            let (file_name, file_name_explicit) = entry.effective_name(rename);
            BuiltRequestItem {
                request: CreateTaskItem {
                    url: entry.url.clone(),
                    file_name: file_name.to_owned(),
                    name_hint: None,
                    name_is_hint: !file_name_explicit && !file_name.is_empty(),
                    checksum: if single && !options.checksum.is_empty() {
                        options.checksum.clone()
                    } else {
                        entry.checksum.clone()
                    },
                    hls_hint: false,
                },
                file_name_explicit,
                capture_name: None,
            }
        })
        .collect();
    BuiltRequests {
        common: common_request(options, single),
        items,
    }
}

pub(crate) fn common_request(options: &DraftOptions, single: bool) -> CreateTaskRequest {
    CreateTaskRequest {
        url: String::new(),
        file_name: String::new(),
        save_dir: options.save_dir.clone(),
        segments: options.segments,
        cookies: options.cookies.clone(),
        referrer: options.referrer.clone(),
        proxy_url: options.proxy_url.clone(),
        user_agent: options.user_agent.clone(),
        queue_id: options.queue_id.clone(),
        checksum: String::new(),
        ignore_tls_errors: options.ignore_tls_errors,
        headers: (!options.headers.is_empty()).then(|| options.headers.clone()),
        torrent_b64: None,
        method: None,
        body: None,
        audio_url: None,
        start_paused: options.start_paused,
        http_user: if single {
            options.http_user.clone()
        } else {
            String::new()
        },
        http_password: if single {
            options.http_password.clone()
        } else {
            String::new()
        },
        save_site_auth: single && options.save_site_auth,
    }
}

/// 离线下载取源请求的表单输入（高级选项里对离线有意义的部分）。
#[derive(Clone, Debug, Default)]
pub(crate) struct OfflineDraft {
    pub(crate) user_agent: String,
    pub(crate) referrer: String,
    pub(crate) cookies: String,
    pub(crate) headers: BTreeMap<String, String>,
    pub(crate) http_user: String,
    pub(crate) http_password: String,
    /// 单条时用户改过的文件名（空 = 未改）。
    pub(crate) rename: String,
}

// Routed items resolve their own transactions. Only plain captures need a separate dismissal.
pub(crate) fn build_remote_items(
    entries: &[UrlEntry],
    rename: &str,
    captures: &mut Vec<PendingCaptureDto>,
    capture_names: &HashMap<String, gpui::SharedString>,
    inferred: bool,
    selected_target: impl Fn() -> String,
) -> (Vec<RemoteItem>, Vec<String>) {
    let mut dismiss = Vec::new();
    let items = entries
        .iter()
        .map(|entry| {
            let capture = captures
                .iter()
                .position(|capture| capture.url == entry.url)
                .map(|index| captures.remove(index));
            let override_name = if entries.len() == 1 && !rename.is_empty() {
                rename
            } else {
                capture
                    .as_ref()
                    .and_then(|capture| capture_names.get(&capture.transaction_id))
                    .map_or("", gpui::SharedString::as_str)
            };
            let (name, explicit) = entry.effective_name(override_name);
            let capture_route = capture.and_then(|capture| {
                if capture.suggested_target.is_none() && capture.routing_error.is_none() {
                    dismiss.push(capture.transaction_id);
                    return None;
                }
                let target = capture
                    .suggested_target
                    .filter(|_| inferred)
                    .unwrap_or_else(&selected_target);
                Some((capture.transaction_id, target))
            });
            RemoteItem {
                url: entry.url.clone(),
                file_name: (!name.is_empty()).then(|| name.to_owned()),
                name_is_hint: !name.is_empty() && !explicit,
                capture_route,
            }
        })
        .collect();
    (items, dismiss)
}

/// http(s) 直链（云端取源请求与外部捕获只对它们有意义）。
pub(crate) fn is_http_link(url: &str) -> bool {
    ["http://", "https://"].into_iter().any(|scheme| {
        url.get(..scheme.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(scheme))
    })
}

/// 表单条目 → 离线下载条目。
///
/// 取源请求只给 http(s) 条目、且表单有内容时才带；HTTP 认证只在单条时带（批量时同一份凭据
/// 不该发给每个链接）。http(s) 条目的外部捕获从 `captures` 摘出并配对成 `capture_id`
/// （事务交给离线下载结束）；其余条目的捕获留在 `captures` 里由表单释放时忽略。
pub(crate) fn build_offline_items(
    entries: &[UrlEntry],
    captures: &mut Vec<PendingCaptureDto>,
    draft: &OfflineDraft,
) -> Vec<OfflineItem> {
    let single = entries.len() == 1;
    let (http_user, http_password) = if single && !draft.http_user.is_empty() {
        (draft.http_user.clone(), draft.http_password.clone())
    } else {
        (String::new(), String::new())
    };
    let request = OfflineHttpRequestDto {
        user_agent: draft.user_agent.clone(),
        referrer: draft.referrer.clone(),
        cookies: draft.cookies.clone(),
        headers: draft.headers.clone(),
        http_user,
        http_password,
    };
    let request = (request != OfflineHttpRequestDto::default()).then_some(request);
    entries
        .iter()
        .map(|entry| {
            let http = is_http_link(&entry.url);
            let capture_id = if http {
                captures
                    .iter()
                    .position(|capture| capture.url == entry.url)
                    .map(|index| captures.remove(index).transaction_id)
            } else {
                None
            };
            OfflineItem {
                url: entry.url.clone(),
                file_name: if single && !draft.rename.is_empty() {
                    Some(draft.rename.clone())
                } else {
                    Some(entry.file_name.clone()).filter(|name| !name.is_empty())
                },
                request: request.clone().filter(|_| http),
                capture_id,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap, HashSet};

    use fluxdown_protocol::{
        CaptureNameHints, CategoryRouteDto, CategoryRuleDto, CreateTaskItem, CreateTaskRequest,
        PendingCaptureDto,
    };

    use super::{
        DraftOptions, OfflineDraft, ProxyChoice, ThreadChoice, UrlEntry, append_entries,
        build_offline_items, build_requests, capture_entry, capture_name_candidates,
        capture_task_request, captured_referrer, checksum_spec, custom_segments, detect_ua_preset,
        manual_proxy_url, parse_entries, parse_input, preflight_params,
        remove_resolved_capture_lines,
    };

    #[test]
    fn suggested_subfolder_uses_the_current_root_and_preserves_dotted_titles() {
        let base = std::env::temp_dir().join("分类 Videos");
        let root = base.to_str().expect("UTF-8 root");
        for (url, name) in [
            (
                "https://example.org/%E8%A7%86%E9%A2%91.mkv?token=secret",
                "视频",
            ),
            ("https://example.org/Show.Name.2024", "Show.Name.2024"),
            ("https://example.org/Archive.tar.gz", "Archive"),
            (
                "magnet:?xt=urn:btih:abc&dn=Show.Name.2024",
                "Show.Name.2024",
            ),
            ("magnet:?dn=Show+A%2BB#fragment", "Show A+B"),
            ("https://example.org/Show.S01E02.mkv", "Show"),
            ("magnet:?dn=Show.S01E100.1080p", "Show"),
            ("magnet:?dn=%5BGroup%5D+Show+-+05+%5B1080p%5D", "Show"),
            (
                "https://example.org/Show%20-%2005.mkv.pt_BR.forced.srt",
                "Show",
            ),
            (
                "https://example.org/Report%20-%2012%20Months.pdf",
                "Report - 12 Months",
            ),
        ] {
            assert_eq!(
                super::suggested_subfolder(root, url, "").as_deref(),
                base.join(name).to_str(),
                "{url}"
            );
        }
        assert_eq!(
            super::suggested_subfolder(root, "https://example.org/get", "Renamed.mp4").as_deref(),
            base.join("Renamed").to_str()
        );
        for url in [
            "https://example.org/..",
            "https://example.org/a%2Fb.mkv",
            "https://example.org/a%5Cb.mkv",
            "https://example.org/NUL.mkv",
            "https://example.org/COM%C2%B9.mkv",
            "https://example.org/CON.S01E02.mp4",
            "https://example.org/",
            "magnet:?xt=urn:btih:abc",
            "magnet:?dn=%2E%2E%2Fescape",
        ] {
            assert_eq!(super::suggested_subfolder(root, url, ""), None, "{url}");
        }
    }

    #[test]
    fn subfolder_check_distinguishes_directories_and_files() -> std::io::Result<()> {
        use super::{SubfolderError, check_subfolder};
        use std::{fs, io, time::SystemTime};

        let nonce = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("fluxdown-subfolder-{}-{nonce}", std::process::id()));
        fs::create_dir(&root)?;
        let result = (|| {
            let child = root.join("Movie");
            check_subfolder(&child).expect("missing subfolder can be created");
            fs::create_dir(&child)?;
            check_subfolder(&child).expect("existing subfolder can be reused");
            let file = root.join("occupied");
            fs::write(&file, [])?;
            assert!(matches!(
                check_subfolder(&file),
                Err(SubfolderError::Occupied)
            ));
            #[cfg(unix)]
            {
                use std::os::unix::fs::symlink;
                let linked_dir = root.join("linked-dir");
                symlink(&child, &linked_dir)?;
                check_subfolder(&linked_dir).expect("linked subfolder can be reused");
                let linked_file = root.join("linked-file");
                symlink(&file, &linked_file)?;
                assert!(matches!(
                    check_subfolder(&linked_file),
                    Err(SubfolderError::Occupied)
                ));
                fs::remove_dir(&child)?;
                assert!(matches!(
                    check_subfolder(&linked_dir),
                    Err(SubfolderError::BrokenLink)
                ));
            }
            Ok(())
        })();
        let cleanup = fs::remove_dir_all(&root);
        result.and(cleanup)
    }

    #[test]
    fn grouped_captures_use_current_category_rules_instead_of_stale_prefills()
    -> serde_json::Result<()> {
        let current: CategoryRouteDto = serde_json::from_value(serde_json::json!({
            "rules": [
                { "matchMode": "extension", "extensions": ["zip"], "saveDir": "/Archives" },
                { "matchMode": "url", "urlPattern": "https://example.test/work/*", "saveDir": "/Work" },
                { "matchMode": "extension", "extensions": ["mp4"], "saveDir": "/Videos" }
            ]
        }))?;
        let common = CreateTaskRequest {
            save_dir: "/Work".to_owned(),
            cookies: "session=test".to_owned(),
            ..Default::default()
        };
        for (path, intake, expected, disable_intake) in [
            ("work/a.zip", "/Archives", "/Work", true),
            ("b.zip", " /Archives ", "/Archives", false),
            ("video.mp4", "/Videos", "/Videos", false),
            ("other.bin", "/Removed", "/Downloads", true),
            ("default.bin", "", "/Downloads", false),
        ] {
            let mut capture = capture(&format!("https://example.test/{path}"), "");
            capture.save_dir = intake.to_owned();
            let item = CreateTaskItem {
                url: capture.url.clone(),
                ..Default::default()
            };
            let (request, disabled) = capture_task_request(
                &common,
                item.clone(),
                &capture,
                "/Downloads",
                Some(&current),
                true,
            );
            assert_eq!(request.save_dir, expected);
            assert_eq!(request.cookies, "session=test");
            assert_eq!(disabled, disable_intake);

            let (manual, disabled) =
                capture_task_request(&common, item, &capture, "/Downloads", Some(&current), false);
            assert_eq!(manual.save_dir, "/Work");
            assert!(disabled);
        }

        let mut explicit = capture("https://example.test/work/a.zip", "");
        explicit.save_dir = "/Explicit".to_owned();
        explicit.save_dir_explicit = true;
        let common = CreateTaskRequest {
            save_dir: explicit.save_dir.clone(),
            ..common
        };
        let item = CreateTaskItem {
            url: explicit.url.clone(),
            ..Default::default()
        };
        let (request, disabled) =
            capture_task_request(&common, item, &explicit, "/Downloads", Some(&current), true);
        assert_eq!(request.save_dir, "/Explicit");
        assert!(disabled);
        Ok(())
    }

    #[test]
    fn resolved_capture_lines_cannot_turn_into_plain_downloads() {
        let removed = HashSet::from(["https://example.test/captured".to_owned()]);
        let input = concat!(
            "https://example.test/manual\n",
            "https://example.test/captured\n",
            "  out=renamed.zip\n",
            "  checksum=sha-256=abc\n",
            "# keep this comment\n",
            "https://example.test/another\n",
            "  out=preserved.zip"
        );
        let start = input.find("https://example.test/another").unwrap();
        let mut prefills = std::iter::once(start..input.len()).collect::<Vec<_>>();
        let result = remove_resolved_capture_lines(input, &removed, &mut prefills).unwrap();
        assert_eq!(
            result,
            concat!(
                "https://example.test/manual\n",
                "# keep this comment\n",
                "https://example.test/another\n",
                "  out=preserved.zip"
            )
        );
        let [remaining] = prefills.as_slice() else {
            panic!("remaining browser filename prefill");
        };
        assert_eq!(&result[remaining.clone()], &input[start..]);
    }

    fn capture(url: &str, referrer: &str) -> PendingCaptureDto {
        PendingCaptureDto {
            transaction_id: format!("tx-{url}"),
            url: url.to_owned(),
            file_name: String::new(),
            name_hints: None,
            created_at_unix_ms: 0,
            file_size: 0,
            referrer: referrer.to_owned(),
            save_dir: String::new(),
            save_dir_explicit: false,
            has_cookies: false,
            header_names: Vec::new(),
            suggested_target: None,
            routing_error: None,
            plain_get: referrer.trim().is_empty(),
        }
    }

    #[test]
    fn capture_title_cannot_reorder_the_file_extension() {
        assert_eq!(
            super::clean_name_candidate("\u{061c}通知\u{202e}fdp\u{2066}\u{200f}", Some("exe"))
                .as_deref(),
            Some("通知fdp.exe")
        );
    }

    #[test]
    fn capture_name_candidates_keep_original_extension_after_dotted_text() {
        let mut capture = capture("https://a.example/file.txt", "");
        capture.file_name = "browser.PDF".to_owned();
        capture.name_hints = Some(CaptureNameHints {
            page_title: Some("  通知 v2.1 / 学校\u{0085}  ".to_owned()),
            link_text: Some("报告.pdf".to_owned()),
        });

        let names = capture_name_candidates(&capture, Some("probe.zip"), true).unwrap();
        assert_eq!(names.page_title.as_deref(), Some("通知 v2.1 _ 学校.PDF"));
        assert_eq!(names.link_text.as_deref(), Some("报告.pdf"));
    }

    #[test]
    fn capture_name_candidates_skip_unusable_text_and_decode_url_extension() {
        let mut capture = capture("https://a.example/report%2Epdf?x=1", "");
        capture.file_name = ".hidden".to_owned();
        capture.name_hints = Some(CaptureNameHints {
            page_title: Some(" . \u{0000}. ".to_owned()),
            link_text: Some(" 结果\\\"?| ".to_owned()),
        });

        let names = capture_name_candidates(&capture, None, true).unwrap();
        assert_eq!(names.page_title, None);
        assert_eq!(names.link_text.as_deref(), Some("结果____.pdf"));
    }

    #[test]
    fn capture_name_candidates_use_only_contextual_type_evidence() {
        let mut capture = capture("https://a.example/download.PHP", "");
        capture.name_hints = Some(CaptureNameHints {
            page_title: Some("Source archive".to_owned()),
            link_text: Some("Actual.Tar.Gz".to_owned()),
        });
        let names = capture_name_candidates(&capture, Some("download.php"), true).unwrap();
        assert_eq!(names.page_title.as_deref(), Some("Source archive"));

        let names = capture_name_candidates(&capture, Some("public.pdf"), true).unwrap();
        assert_eq!(names.page_title.as_deref(), Some("Source archive.pdf"));

        // A POST (or an older agent that cannot establish the request method)
        // must not turn an unrelated anonymous probe's filename into an override.
        capture.plain_get = false;
        let names = capture_name_candidates(&capture, Some("public.pdf"), true).unwrap();
        assert_eq!(names.page_title.as_deref(), Some("Source archive"));

        capture.file_name = "browser.tar.gz".to_owned();
        let names = capture_name_candidates(&capture, Some("public.pdf"), false).unwrap();
        assert_eq!(names.page_title.as_deref(), Some("Source archive.tar.gz"));
        assert_eq!(names.link_text.as_deref(), Some("Actual.Tar.Gz"));
    }

    #[test]
    fn preflight_uses_the_current_routed_or_manually_chosen_directory() {
        let route = CategoryRouteDto {
            rules: vec![CategoryRuleDto {
                match_mode: "extension".to_owned(),
                extensions: vec!["pdf".to_owned()],
                save_dir: "/projects".to_owned(),
                ..CategoryRuleDto::default()
            }],
            ..CategoryRouteDto::default()
        };
        let entry = entry_of("https://a.example/get?id=123");
        let routed =
            preflight_params(&entry, "公告.pdf", "/downloads", "/downloads", Some(&route)).unwrap();
        assert_eq!(routed.save_dir, "/downloads");
        assert_eq!(routed.category_route.as_ref(), Some(&route));

        // A formerly routed directory no longer applies after an edit changes the extension.
        let changed =
            preflight_params(&entry, "公告.txt", "/projects", "/downloads", Some(&route)).unwrap();
        assert_eq!(changed.save_dir, "/downloads");

        // Selecting a directory manually must be honored even if it is a routing destination.
        let manual =
            preflight_params(&entry, "公告.txt", " /projects ", "/downloads", None).unwrap();
        assert_eq!(manual.save_dir, "/projects");
    }

    fn entry_of(url: &str) -> UrlEntry {
        UrlEntry {
            url: url.to_owned(),
            ..UrlEntry::default()
        }
    }

    fn offline_draft() -> OfflineDraft {
        OfflineDraft {
            user_agent: "UA/1".to_owned(),
            cookies: "sid=1".to_owned(),
            headers: BTreeMap::from([("X-Token".to_owned(), "t".to_owned())]),
            http_user: "alice".to_owned(),
            http_password: "pw".to_owned(),
            ..OfflineDraft::default()
        }
    }

    #[test]
    fn offline_items_pair_http_captures_and_leave_the_rest() {
        let entries = [
            entry_of("https://a.example/x?sig=1"),
            entry_of("magnet:?xt=urn:btih:abc"),
            entry_of("HTTP://b.example/y"),
        ];
        let mut captures = vec![
            capture("magnet:?xt=urn:btih:abc", ""),
            capture("https://a.example/x?sig=1", ""),
            capture("https://unrelated.example/z", ""),
        ];
        let items = build_offline_items(&entries, &mut captures, &offline_draft());
        assert_eq!(items.len(), 3);
        assert_eq!(
            items[0].capture_id.as_deref(),
            Some("tx-https://a.example/x?sig=1")
        );
        // 磁力的捕获不交给离线（留在表单里，释放时忽略）；没配对的捕获也留着。
        assert_eq!(items[1].capture_id, None);
        assert_eq!(items[2].capture_id, None);
        let left: Vec<_> = captures.iter().map(|c| c.url.as_str()).collect();
        assert_eq!(
            left,
            ["magnet:?xt=urn:btih:abc", "https://unrelated.example/z"]
        );
    }

    #[test]
    fn offline_request_goes_to_http_entries_only_and_basic_only_when_single() {
        let draft = offline_draft();
        let mut none = Vec::new();

        let single = build_offline_items(&[entry_of("https://a.example/x")], &mut none, &draft);
        let request = single[0].request.as_ref().expect("http entry has request");
        assert_eq!(request.user_agent, "UA/1");
        assert_eq!(request.cookies, "sid=1");
        assert_eq!(
            request.headers.get("X-Token").map(String::as_str),
            Some("t")
        );
        assert_eq!(request.http_user, "alice");
        assert_eq!(request.http_password, "pw");

        let batch = build_offline_items(
            &[
                entry_of("https://a.example/x"),
                entry_of("magnet:?xt=urn:btih:abc"),
            ],
            &mut none,
            &draft,
        );
        let request = batch[0].request.as_ref().expect("http entry has request");
        assert_eq!(request.cookies, "sid=1");
        assert!(request.http_user.is_empty() && request.http_password.is_empty());
        assert_eq!(batch[1].request, None);

        // 单条磁力：表单里填了也不带。
        let magnet = build_offline_items(&[entry_of("magnet:?xt=urn:btih:abc")], &mut none, &draft);
        assert_eq!(magnet[0].request, None);
    }

    #[test]
    fn offline_request_is_none_when_form_is_empty_and_lone_password_is_dropped() {
        let mut none = Vec::new();
        let empty = build_offline_items(
            &[entry_of("https://a.example/x")],
            &mut none,
            &OfflineDraft::default(),
        );
        assert_eq!(empty[0].request, None);

        let lone_password = build_offline_items(
            &[entry_of("https://a.example/x")],
            &mut none,
            &OfflineDraft {
                http_password: "pw".to_owned(),
                ..OfflineDraft::default()
            },
        );
        assert_eq!(lone_password[0].request, None);
    }

    #[test]
    fn offline_file_name_prefers_rename_only_for_single_entry() {
        let mut none = Vec::new();
        let mut named = entry_of("https://a.example/x");
        named.file_name = "out.bin".to_owned();
        let draft = OfflineDraft {
            rename: "renamed.bin".to_owned(),
            ..OfflineDraft::default()
        };
        let single = build_offline_items(std::slice::from_ref(&named), &mut none, &draft);
        assert_eq!(single[0].file_name.as_deref(), Some("renamed.bin"));
        let batch =
            build_offline_items(&[named, entry_of("https://a.example/y")], &mut none, &draft);
        assert_eq!(batch[0].file_name.as_deref(), Some("out.bin"));
        assert_eq!(batch[1].file_name, None);
    }

    #[test]
    fn referrer_reaches_the_shared_request_and_empty_stays_empty() {
        let entry = entry_of("https://a.example/x");
        let filled = build_requests(
            std::slice::from_ref(&entry),
            &DraftOptions {
                referrer: "https://site.example/video/1".to_owned(),
                ..DraftOptions::default()
            },
        );
        assert_eq!(filled.common.referrer, "https://site.example/video/1");
        assert_eq!(
            filled.request_for(&filled.items[0]).referrer,
            "https://site.example/video/1"
        );
        let batch = build_requests(
            &[entry.clone(), entry_of("https://b.example/y")],
            &DraftOptions {
                referrer: "https://site.example/p".to_owned(),
                ..DraftOptions::default()
            },
        );
        assert_eq!(batch.common.referrer, "https://site.example/p");
        let plain = build_requests(&[entry], &DraftOptions::default());
        assert_eq!(plain.common.referrer, "");
    }

    #[test]
    fn captured_referrer_only_prefills_single_capture_with_web_page() {
        let one = [entry_of("https://a.example/x")];
        let two = [
            entry_of("https://a.example/x"),
            entry_of("https://b.example/y"),
        ];
        let page = capture("https://a.example/x", " https://site.example/v/1 ");
        assert_eq!(
            captured_referrer(&one, std::slice::from_ref(&page)),
            "https://site.example/v/1"
        );
        // 批量：留空，由 agent 让各捕获沿用自己的来源页。
        assert_eq!(captured_referrer(&two, std::slice::from_ref(&page)), "");
        // 单条但不是捕获（手填链接）。
        assert_eq!(
            captured_referrer(&[entry_of("https://other.example/z")], &[page]),
            ""
        );
        // 浏览器占位 / 非 http(s) / `://` 后为空不是真实来源页。
        for junk in [
            "",
            "about:client",
            "file:///etc/passwd",
            "javascript://x",
            "https://",
        ] {
            assert_eq!(
                captured_referrer(&one, &[capture("https://a.example/x", junk)]),
                "",
                "{junk}"
            );
        }
        assert_eq!(
            captured_referrer(
                &one,
                &[capture("https://a.example/x", "HTTP://Site.example/")]
            ),
            "HTTP://Site.example/"
        );
    }

    #[test]
    fn append_entries_keeps_existing_text_verbatim_and_skips_known_urls() {
        let existing = "# mine\nhttps://a.example/one.zip\nhttps://half-typ\n";
        let text = append_entries(
            existing,
            [
                UrlEntry {
                    url: "https://a.example/one.zip".to_owned(),
                    file_name: "dup.zip".to_owned(),
                    ..UrlEntry::default()
                },
                UrlEntry {
                    url: "https://b.example/two.bin".to_owned(),
                    file_name: "two.bin".to_owned(),
                    ..UrlEntry::default()
                },
            ],
            &mut HashSet::new(),
        );
        assert_eq!(
            text,
            "# mine\nhttps://a.example/one.zip\nhttps://half-typ\nhttps://b.example/two.bin\n  out=two.bin"
        );
        assert_eq!(parse_entries(&text, false)[2].file_name, "two.bin");
        assert_eq!(
            append_entries(
                "",
                [UrlEntry {
                    url: "https://c.example/x".to_owned(),
                    ..UrlEntry::default()
                }],
                &mut HashSet::new(),
            ),
            "https://c.example/x"
        );
    }

    #[test]
    fn capture_entry_drops_only_file_names_matching_the_url_segment() {
        let name = |url, file| capture_entry(url, file).file_name;
        assert_eq!(
            name(
                "https://release.files.ghostty.org/1.3.1/Ghostty.dmg",
                "Ghostty.dmg"
            ),
            ""
        );
        assert_eq!(name("https://a.example/dl/x.zip?sig=1#top", "x.zip"), "");
        assert_eq!(
            name("https://a.example/dl/x.zip", "renamed.zip"),
            "renamed.zip"
        );
        assert_eq!(name("https://a.example/a%20b.zip", "a b.zip"), "");
        assert_eq!(name("https://x.example/%E4%B8%AD.zip", "中.zip"), "");
        assert_eq!(
            name("https://x.example/%E4%B8%AD.zip", "other.zip"),
            "other.zip"
        );
        assert_eq!(name("https://x.example/%E4%B8.zip", "%E4%B8.zip"), "");
        assert_eq!(name("https://x.example/%B6%D4.zip", "对.zip"), "对.zip");
        assert_eq!(name("https://a.example/", "index.html"), "index.html");
        assert_eq!(name("https://a.example?f=x.zip", "x.zip"), "x.zip");
    }

    #[test]
    fn strict_parse_requires_url_at_line_start_and_attaches_options() {
        let text = "https://a.example/one.zip\n  out=renamed.zip\n\tchecksum=sha-256=abc\n# comment\nsee https://b.example/skip\nMAGNET link: magnet:?xt=urn:btih:xyz\nfoo ed2k://|file|x|\nFTP://c.example/f.bin trailing";
        let entries = parse_entries(text, false);
        assert_eq!(
            entries,
            vec![
                UrlEntry {
                    url: "https://a.example/one.zip".to_owned(),
                    file_name: "renamed.zip".to_owned(),
                    checksum: "sha-256=abc".to_owned(),
                    ..UrlEntry::default()
                },
                UrlEntry {
                    url: "magnet:?xt=urn:btih:xyz".to_owned(),
                    ..UrlEntry::default()
                },
                UrlEntry {
                    url: "ed2k://|file|x|".to_owned(),
                    ..UrlEntry::default()
                },
                UrlEntry {
                    url: "FTP://c.example/f.bin".to_owned(),
                    ..UrlEntry::default()
                },
            ]
        );
    }

    #[test]
    fn parse_accepts_standalone_btih() {
        let hash = "0f17f24d7b265ff655a356f2787d3ed52ef8d3a2";
        let magnet = format!("magnet:?xt=urn:btih:{hash}");
        assert_eq!(
            super::parse_manual_input(hash, &HashSet::new(), |_| false).entries,
            [entry_of(&magnet)]
        );
    }

    #[test]
    fn parse_indented_btih_with_options() {
        let hash = "0f17f24d7b265ff655a356f2787d3ed52ef8d3a2";
        let url = format!("https://a.example/{hash}");
        let mixed = "B0ee2F31fc19C9cf45aF80871606214a5f9Dc4a6";
        let upper = hash.to_ascii_uppercase();
        let text = format!("{url}\n  checksum=sha-1={hash}\n\t{mixed}  \n  out=a.bin\n{upper}");
        for loose in [false, true] {
            let entries = parse_entries(&text, loose);
            assert_eq!(entries.len(), 3);
            assert_eq!(entries[0].url, url);
            assert_eq!(entries[0].checksum, format!("sha-1={hash}"));
            assert_eq!(entries[1].url, format!("magnet:?xt=urn:btih:{mixed}"));
            assert_eq!(entries[1].file_name, "a.bin");
            assert_eq!(entries[2].url, format!("magnet:?xt=urn:btih:{upper}"));
        }
    }

    #[test]
    fn parse_rejects_partial_or_embedded_btih() {
        let short = "a".repeat(39);
        let text = format!("{short}\n{short}00\n{short}g\nhash: {short}0\n{short}0.txt");
        assert!(parse_entries(&text, true).is_empty());
    }

    #[test]
    fn strict_parse_keeps_unencoded_spaces_inside_query() {
        let entries = parse_entries(
            "http://a.example/x.zip?n=aaa bbb ccc  \nhttps://b.example/y?q=1 2 https://c.example/z.bin",
            false,
        );
        let urls: Vec<_> = entries.iter().map(|entry| entry.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "http://a.example/x.zip?n=aaa bbb ccc",
                "https://b.example/y?q=1 2"
            ]
        );
    }

    #[test]
    fn loose_parse_extracts_inline_urls_and_trims_tail_punctuation() {
        let entries = parse_entries("see https://a.example/x.zip). next\nnothing here\n", true);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].url, "https://a.example/x.zip");
    }

    /// #696：`thunder://` 迅雷链接与 http(s)/ftp 同等识别（解封装由引擎建任务时完成）。
    #[test]
    fn parse_accepts_thunder_links() {
        let strict = parse_entries(
            "thunder://QUFodHRwOi8vYS5iL2MuemlwWlo=\n  out=c.zip\nTHUNDER://QUFodHRwOi8vYS5iL2QuemlwWlo= 迅雷\nhttps://a.example/x?q=1 2 thunder://QUFodHRwOi8vYS5iL2MuemlwWlo=",
            false,
        );
        assert_eq!(
            strict,
            vec![
                UrlEntry {
                    url: "thunder://QUFodHRwOi8vYS5iL2MuemlwWlo=".to_owned(),
                    file_name: "c.zip".to_owned(),
                    ..UrlEntry::default()
                },
                UrlEntry {
                    url: "THUNDER://QUFodHRwOi8vYS5iL2QuemlwWlo=".to_owned(),
                    ..UrlEntry::default()
                },
                UrlEntry {
                    url: "https://a.example/x?q=1 2".to_owned(),
                    ..UrlEntry::default()
                },
            ]
        );
        let loose = parse_entries("迅雷：thunder://QUFodHRwOi8vYS5iL2MuemlwWlo=.\n", true);
        assert_eq!(loose.len(), 1);
        assert_eq!(loose[0].url, "thunder://QUFodHRwOi8vYS5iL2MuemlwWlo=");
    }

    /// 从网页 / 聊天复制的链接常带前导空白或零宽字符 / BOM：仍识别为链接，选项行语义不变。
    #[test]
    fn parse_tolerates_leading_whitespace_and_invisible_chars() {
        let url = "https://a.example/x.exe";
        for text in [
            format!(" {url}"),
            format!("\t{url}"),
            format!("\u{200B}{url}"),
            format!("\u{FEFF}{url}"),
            format!("  \u{2060}{url}\u{200D}"),
        ] {
            let entries = parse_entries(&text, false);
            assert_eq!(entries.len(), 1, "{text:?}");
            assert_eq!(entries[0].url, url, "{text:?}");
        }
        let entries = parse_entries(
            "https://a.example/a\n  out=a.bin\n  https://a.example/b\n\tchecksum=md5=ff",
            false,
        );
        assert_eq!(
            entries,
            vec![
                UrlEntry {
                    url: "https://a.example/a".to_owned(),
                    file_name: "a.bin".to_owned(),
                    ..UrlEntry::default()
                },
                UrlEntry {
                    url: "https://a.example/b".to_owned(),
                    checksum: "md5=ff".to_owned(),
                    ..UrlEntry::default()
                },
            ]
        );
        assert!(parse_entries("  out=orphan.bin", false).is_empty());
    }

    #[test]
    fn import_appends_by_url_and_keeps_option_lines() {
        let merged = append_entries(
            "https://a.example/x\n  out=x.bin",
            vec![
                UrlEntry {
                    url: "https://a.example/x".to_owned(),
                    file_name: "dup.bin".to_owned(),
                    ..UrlEntry::default()
                },
                UrlEntry {
                    url: "https://b.example/y".to_owned(),
                    file_name: String::new(),
                    checksum: "md5=ff".to_owned(),
                    ..UrlEntry::default()
                },
            ],
            &mut HashSet::new(),
        );
        assert_eq!(
            merged,
            "https://a.example/x\n  out=x.bin\nhttps://b.example/y\n  checksum=md5=ff"
        );
    }

    /// TXT 导入不得改写已有文本：aria2c 命令（及其 Cookie 等头部信息）原样保留。
    #[test]
    fn import_keeps_existing_aria2c_command_and_its_hints() {
        let existing = "aria2c -x16 \\\n  --header 'Cookie: sid=abc' \\\n  -o a.zip 'https://a.example/a?t=1&u=2'";
        let imported = vec![
            UrlEntry {
                url: "https://b.example/b.zip".to_owned(),
                ..UrlEntry::default()
            },
            UrlEntry {
                url: "https://a.example/a?t=1&u=2".to_owned(),
                ..UrlEntry::default()
            },
        ];
        let text = append_entries(existing, imported, &mut HashSet::new());
        assert_eq!(text, format!("{existing}\nhttps://b.example/b.zip"));
        let parsed = parse_input(&text, false);
        assert_eq!(parsed.hints.cookie, "sid=abc");
        let urls: Vec<_> = parsed.entries.iter().map(|e| e.url.as_str()).collect();
        assert_eq!(
            urls,
            ["https://a.example/a?t=1&u=2", "https://b.example/b.zip"]
        );
        assert_eq!(parsed.entries[0].file_name, "a.zip");
    }

    #[test]
    fn proxy_choice_wire_values_match_dart() {
        assert_eq!(ProxyChoice::FollowGlobal.wire("http://m:1", "x"), "");
        assert_eq!(ProxyChoice::Direct.wire("", ""), "direct://");
        assert_eq!(ProxyChoice::System.wire("", ""), "system://");
        assert_eq!(
            ProxyChoice::GlobalManual.wire("socks5://m:1080", ""),
            "socks5://m:1080"
        );
        assert_eq!(
            ProxyChoice::Custom.wire("", "  http://c:8080 "),
            "http://c:8080"
        );
    }

    #[test]
    fn manual_proxy_url_encodes_userinfo_and_requires_host_port() {
        let mut config = BTreeMap::new();
        assert_eq!(manual_proxy_url(&config), "");
        config.insert("proxy_host".to_owned(), " 127.0.0.1 ".to_owned());
        config.insert("proxy_port".to_owned(), "1080".to_owned());
        assert_eq!(manual_proxy_url(&config), "http://127.0.0.1:1080");
        config.insert("proxy_type".to_owned(), "socks5".to_owned());
        config.insert("proxy_username".to_owned(), "us er".to_owned());
        config.insert("proxy_password".to_owned(), "p@ss".to_owned());
        assert_eq!(
            manual_proxy_url(&config),
            "socks5://us%20er:p%40ss@127.0.0.1:1080"
        );
        config.insert("proxy_port".to_owned(), "0".to_owned());
        assert_eq!(manual_proxy_url(&config), "");
    }

    #[test]
    fn ua_thread_and_checksum_helpers() {
        assert_eq!(detect_ua_preset(""), "default");
        assert_eq!(detect_ua_preset(super::UA_PRESETS[1].1), "firefox");
        assert_eq!(detect_ua_preset("FluxDown/1.0"), "custom");
        assert_eq!(ThreadChoice::from_segments(0), ThreadChoice::Auto);
        assert_eq!(ThreadChoice::from_segments(1), ThreadChoice::Preset(1));
        assert_eq!(ThreadChoice::from_segments(16), ThreadChoice::Preset(16));
        assert_eq!(ThreadChoice::from_segments(10), ThreadChoice::Custom);
        assert_eq!(custom_segments("999"), 512);
        assert_eq!(custom_segments("0"), 0);
        assert_eq!(custom_segments("abc"), 0);
        assert_eq!(checksum_spec("md5", "  "), "");
        assert_eq!(checksum_spec("sha-1", " abc "), "sha-1=abc");
    }

    #[test]
    fn single_request_applies_rename_checksum_and_auth_but_batch_does_not() {
        let options = DraftOptions {
            save_dir: "/downloads".to_owned(),
            segments: 8,
            queue_id: "later".to_owned(),
            checksum: "sha-256=deadbeef".to_owned(),
            headers: HashMap::from([("X-Test".to_owned(), "1".to_owned())]),
            start_paused: true,
            rename: "renamed.bin".to_owned(),
            http_user: "u".to_owned(),
            http_password: "p".to_owned(),
            save_site_auth: true,
            ..DraftOptions::default()
        };
        let entry = UrlEntry {
            url: "https://a.example/x".to_owned(),
            file_name: "out.bin".to_owned(),
            checksum: "md5=ff".to_owned(),
            ..UrlEntry::default()
        };
        let single = build_requests(std::slice::from_ref(&entry), &options);
        assert_eq!(single.items.len(), 1);
        assert_eq!(single.items[0].request.file_name, "renamed.bin");
        assert_eq!(single.items[0].request.checksum, "sha-256=deadbeef");
        assert_eq!(single.common.http_user, "u");
        assert!(single.common.save_site_auth);
        assert!(single.common.start_paused);
        assert_eq!(single.common.queue_id, "later");
        assert_eq!(
            single.common.headers.as_ref().and_then(|h| h.get("X-Test")),
            Some(&"1".to_owned())
        );
        // 共享选项里不带逐条字段，条目还原后才是完整请求。
        assert!(single.common.url.is_empty());
        assert!(single.common.file_name.is_empty());
        assert!(single.common.checksum.is_empty());
        let full = single.request_for(&single.items[0]);
        assert_eq!(full.url, "https://a.example/x");
        assert_eq!(full.file_name, "renamed.bin");
        assert_eq!(full.checksum, "sha-256=deadbeef");

        let batch = build_requests(&[entry.clone(), entry], &options);
        assert_eq!(batch.items.len(), 2);
        assert_eq!(batch.items[0].request.file_name, "out.bin");
        assert_eq!(batch.items[0].request.checksum, "md5=ff");
        assert_eq!(batch.common.http_user, "");
        assert!(!batch.common.save_site_auth);
        assert_eq!(batch.common.segments, 8);
    }

    #[test]
    fn full_request_applies_capture_name_without_overwriting_the_fallback() {
        let url = "https://cdn.example.test/play?signature=a%2Fb";
        let mut built = build_requests(
            &[UrlEntry {
                url: url.to_owned(),
                file_name: "browser.mp4".to_owned(),
                file_name_prefilled: true,
                ..UrlEntry::default()
            }],
            &DraftOptions::default(),
        );
        built.items[0].capture_name = Some(super::CaptureNameChoice {
            transaction_id: "capture".to_owned(),
            name: "Selected clip.mp4".into(),
        });

        let item = &built.items[0];
        let request = built.request_for(item);
        assert_eq!(request.url, url);
        assert_eq!(request.file_name, "Selected clip.mp4");
        assert_eq!(item.request.file_name, "browser.mp4");
        assert!(item.request.name_is_hint);
    }

    #[test]
    fn empty_headers_serialize_as_absent() {
        let requests = build_requests(
            &[UrlEntry {
                url: "https://a.example/x".to_owned(),
                ..UrlEntry::default()
            }],
            &DraftOptions::default(),
        );
        assert!(requests.common.headers.is_none());
    }
}
