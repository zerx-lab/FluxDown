//! BT 窗口的纯账目（无 IO）：哪些分片在窗口里、哪些 piece 的字节还在盘上（占着预留）、piece 校验通过后哪些
//! 分片凑齐了。
//!
//! - 要上传的分片按（文件序号, 分片号）即种子字节顺序排队，逐个激活；激活时打开它覆盖、还没校验的 piece。
//! - 一个 piece 的字节落在与它相交的各个分片暂存文件里（含还没激活的邻居分片，见引擎的窗口存储），所以按
//!   piece 记账：piece 从打开起占 `piece_length` 字节预留，直到与它相交、本租约要上传的分片全部传完（或这些
//!   文件被放弃）才归还。邻居分片之后激活时，已经在账上的 piece 不再重复预留。
//! - 分片覆盖的 piece 全部校验通过 = 分片暂存文件完整，可以上传。

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::Range;

use fluxdown_engine::bt_window::geometry::{TorrentGeometry, part_at};

use crate::parts;

/// 一个上传分片：种子内文件序号 + 分片号（从 1 起）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct PartKey {
    pub file: u32,
    pub number: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PartState {
    /// 排队中（字节可能已因邻居分片的 piece 落进暂存文件）。
    Todo,
    /// 窗口里，还差 `missing` 个 piece 没校验。
    Active {
        missing: u32,
    },
    /// piece 全部校验通过：上传中。
    Ready,
    Uploaded,
}

struct UpFile {
    size: u64,
    part_bytes: u64,
    /// 本租约要上传的分片（服务端已有的不在其中）。
    parts: BTreeMap<u32, PartState>,
}

impl UpFile {
    fn range(&self, number: u32) -> (u64, u64) {
        parts::part_range(number, self.size, self.part_bytes)
    }

    /// 与文件内 `[start, end)` 相交的分片号（`start < end`）。
    fn parts_between(&self, start: u64, end: u64) -> Range<u32> {
        let first = part_at(start, self.part_bytes).map_or(1, |(number, _)| number);
        let last =
            part_at(end.saturating_sub(1), self.part_bytes).map_or(first, |(number, _)| number);
        first..last.saturating_add(1)
    }
}

/// 一个本租约要上传的文件。
pub(crate) struct UploadFile {
    pub idx: u32,
    pub size: u64,
    pub part_bytes: u64,
    /// 服务端已有的分片：不排队、不上传。
    pub done_parts: BTreeSet<u32>,
}

/// 激活一个分片的结果。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Activation {
    pub part: PartKey,
    /// 要打开的 piece（新上账、还没校验的）。
    pub on: Vec<u32>,
    /// 分片的 piece 已经全部校验过：可以直接上传。
    pub ready: bool,
}

/// 放弃一个文件的结果。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Abandoned {
    /// 不再有人要、也还没校验的 piece：要关掉，草稿可删。
    pub off: Vec<u32>,
}

pub(crate) struct Window {
    geometry: TorrentGeometry,
    files: BTreeMap<u32, UpFile>,
    queue: VecDeque<PartKey>,
    verified: Vec<bool>,
    /// 字节可能在盘上、占着预留的 piece。
    live: BTreeSet<u32>,
    /// 激活过、还没传完的分片数（Active + Ready）。
    open: usize,
    /// 本次已上传分片的字节（被放弃的文件不计）。
    uploaded_bytes: u64,
}

impl Window {
    pub(crate) fn new(geometry: TorrentGeometry, mut files: Vec<UploadFile>) -> Self {
        files.sort_unstable_by_key(|file| file.idx);
        let mut queue = VecDeque::new();
        let mut map = BTreeMap::new();
        for file in files {
            let mut states = BTreeMap::new();
            for number in 1..=parts::part_count(file.size, file.part_bytes) {
                if !file.done_parts.contains(&number) {
                    states.insert(number, PartState::Todo);
                    queue.push_back(PartKey {
                        file: file.idx,
                        number,
                    });
                }
            }
            map.insert(
                file.idx,
                UpFile {
                    size: file.size,
                    part_bytes: file.part_bytes,
                    parts: states,
                },
            );
        }
        let verified = vec![false; usize::try_from(geometry.total_pieces()).unwrap_or(0)];
        Self {
            geometry,
            files: map,
            queue,
            verified,
            live: BTreeSet::new(),
            open: 0,
            uploaded_bytes: 0,
        }
    }

    /// 账上 piece 的字节上界（每个按整 `piece_length` 算）。
    pub(crate) fn live_bytes(&self) -> u64 {
        u64::try_from(self.live.len())
            .unwrap_or(u64::MAX)
            .saturating_mul(self.geometry.piece_length())
    }

