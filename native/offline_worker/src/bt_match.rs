//! BT 来源的内容匹配（跨来源秒传）节点语义（契约 §4）：与取数驱动无关的纯逻辑。
//!
//! 输入是文件布局（[`BtFile`]：种子内下标 / 路径 / 大小 / 是否 BEP 47 padding）、服务端指令快照
//! （[`Directives`]）与租约里已落定（`done`）的文件；输出是登记请求体、初始文件选择、还在等的文件与轮询间隔、
//! 运行中新转 `skip` 的文件、`complete` 该列的文件，以及「全部落定 -> 空 `complete`」的判定。padding 文件从不
//! 登记、不选、不进 `complete`。
//!
//! 驱动（[`crate::bt_relay`]）只负责：
//!
//! 1. 拿到种子后调 [`Registration::new`] 登记（magnet 来源另带 [`crate::content_match::torrent_info_b64`] 的结果），把应答并入
//!    [`Directives::absorb`]；
//! 2. 循环 [`plan_start`]：[`StartPlan::Wait`] 就按间隔继续 `progress` 再算，[`StartPlan::Start`] 就按
//!    [`Selection::fetch`] 只取这些文件（空 = [`Selection::is_empty`]：直接发空 `complete`）；
//! 3. 运行中每次 `progress` 应答后用 [`newly_skipped`] 找出新到的 `skip`，让取数层放弃这些文件，并把它们记入
//!    落定集合（不上传、不进 `complete`、释放它们占的窗口预留）；签分片遇到 409 `file_done` 同样把该文件记入
//!    落定集合；
//! 4. [`all_settled`] 为真就直接 `complete`（[`complete_files`] 可以为空）。
//!
//! 落定集合 = 租约里 `done` 的文件（[`settled_by_lease`]）∪ 被 `skip` 的文件 ∪ 409 `file_done` 的文件。
//!
//! `sample` 是 HTTP 取样用的：BT 没有可取样的来源区间，服务端也不会对 BT 文件下发，万一下发按 `go` 处理。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;

use crate::content_match::Directives;
use crate::source::FileLayout;
use crate::wire::{CompleteFile, DirectiveAction, FileEntry, LeasedFile, ProgressRequest};

/// 种子里的一个文件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BtFile {
    /// 种子内下标（含 padding 文件在内的枚举序号，与引擎的文件序号一致）。
    pub idx: u32,
    /// 登记用的展示路径。
    pub path: String,
    pub size: u64,
    /// BEP 47 padding 文件：引擎内部细节，不登记、不选、不记账、不进 `complete`。
    pub padding: bool,
}

impl From<&FileLayout> for BtFile {
    /// [`FileLayout`] 已经跳过了 padding。
    fn from(layout: &FileLayout) -> Self {
        Self {
            idx: layout.idx,
            path: layout.path.clone(),
            size: layout.size,
            padding: false,
        }
    }
}

/// 参与登记 / 选择 / 记账的文件（非 padding）。
fn real(files: &[BtFile]) -> impl Iterator<Item = &BtFile> {
    files.iter().filter(|file| !file.padding)
}

/// 首次登记文件清单的 `progress` 请求内容。
#[derive(Debug)]
pub struct Registration {
    entries: Vec<FileEntry>,
    total: u64,
    private: Option<bool>,
    torrent_info: Option<String>,
}

impl Registration {
    /// `files` 里的 padding 文件不登记。`private`：info 字典的 `private` 标志；
    /// `torrent_info`：magnet 来源的 [`crate::content_match::torrent_info_b64`] 结果，种子文件来源传 `None`。
    #[must_use]
    pub fn new(files: &[BtFile], private: Option<bool>, torrent_info: Option<String>) -> Self {
        let entries: Vec<FileEntry> = real(files)
            .map(|file| FileEntry {
                idx: file.idx,
                path: file.path.clone(),
                size: file.size,
                validator: None,
                evidence: None,
            })
            .collect();
        let total = entries
            .iter()
            .fold(0u64, |sum, entry| sum.saturating_add(entry.size));
        Self {
            entries,
            total,
            private,
            torrent_info,
        }
    }

    /// 已登记文件的总大小。
    #[must_use]
    pub fn total(&self) -> u64 {
        self.total
    }

