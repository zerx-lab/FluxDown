//! 内容匹配（跨来源秒传）的节点侧公共件，HTTP 中转与 BT 驱动共用。
//!
//! - [`Directives`]：服务端在 `progress` 应答里下发的文件指令（`hold` / `sample` / `skip`）的最新快照，
//!   以及「等指令」的 45 秒预算。每个任务一份，由 [`crate::fetch::Reporter`] 与各轨的取样门共享；
//!   任何一次 `progress` 应答都经 [`Directives::absorb`] 更新它。
//! - [`info_dict_bytes`] / [`torrent_info_b64`]：从 `.torrent` 字节里取 info 字典的**原始字节**
//!   （不重新编码）。magnet 来源登记文件清单时同一个请求带上它（`torrentInfo`），服务端重算 SHA-1
//!   与 infohash 相符才收。

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::wire::{
    DirectiveAction, FileDirective, MAX_TORRENT_INFO_BYTES, ProgressResponse, SampleChallenge,
};

/// 一个任务等服务端指令（`hold` / `sample`）的总时长上限：超过就照常取，免得服务端迟迟不放行时
/// 整个任务干等。
pub const HOLD_BUDGET: Duration = Duration::from_secs(45);
/// 服务端没给 `pollMs` 时的轮询间隔。
const DEFAULT_POLL: Duration = Duration::from_secs(1);
const MIN_POLL: Duration = Duration::from_millis(200);
const MAX_POLL: Duration = Duration::from_secs(5);

#[derive(Default)]
struct State {
    files: Vec<FileDirective>,
    poll_ms: Option<u64>,
    /// 首次开始等指令的时刻 + [`HOLD_BUDGET`]。
    deadline: Option<Instant>,
}

/// 服务端文件指令的最新快照。
pub struct Directives {
    state: Mutex<State>,
    /// 等指令的总时长上限。
    budget: Duration,
}

impl Default for Directives {
    fn default() -> Self {
        Self::new(HOLD_BUDGET)
    }
}