    pub(crate) fn open_parts(&self) -> usize {
        self.open
    }

    /// 没有排队、也没有在窗口里的分片：本租约的上传都做完了。
    pub(crate) fn is_done(&self) -> bool {
        self.queue.is_empty() && self.open == 0
    }

    /// 文件还在窗口的上传清单里（没被放弃）。
    pub(crate) fn contains(&self, file: u32) -> bool {
        self.files.contains_key(&file)
    }

    pub(crate) fn uploaded_bytes(&self) -> u64 {
        self.uploaded_bytes
    }

    /// 分片的长度（文件不在清单里为 `None`）。
    pub(crate) fn part_len(&self, part: PartKey) -> Option<u64> {
        let (start, end) = self.files.get(&part.file)?.range(part.number);
        Some(end - start)
    }

    fn is_verified(&self, piece: u32) -> bool {
        usize::try_from(piece)
            .ok()
            .and_then(|index| self.verified.get(index))
            .copied()
            .unwrap_or(false)
    }

    fn pieces(&self, part: PartKey) -> Range<u32> {
        match self.files.get(&part.file) {
            Some(file) => {
                let (start, end) = file.range(part.number);
                self.geometry.pieces_of(part.file, start, end)
            }
            None => 0..0,
        }
    }

    /// 队首分片激活要新预留的字节（它覆盖、还不在账上的 piece）；队列空为 `None`。
    pub(crate) fn next_cost(&self) -> Option<u64> {
        let part = *self.queue.front()?;
        let fresh = self
            .pieces(part)
            .filter(|piece| !self.live.contains(piece))
            .count();
        Some(
            u64::try_from(fresh)
                .unwrap_or(u64::MAX)
                .saturating_mul(self.geometry.piece_length()),
        )
    }

    /// 激活队首分片（调用方已按 [`Self::next_cost`] 预留）。
    pub(crate) fn activate(&mut self) -> Option<Activation> {
        let part = self.queue.pop_front()?;
        let mut on = Vec::new();
        let mut missing = 0u32;
        for piece in self.pieces(part) {
            let fresh = self.live.insert(piece);
            if !self.is_verified(piece) {
                missing += 1;
                // 已在账上、没校验的 piece 已经是打开的（别的分片要它）。
                if fresh {
                    on.push(piece);
                }
            }
        }
        let state = if missing == 0 {
            PartState::Ready
        } else {
            PartState::Active { missing }
        };
        if let Some(slot) = self
            .files
            .get_mut(&part.file)
            .and_then(|file| file.parts.get_mut(&part.number))
        {
            *slot = state;
        }
        self.open += 1;
        Some(Activation {
            part,
            on,
            ready: missing == 0,
        })
    }

    /// piece 校验通过：返回因此凑齐（转为上传中）的分片。重复通知与越界序号忽略。
    pub(crate) fn piece_verified(&mut self, piece: u32) -> Vec<PartKey> {
        let Some(slot) = usize::try_from(piece)
            .ok()
            .and_then(|index| self.verified.get_mut(index))
        else {
            return Vec::new();
        };
        if *slot {
            return Vec::new();
        }
        *slot = true;
        let mut ready = Vec::new();
        for span in self.geometry.piece_spans(piece) {
            let Some(file) = self.files.get_mut(&span.file) else {
                continue;
            };
            for number in file.parts_between(span.start, span.end) {
                if let Some(state) = file.parts.get_mut(&number)
                    && let PartState::Active { missing } = *state
                {
                    if missing <= 1 {
                        *state = PartState::Ready;
                        ready.push(PartKey {
                            file: span.file,
                            number,
                        });
                    } else {
                        *state = PartState::Active {
                            missing: missing - 1,
                        };
                    }
                }
            }
        }
        ready
    }

    /// 分片已上传：返回因此不再占盘、已从账上划掉的 piece。
    pub(crate) fn uploaded(&mut self, part: PartKey) -> Vec<u32> {
        let Some(file) = self.files.get_mut(&part.file) else {
            return Vec::new();
        };
        let (start, end) = file.range(part.number);
        match file.parts.get_mut(&part.number) {
            Some(state) if *state == PartState::Ready => *state = PartState::Uploaded,
            _ => return Vec::new(),
        }
        self.open = self.open.saturating_sub(1);
        self.uploaded_bytes = self.uploaded_bytes.saturating_add(end - start);
        let candidates: Vec<u32> = self.pieces(part).collect();
        self.release_unheld(candidates)
    }