    /// 登记用的 `progress` 请求体（`bytesTotal` = [`Self::total`]）。带 `torrentInfo` 的请求体序列化后超过
    /// `max_body`（节点 API 请求体上限）时去掉 `torrentInfo`：info 字典最大可到 3 MiB，base64 后约 4 MiB，
    /// 不能为了秒传线索让登记本身被拒（该任务退回只做来源键匹配）。
    #[must_use]
    pub fn request<'a>(
        &'a self,
        task_id: &'a str,
        lease_epoch: i64,
        bytes_done: u64,
        max_body: usize,
    ) -> ProgressRequest<'a> {
        let mut request = ProgressRequest {
            task_id,
            lease_epoch,
            bytes_done,
            bytes_total: Some(self.total),
            files: Some(&self.entries),
            parts: None,
            private: self.private,
            torrent_info: self.torrent_info.as_deref(),
            samples: None,
        };
        if request.torrent_info.is_some() && crate::fetch::json_len(&request) > max_body {
            request.torrent_info = None;
        }
        request
    }
}

/// 租约里服务端已落定（`done`，含内容匹配命中、且无 `doneParts`）的文件序号：不选、不取、不进 `complete`。
#[must_use]
pub fn settled_by_lease(files: &[LeasedFile]) -> BTreeSet<u32> {
    files
        .iter()
        .filter(|file| file.done)
        .map(|file| file.idx)
        .collect()
}

/// 初始文件选择。
#[derive(Debug, PartialEq, Eq)]
pub struct Selection {
    /// 要取的文件（升序）：没有落定、也没被 `skip`。
    pub fetch: Vec<u32>,
    /// 这次因 `skip` 指令排除的文件（升序，不含已在落定集合里的）：调用方把它们记入落定集合。
    pub skipped: Vec<u32>,
}

impl Selection {
    /// 没有任何文件要取：全部落定（租约 `done` 或 `skip`），直接 `complete`（`files` 为空）。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.fetch.is_empty()
    }
}

/// 开始取之前的决定。
#[derive(Debug, PartialEq, Eq)]
pub enum StartPlan {
    /// 还有文件在 `hold` 且等待预算没用完：`poll` 后再发一次 `progress`（把应答并入 [`Directives`]），然后重新
    /// [`plan_start`]。`holding` 是仍在 `hold` 的文件（升序）。
    Wait { holding: Vec<u32>, poll: Duration },
    /// 可以开始取。
    Start(Selection),
}

/// 按服务端指令决定能不能开始、开始时取哪些文件。
///
/// - `settled`（租约已落定的文件）、`skip` 的文件、padding 文件不选；
/// - 剩下的文件里有 `hold` 就等（间隔取 `pollMs`，且不超过剩余预算）；预算（每任务 45 s，自第一次 `hold`
///   起算）用完按 `go`：held 的文件也选上，之后收到的 `skip` 照样执行（[`newly_skipped`]）；
/// - `sample` 与未知动作按 `go`。
#[must_use]
pub fn plan_start(files: &[BtFile], settled: &BTreeSet<u32>, directives: &Directives) -> StartPlan {
    let actions: HashMap<u32, DirectiveAction> = directives.actions();
    let mut fetch = Vec::new();
    let mut skipped = Vec::new();
    let mut holding = Vec::new();
    for file in real(files) {
        if settled.contains(&file.idx) {
            continue;
        }
        match actions.get(&file.idx) {
            Some(DirectiveAction::Skip) => skipped.push(file.idx),
            Some(DirectiveAction::Hold) => {
                holding.push(file.idx);
                fetch.push(file.idx);
            }
            _ => fetch.push(file.idx),
        }
    }
    if !holding.is_empty() {
        let remaining = directives.hold_remaining();
        if !remaining.is_zero() {
            holding.sort_unstable();
            return StartPlan::Wait {
                holding,
                poll: directives.poll_interval().min(remaining),
            };
        }
    }
    fetch.sort_unstable();
    skipped.sort_unstable();
    StartPlan::Start(Selection { fetch, skipped })
}

/// 还没落定的文件里当前被服务端 `skip` 的那些（升序）：随时可能新到，每次 `progress` 应答后查一次；调用方
/// 把结果记入落定集合，之后同一个文件不会再出现。
#[must_use]
pub fn newly_skipped(
    files: &[BtFile],
    settled: &BTreeSet<u32>,
    directives: &Directives,
) -> Vec<u32> {
    let skipped: HashSet<u32> = directives.skipped().into_iter().collect();
    if skipped.is_empty() {
        return Vec::new();
    }
    let mut found: Vec<u32> = real(files)
        .filter(|file| !settled.contains(&file.idx) && skipped.contains(&file.idx))
        .map(|file| file.idx)
        .collect();
    found.sort_unstable();
    found
}