impl Directives {
    #[must_use]
    pub fn new(budget: Duration) -> Self {
        Self {
            state: Mutex::new(State::default()),
            budget,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 并入一次 `progress` 应答：应答里的 `files` 永远是完整的非默认清单，整体替换。
    pub fn absorb(&self, response: &ProgressResponse) {
        let mut state = self.lock();
        state.files.clone_from(&response.files);
        state.poll_ms = response.poll_ms;
    }

    /// 某个文件当前的指令（没有列出 = `go`）与取样挑战（仅 `sample`）。
    #[must_use]
    pub fn action(&self, idx: u32) -> (DirectiveAction, Option<SampleChallenge>) {
        self.lock()
            .files
            .iter()
            .find(|file| file.idx == idx)
            .map_or((DirectiveAction::Go, None), |file| {
                (file.action, file.challenge.clone())
            })
    }

    /// 当前全部非默认指令的 `文件序号 -> 动作`（一次拿全，文件很多时比逐个 [`Self::action`] 便宜）。
    #[must_use]
    pub fn actions(&self) -> HashMap<u32, DirectiveAction> {
        self.lock()
            .files
            .iter()
            .map(|file| (file.idx, file.action))
            .collect()
    }

    /// 当前全部 `skip` 的文件序号。
    #[must_use]
    pub fn skipped(&self) -> Vec<u32> {
        self.lock()
            .files
            .iter()
            .filter(|file| file.action == DirectiveAction::Skip)
            .map(|file| file.idx)
            .collect()
    }

    /// 等指令期间两次 `progress` 的间隔：服务端建议的 `pollMs`，限制在 200 ms 到 5 s 之间。
    #[must_use]
    pub fn poll_interval(&self) -> Duration {
        self.lock()
            .poll_ms
            .map_or(DEFAULT_POLL, Duration::from_millis)
            .clamp(MIN_POLL, MAX_POLL)
    }

    /// 等指令的剩余预算；第一次调用起算 [`HOLD_BUDGET`]。耗尽返回零，调用方就不再等、照常取。
    #[must_use]
    pub fn hold_remaining(&self) -> Duration {
        let now = Instant::now();
        let deadline = *self.lock().deadline.get_or_insert(now + self.budget);
        deadline.saturating_duration_since(now)
    }
}

/// bencode 嵌套深度上限（种子是不可信输入，不能让递归爆栈）。
const MAX_DEPTH: usize = 64;

/// `<长度>:<字节>` 字符串：返回字节与下一个位置。
fn byte_string(data: &[u8], pos: usize) -> Option<(&[u8], usize)> {
    let rest = data.get(pos..)?;
    let colon = rest.iter().position(|&byte| byte == b':')?;
    let digits = rest.get(..colon)?;
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let len: usize = std::str::from_utf8(digits).ok()?.parse().ok()?;
    let start = pos.checked_add(colon)?.checked_add(1)?;
    let end = start.checked_add(len)?;
    Some((data.get(start..end)?, end))
}

/// 跳过 `pos` 处的一个 bencode 值，返回它之后的位置；格式不对返回 `None`。
fn skip_value(data: &[u8], pos: usize, depth: usize) -> Option<usize> {
    if depth > MAX_DEPTH {
        return None;
    }
    match *data.get(pos)? {
        b'i' => {
            let rest = data.get(pos + 1..)?;
            let end = rest.iter().position(|&byte| byte == b'e')?;
            let number = rest.get(..end)?;
            let body = number.strip_prefix(b"-").unwrap_or(number);
            if body.is_empty() || !body.iter().all(u8::is_ascii_digit) {
                return None;
            }
            Some(pos + 1 + end + 1)
        }
        b'l' => {
            let mut cursor = pos + 1;
            while *data.get(cursor)? != b'e' {
                cursor = skip_value(data, cursor, depth + 1)?;
            }
            Some(cursor + 1)
        }
        b'd' => {
            let mut cursor = pos + 1;
            while *data.get(cursor)? != b'e' {
                let (_, after_key) = byte_string(data, cursor)?;
                cursor = skip_value(data, after_key, depth + 1)?;
            }
            Some(cursor + 1)
        }
        b'0'..=b'9' => byte_string(data, pos).map(|(_, end)| end),
        _ => None,
    }
}

/// `.torrent` 顶层字典里 `info` 值的**原始字节**（定位区间，不解码也不重新编码，infohash 才对得上）。
/// 不是合法的 bencode 字典、或没有 `info` 返回 `None`。
#[must_use]
pub fn info_dict_bytes(torrent: &[u8]) -> Option<&[u8]> {
    if *torrent.first()? != b'd' {
        return None;
    }
    let mut cursor = 1;
    while *torrent.get(cursor)? != b'e' {
        let (key, value_start) = byte_string(torrent, cursor)?;
        let value_end = skip_value(torrent, value_start, 1)?;
        if key == b"info" {
            // `info` 必须是字典。
            return torrent
                .get(value_start..value_end)
                .filter(|value| value.first() == Some(&b'd'));
        }
        cursor = value_end;
    }
    None
}

/// 登记 magnet 来源的文件清单时带上的 `torrentInfo`：info 字典原始字节的标准 base64。
/// 取不到 info、或原始字节超过 [`MAX_TORRENT_INFO_BYTES`] 返回 `None`（不带，该任务只做来源键匹配）。
#[must_use]
pub fn torrent_info_b64(torrent: &[u8]) -> Option<String> {
    let info = info_dict_bytes(torrent)?;
    (info.len() <= MAX_TORRENT_INFO_BYTES).then(|| STANDARD.encode(info))
}

/// info 字典里 `name` 键的值（UTF-8）：多文件种子的容器目录名，也是登记文件路径的前缀。
/// 没有 `name`、不是合法 UTF-8 或 `.torrent` 不合法返回 `None`。
#[must_use]
pub fn info_name(torrent: &[u8]) -> Option<String> {
    let info = info_dict_bytes(torrent)?;
    let mut cursor = 1;
    while *info.get(cursor)? != b'e' {
        let (key, value_start) = byte_string(info, cursor)?;
        if key == b"name" {
            let (value, _) = byte_string(info, value_start)?;
            return std::str::from_utf8(value).ok().map(str::to_owned);
        }
        cursor = skip_value(info, value_start, 2)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(raw: &str) -> ProgressResponse {
        serde_json::from_str(raw).unwrap()
    }

    #[test]
    fn directives_replace_wholesale_and_unlisted_files_are_go() {
        let directives = Directives::default();
        assert_eq!(directives.action(0).0, DirectiveAction::Go);
        directives.absorb(&response(
            r#"{"files":[{"idx":0,"action":"skip"},{"idx":1,"action":"hold"}],"pollMs":50}"#,
        ));
        assert_eq!(directives.action(0).0, DirectiveAction::Skip);
        assert_eq!(directives.action(1).0, DirectiveAction::Hold);
        assert_eq!(directives.skipped(), vec![0]);
        // pollMs 限制在 200 ms .. 5 s。
        assert_eq!(directives.poll_interval(), MIN_POLL);
        // 下一次应答是完整清单：不再列出 = 回到 go。
        directives.absorb(&response(
            r#"{"files":[{"idx":1,"action":"hold"}],"pollMs":60000}"#,
        ));
        assert_eq!(directives.action(0).0, DirectiveAction::Go);
        assert_eq!(directives.poll_interval(), MAX_POLL);
        directives.absorb(&response("{}"));
        assert_eq!(directives.action(1).0, DirectiveAction::Go);
        assert_eq!(directives.poll_interval(), DEFAULT_POLL);
    }

    #[test]
    fn the_hold_budget_starts_at_the_first_wait_and_runs_out() {
        let directives = Directives::default();
        let first = directives.hold_remaining();
        assert!(first > HOLD_BUDGET - Duration::from_secs(1) && first <= HOLD_BUDGET);
        directives.lock().deadline = Some(Instant::now());
        assert!(directives.hold_remaining().is_zero());
    }

    #[test]
    fn info_dict_bytes_returns_the_raw_span_without_re_encoding() {
        // info 里的键不按字典序（不规范但合法）：重新编码会改变字节，所以必须取原始区间。
        let info: &[u8] =
            b"d4:name1:a6:lengthi5e12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaae";
        let mut torrent = b"d8:announce3:udp4:info".to_vec();
        torrent.extend_from_slice(info);
        torrent.extend_from_slice(b"13:creation datei1e4:zzzzle5:extrad1:ai1eee");
        torrent.push(b'e');
        assert_eq!(info_dict_bytes(&torrent), Some(info));
        let encoded = torrent_info_b64(&torrent).unwrap();
        assert_eq!(STANDARD.decode(encoded).unwrap(), info);
    }

    #[test]
    fn info_dict_bytes_rejects_malformed_and_infoless_torrents() {
        for bad in [
            &b""[..],
            b"i3e",
            b"de",
            b"d4:infoi3e",
            b"d4:info5:ab",
            b"d3:foo3:bare",
            b"d4:infod1:a1:b",
        ] {
            assert_eq!(
                info_dict_bytes(bad),
                None,
                "{:?}",
                String::from_utf8_lossy(bad)
            );
        }
        // 嵌套过深不能爆栈。
        let mut deep = b"d4:info".to_vec();
        deep.extend(std::iter::repeat_n(b'l', 10_000));
        assert_eq!(info_dict_bytes(&deep), None);
    }

    #[test]
    fn an_oversized_info_dict_is_not_reported() {
        let mut torrent = b"d4:infod1:a".to_vec();
        let blob = vec![b'x'; MAX_TORRENT_INFO_BYTES];
        torrent.extend_from_slice(format!("{}:", blob.len()).as_bytes());
        torrent.extend_from_slice(&blob);
        torrent.extend_from_slice(b"ee");
        assert!(info_dict_bytes(&torrent).is_some());
        assert_eq!(torrent_info_b64(&torrent), None);
    }

    #[test]
    fn info_name_reads_the_container_name_and_ignores_other_keys() {
        let mut torrent = b"d8:announce3:udp4:infod5:filesld6:lengthi5e4:pathl1:aeee4:name5:Album12:piece lengthi16e6:pieces20:".to_vec();
        torrent.extend_from_slice(&[b'x'; 20]);
        torrent.extend_from_slice(b"ee");
        assert_eq!(info_name(&torrent).as_deref(), Some("Album"));
        // 没有 name / name 不是 UTF-8 / 不是种子。
        assert_eq!(info_name(b"d4:infod1:ai1eee"), None);
        assert_eq!(info_name(b"d4:infod4:name2:\xff\xfeee"), None);
        assert_eq!(info_name(b"d3:foo3:bare"), None);
    }
}