    /// 文件不再上传（服务端已落定）：移出清单与队列，划掉不再有人要的 piece。文件不在清单里为 `None`。
    pub(crate) fn abandon(&mut self, file: u32) -> Option<Abandoned> {
        let removed = self.files.remove(&file)?;
        self.queue.retain(|part| part.file != file);
        for (number, state) in &removed.parts {
            match state {
                PartState::Active { .. } | PartState::Ready => {
                    self.open = self.open.saturating_sub(1);
                }
                PartState::Uploaded => {
                    let (start, end) = removed.range(*number);
                    self.uploaded_bytes = self.uploaded_bytes.saturating_sub(end - start);
                }
                PartState::Todo => {}
            }
        }
        let range = self.geometry.pieces_of(file, 0, removed.size);
        let candidates: Vec<u32> = self.live.range(range).copied().collect();
        let released = self.release_unheld(candidates);
        let off = released
            .into_iter()
            .filter(|piece| !self.is_verified(*piece))
            .collect();
        Some(Abandoned { off })
    }

    /// 候选 piece 里已没有任何未传完分片要它的，从账上划掉并返回。
    fn release_unheld(&mut self, candidates: Vec<u32>) -> Vec<u32> {
        let mut released = Vec::new();
        for piece in candidates {
            if self.live.contains(&piece) && !self.held(piece) {
                self.live.remove(&piece);
                released.push(piece);
            }
        }
        released
    }