/// 全部（非 padding）文件都已落定（租约 `done` / `skip` 指令 / 签分片 409 `file_done`）：不必取任何字节，直接
/// 发 `complete`（`files` 为空）。没有任何非 padding 文件不算。
#[must_use]
pub fn all_settled(files: &[BtFile], settled: &BTreeSet<u32>) -> bool {
    let mut any = false;
    for file in real(files) {
        if !settled.contains(&file.idx) {
            return false;
        }
        any = true;
    }
    any
}

/// `complete` 要带的文件：没被服务端落定的（落定的文件服务端已有，不再带），按下标升序。
#[must_use]
pub fn complete_files(files: &[BtFile], settled: &BTreeSet<u32>) -> Vec<CompleteFile> {
    let mut body: Vec<CompleteFile> = real(files)
        .filter(|file| !settled.contains(&file.idx))
        .map(|file| CompleteFile {
            idx: file.idx,
            size: file.size,
        })
        .collect();
    body.sort_unstable_by_key(|file| file.idx);
    body
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;

    use super::*;
    use crate::content_match::torrent_info_b64;
    use crate::wire::ProgressResponse;

    /// 下标 0、2、3、5 是真实文件，1 与 4 是 padding。
    fn files() -> Vec<BtFile> {
        [
            (0u32, 10u64, false),
            (1, 6, true),
            (2, 20, false),
            (3, 30, false),
            (4, 2, true),
            (5, 40, false),
        ]
        .into_iter()
        .map(|(idx, size, padding)| BtFile {
            idx,
            path: format!("dir/f{idx}"),
            size,
            padding,
        })
        .collect()
    }

    fn directives(budget: Duration, raw: &str) -> Directives {
        let directives = Directives::new(budget);
        let response: ProgressResponse = serde_json::from_str(raw).unwrap();
        directives.absorb(&response);
        directives
    }

    fn set(items: &[u32]) -> BTreeSet<u32> {
        items.iter().copied().collect()
    }

    fn start(plan: StartPlan) -> Selection {
        match plan {
            StartPlan::Start(selection) => selection,
            StartPlan::Wait { .. } => panic!("no hold: must start"),
        }
    }

    #[test]
    fn without_directives_every_unsettled_real_file_is_fetched() {
        let plan = plan_start(&files(), &set(&[3]), &Directives::default());
        assert_eq!(
            plan,
            StartPlan::Start(Selection {
                fetch: vec![0, 2, 5],
                skipped: vec![],
            })
        );
    }

    #[test]
    fn skipped_and_lease_done_files_are_not_selected() {
        let directives = directives(
            Duration::from_secs(45),
            r#"{"files":[{"idx":2,"action":"skip"},{"idx":3,"action":"skip"}]}"#,
        );
        // 3 同时是租约 done 与 skip：只算落定，不重复算成新 skip。
        let selection = start(plan_start(&files(), &set(&[3]), &directives));
        assert_eq!(selection.fetch, vec![0, 5]);
        assert_eq!(selection.skipped, vec![2]);
        assert!(!selection.is_empty());
    }

    #[test]
    fn everything_skipped_or_done_selects_nothing_and_completes_empty() {
        let directives = directives(
            Duration::from_secs(45),
            r#"{"files":[{"idx":0,"action":"skip"},{"idx":2,"action":"skip"},{"idx":5,"action":"skip"}]}"#,
        );
        let selection = start(plan_start(&files(), &set(&[3]), &directives));
        assert!(selection.is_empty());
        assert_eq!(selection.skipped, vec![0, 2, 5]);
        // padding（1、4）不在落定集合里也不影响「全部落定」。
        let settled = set(&[0, 2, 3, 5]);
        assert!(all_settled(&files(), &settled));
        assert!(complete_files(&files(), &settled).is_empty());
    }

    #[test]
    fn a_hold_waits_for_the_poll_interval_capped_by_the_remaining_budget() {
        let raw = r#"{"files":[{"idx":5,"action":"hold"},{"idx":2,"action":"hold"},{"idx":0,"action":"skip"}],"pollMs":2500}"#;
        let long = directives(Duration::from_secs(45), raw);
        assert_eq!(
            plan_start(&files(), &set(&[]), &long),
            StartPlan::Wait {
                holding: vec![2, 5],
                poll: Duration::from_millis(2500),
            }
        );
        // 剩余预算比 pollMs 短：只等剩下的。
        let short = directives(Duration::from_millis(300), raw);
        let StartPlan::Wait { holding, poll } = plan_start(&files(), &set(&[]), &short) else {
            panic!("held file: must wait");
        };
        assert_eq!(holding, vec![2, 5]);
        assert!(poll <= Duration::from_millis(300), "{poll:?}");
    }

    #[test]
    fn a_hold_is_released_by_the_next_reply_that_no_longer_lists_it() {
        let directives = directives(
            Duration::from_secs(45),
            r#"{"files":[{"idx":2,"action":"hold"}],"pollMs":1000}"#,
        );
        assert!(matches!(
            plan_start(&files(), &set(&[]), &directives),
            StartPlan::Wait { .. }
        ));
        // 服务端放行：应答不再列出 2；另一个文件命中 skip。
        directives
            .absorb(&serde_json::from_str(r#"{"files":[{"idx":5,"action":"skip"}]}"#).unwrap());
        let selection = start(plan_start(&files(), &set(&[]), &directives));
        assert_eq!(selection.fetch, vec![0, 2, 3]);
        assert_eq!(selection.skipped, vec![5]);
    }

    #[test]
    fn a_hold_on_a_settled_or_padding_file_does_not_wait() {
        let directives = directives(
            Duration::from_secs(45),
            r#"{"files":[{"idx":2,"action":"hold"},{"idx":1,"action":"hold"}],"pollMs":1000}"#,
        );
        assert!(matches!(
            plan_start(&files(), &set(&[2]), &directives),
            StartPlan::Start(_)
        ));
    }

    #[test]
    fn when_the_hold_budget_runs_out_held_files_are_fetched_anyway() {
        let directives = directives(
            Duration::ZERO,
            r#"{"files":[{"idx":2,"action":"hold"},{"idx":0,"action":"skip"}],"pollMs":1000}"#,
        );
        let selection = start(plan_start(&files(), &set(&[]), &directives));
        assert_eq!(selection.fetch, vec![2, 3, 5]);
        assert_eq!(selection.skipped, vec![0]);
        // 超时之后收到的 skip 照样执行。
        let later = Directives::new(Duration::ZERO);
        later.absorb(&serde_json::from_str(r#"{"files":[{"idx":3,"action":"skip"}]}"#).unwrap());
        assert_eq!(newly_skipped(&files(), &set(&[0]), &later), vec![3]);
    }

    #[test]
    fn the_hold_budget_is_shared_across_polls() {
        let directives = directives(
            Duration::from_millis(250),
            r#"{"files":[{"idx":2,"action":"hold"}],"pollMs":1000}"#,
        );
        let StartPlan::Wait { poll, .. } = plan_start(&files(), &set(&[]), &directives) else {
            panic!("first poll: must wait");
        };
        assert!(poll <= Duration::from_millis(250));
        std::thread::sleep(Duration::from_millis(300));
        // 预算自第一次 hold 起算，用完就放行。
        let selection = start(plan_start(&files(), &set(&[]), &directives));
        assert_eq!(selection.fetch, vec![0, 2, 3, 5]);
    }

    #[test]
    fn sample_and_unknown_actions_are_treated_as_go_for_bt() {
        let directives = directives(
            Duration::from_secs(45),
            r#"{"files":[{"idx":2,"action":"sample","challenge":{"nonce":"n","ranges":[[0,1]]}},{"idx":3,"action":"teleport"}],"pollMs":1000}"#,
        );
        let selection = start(plan_start(&files(), &set(&[]), &directives));
        assert_eq!(selection.fetch, vec![0, 2, 3, 5]);
        assert!(newly_skipped(&files(), &set(&[]), &directives).is_empty());
    }

    #[test]
    fn running_skips_are_reported_only_for_unsettled_real_files() {
        let directives = directives(
            Duration::from_secs(45),
            r#"{"files":[{"idx":0,"action":"skip"},{"idx":5,"action":"skip"},{"idx":9,"action":"skip"},{"idx":1,"action":"skip"},{"idx":2,"action":"hold"}]}"#,
        );
        // 0 已落定；9 不在清单里；1 是 padding；2 只是 hold。
        assert_eq!(newly_skipped(&files(), &set(&[0]), &directives), vec![5]);
        // 记入落定集合之后不再重复报告。
        assert!(newly_skipped(&files(), &set(&[0, 5]), &directives).is_empty());
        assert!(newly_skipped(&files(), &set(&[]), &Directives::default()).is_empty());
    }

    #[test]
    fn a_file_done_report_is_just_another_settled_file() {
        // 签分片 409 `file_done`：驱动把该文件记入落定集合，之后与 skip 同样处理。
        let mut settled = set(&[0]);
        assert!(!all_settled(&files(), &settled));
        settled.insert(5);
        assert_eq!(
            complete_files(&files(), &settled),
            vec![
                CompleteFile { idx: 2, size: 20 },
                CompleteFile { idx: 3, size: 30 }
            ]
        );
    }

    #[test]
    fn settled_files_leave_the_complete_body() {
        let all = files();
        let body = complete_files(&all, &set(&[2, 5]));
        assert_eq!(
            body,
            vec![
                CompleteFile { idx: 0, size: 10 },
                CompleteFile { idx: 3, size: 30 }
            ]
        );
        assert!(!all_settled(&all, &set(&[0, 2, 3])));
        // 没有任何非 padding 文件（没登记过）不算全部落定。
        assert!(!all_settled(&[], &set(&[0])));
        let only_padding = [BtFile {
            idx: 0,
            path: "pad".to_owned(),
            size: 4,
            padding: true,
        }];
        assert!(!all_settled(&only_padding, &set(&[])));
    }

    #[test]
    fn lease_settled_files_are_the_done_ones() {
        let leased = |idx: u32, done: bool| LeasedFile {
            idx,
            path: format!("f{idx}"),
            size: 1,
            upload_id: None,
            done_parts: Vec::new(),
            done,
            part_bytes: None,
            validator: None,
        };
        let files = [leased(0, true), leased(1, false), leased(4, true)];
        assert_eq!(settled_by_lease(&files), set(&[0, 4]));
    }

    #[test]
    fn the_registration_carries_every_real_file_the_total_and_the_info_bytes() {
        let info: &[u8] =
            b"d4:name1:a6:lengthi5e12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaae";
        let mut torrent = b"d4:info".to_vec();
        torrent.extend_from_slice(info);
        torrent.push(b'e');
        let encoded = torrent_info_b64(&torrent);
        let registration = Registration::new(&files(), Some(false), encoded);
        assert_eq!(registration.total(), 100);
        let request = registration.request("task-1", 7, 12, usize::MAX);
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(json["taskId"], "task-1");
        assert_eq!(json["leaseEpoch"], 7);
        assert_eq!(json["bytesDone"], 12);
        assert_eq!(json["bytesTotal"], 100);
        assert_eq!(json["private"], false);
        let entries = json["files"].as_array().unwrap();
        let idxs: Vec<u64> = entries
            .iter()
            .map(|entry| entry["idx"].as_u64().unwrap())
            .collect();
        assert_eq!(idxs, vec![0, 2, 3, 5], "padding 不登记");
        assert_eq!(entries[1]["path"], "dir/f2");
        assert_eq!(entries[1]["size"], 20);
        let sent = STANDARD
            .decode(json["torrentInfo"].as_str().unwrap())
            .unwrap();
        assert_eq!(sent, info, "torrentInfo 必须是 info 字典的原始字节");
        // 种子文件来源不带 torrentInfo。
        let plain = Registration::new(&files(), None, None);
        let json = serde_json::to_value(plain.request("task-1", 7, 0, usize::MAX)).unwrap();
        assert!(json.get("torrentInfo").is_none());
        assert!(json.get("private").is_none());
    }

    #[test]
    fn an_oversized_torrent_info_is_dropped_so_the_registration_still_fits() {
        // 1 MiB 的 info 字典：base64 后约 1.33 MiB。
        let pieces = vec![b'a'; 20 * 52_429];
        let mut info = format!(
            "d4:name1:a6:lengthi5e12:piece lengthi16384e6:pieces{}:",
            pieces.len()
        )
        .into_bytes();
        info.extend_from_slice(&pieces);
        info.push(b'e');
        let mut torrent = b"d4:info".to_vec();
        torrent.extend_from_slice(&info);
        torrent.push(b'e');
        let registration = Registration::new(&files(), Some(false), torrent_info_b64(&torrent));
        let full = crate::fetch::json_len(&registration.request("t", 1, 0, usize::MAX));
        assert!(full > 1024 * 1024, "full = {full}");
        // 上限放得下：照带。
        let fits = registration.request("t", 1, 0, full);
        assert!(fits.torrent_info.is_some());
        // 上限放不下：去掉 torrentInfo，清单照常登记，且去掉后确实放得下。
        let limit = full - 1;
        let trimmed = registration.request("t", 1, 0, limit);
        assert!(trimmed.torrent_info.is_none());
        assert_eq!(trimmed.files.map(<[_]>::len), Some(4));
        assert!(crate::fetch::json_len(&trimmed) <= limit);
    }

    #[test]
    fn a_layout_without_padding_converts_one_to_one() {
        let layout = FileLayout {
            idx: 3,
            path: "a/b".to_owned(),
            size: 9,
        };
        assert_eq!(
            BtFile::from(&layout),
            BtFile {
                idx: 3,
                path: "a/b".to_owned(),
                size: 9,
                padding: false,
            }
        );
    }
}