    /// piece 的字节还在某个要上传、没传完的分片暂存文件里。
    fn held(&self, piece: u32) -> bool {
        self.geometry.piece_spans(piece).iter().any(|span| {
            self.files.get(&span.file).is_some_and(|file| {
                file.parts_between(span.start, span.end).any(|number| {
                    file.parts
                        .get(&number)
                        .is_some_and(|state| *state != PartState::Uploaded)
                })
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use fluxdown_engine::bt_window::geometry::GeoFile;

    use super::*;

    fn geo(piece_length: u64, files: &[(u64, bool)]) -> TorrentGeometry {
        let mut offset = 0;
        let mut out = Vec::new();
        for (len, padding) in files {
            out.push(GeoFile {
                offset,
                len: *len,
                padding: *padding,
            });
            offset += len;
        }
        let pieces = u32::try_from(offset.div_ceil(piece_length)).unwrap();
        TorrentGeometry::new(piece_length, pieces, out).unwrap()
    }

    fn up(idx: u32, size: u64, part_bytes: u64, done: &[u32]) -> UploadFile {
        UploadFile {
            idx,
            size,
            part_bytes,
            done_parts: done.iter().copied().collect(),
        }
    }

    fn key(file: u32, number: u32) -> PartKey {
        PartKey { file, number }
    }

    #[test]
    fn a_piece_shared_by_two_parts_is_reserved_once_and_freed_after_both_upload() {
        // 一个 25 字节文件，piece 10、分片 12：分片 1 = [0,12) 覆盖 piece 0、1；分片 2 = [12,24) 覆盖 1、2；
        // 分片 3 = [24,25) 覆盖 2。
        let mut window = Window::new(geo(10, &[(25, false)]), vec![up(0, 25, 12, &[])]);
        assert_eq!(window.next_cost(), Some(20));
        let first = window.activate().unwrap();
        assert_eq!(
            first,
            Activation {
                part: key(0, 1),
                on: vec![0, 1],
                ready: false
            }
        );
        // 分片 2 与分片 1 共享 piece 1：只为 piece 2 预留。
        assert_eq!(window.next_cost(), Some(10));
        let second = window.activate().unwrap();
        assert_eq!(second.on, vec![2]);
        assert_eq!(window.live_bytes(), 30);
        assert!(window.piece_verified(0).is_empty());
        assert_eq!(window.piece_verified(1), vec![key(0, 1)]);
        assert_eq!(window.piece_verified(2), vec![key(0, 2)]);
        assert!(window.piece_verified(2).is_empty(), "重复通知忽略");
        // 分片 1 传完：piece 0 只属于它，归还；piece 1 分片 2 还要。
        assert_eq!(window.uploaded(key(0, 1)), vec![0]);
        assert_eq!(window.uploaded(key(0, 2)), vec![1]);
        // piece 2 还压着排队中的分片 3（字节已落进它的暂存文件）：不归还，分片 3 激活时也不再预留。
        assert_eq!(window.live_bytes(), 10);
        assert_eq!(window.next_cost(), Some(0));
        let third = window.activate().unwrap();
        assert_eq!(
            third,
            Activation {
                part: key(0, 3),
                on: vec![],
                ready: true
            }
        );
        assert_eq!(window.uploaded(key(0, 3)), vec![2]);
        assert!(window.is_done());
        assert_eq!(window.live_bytes(), 0);
        assert_eq!(window.uploaded_bytes(), 25);
    }

    #[test]
    fn many_small_files_in_one_piece_share_its_reservation() {
        // 三个 3 字节文件挤在一个 16 字节 piece 里（后面跟一个大文件）。
        let mut window = Window::new(
            geo(16, &[(3, false), (3, false), (3, false), (30, false)]),
            vec![up(0, 3, 4, &[]), up(1, 3, 4, &[]), up(2, 3, 4, &[])],
        );
        assert_eq!(window.next_cost(), Some(16));
        assert_eq!(window.activate().unwrap().on, vec![0]);
        assert_eq!(window.next_cost(), Some(0));
        assert!(window.activate().unwrap().on.is_empty());
        assert!(window.activate().unwrap().on.is_empty());
        assert_eq!(window.open_parts(), 3);
        assert_eq!(
            window.piece_verified(0),
            vec![key(0, 1), key(1, 1), key(2, 1)]
        );
        assert!(window.uploaded(key(0, 1)).is_empty());
        assert!(window.uploaded(key(1, 1)).is_empty());
        assert_eq!(window.uploaded(key(2, 1)), vec![0]);
        assert!(window.is_done());
    }

    #[test]
    fn parts_the_server_already_has_are_neither_queued_nor_holding() {
        // 分片 2 服务端已有：只传 1 与 3；piece 1 横跨分片 1/2，分片 1 传完即可归还。
        let mut window = Window::new(geo(10, &[(25, false)]), vec![up(0, 25, 12, &[2])]);
        let first = window.activate().unwrap();
        assert_eq!(first.part, key(0, 1));
        window.piece_verified(0);
        assert_eq!(window.piece_verified(1), vec![key(0, 1)]);
        assert_eq!(window.uploaded(key(0, 1)), vec![0, 1]);
        assert_eq!(window.activate().unwrap().part, key(0, 3));
        assert!(window.activate().is_none());
    }

    #[test]
    fn padding_and_unselected_neighbours_do_not_hold_a_piece() {
        // 文件 0（5 字节）+ padding（5）+ 文件 2（10，不上传）：piece 0 = 文件 0 + padding。
        let mut window = Window::new(
            geo(10, &[(5, false), (5, true), (10, false)]),
            vec![up(0, 5, 16, &[])],
        );
        assert_eq!(window.activate().unwrap().on, vec![0]);
        assert_eq!(window.piece_verified(0), vec![key(0, 1)]);
        assert_eq!(window.uploaded(key(0, 1)), vec![0]);
        assert!(window.is_done());
    }

    #[test]
    fn abandoning_a_file_closes_pieces_nobody_else_needs() {
        // 文件 0 [0,15)、文件 1 [15,30)，piece 10：piece 1 = [10,20) 跨两个文件。
        let mut window = Window::new(
            geo(10, &[(15, false), (15, false)]),
            vec![up(0, 15, 16, &[]), up(1, 15, 16, &[])],
        );
        assert_eq!(window.activate().unwrap().on, vec![0, 1]);
        assert_eq!(window.activate().unwrap().on, vec![2]);
        assert_eq!(window.piece_verified(1), Vec::<PartKey>::new());
        // 文件 1 被服务端落定：piece 2 只有它要，关掉；piece 1 文件 0 还要，留着。
        assert_eq!(window.abandon(1), Some(Abandoned { off: vec![2] }));
        assert!(!window.contains(1));
        assert_eq!(window.open_parts(), 1);
        assert_eq!(window.live_bytes(), 20);
        assert_eq!(window.piece_verified(0), vec![key(0, 1)]);
        assert_eq!(window.uploaded(key(0, 1)), vec![0, 1]);
        assert!(window.is_done());
        assert_eq!(window.abandon(1), None);
    }

    #[test]
    fn abandoning_drops_queued_parts_and_their_uploaded_bytes() {
        let mut window = Window::new(geo(10, &[(40, false)]), vec![up(0, 40, 10, &[])]);
        let first = window.activate().unwrap();
        window.piece_verified(first.on[0]);
        window.uploaded(first.part);
        assert_eq!(window.uploaded_bytes(), 10);
        assert_eq!(window.abandon(0), Some(Abandoned { off: vec![] }));
        assert_eq!(window.uploaded_bytes(), 0);
        assert!(window.is_done());
        assert_eq!(window.next_cost(), None);
    }

    #[test]
    fn empty_files_have_no_parts() {
        let window = Window::new(geo(10, &[(0, false), (10, false)]), vec![up(0, 0, 16, &[])]);
        assert!(window.is_done());
    }
}
