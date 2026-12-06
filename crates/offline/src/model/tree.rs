//! BT 多文件任务的文件夹树：由扁平的文件路径建树、折叠后的可见行、三态勾选与子树勾选。
//!
//! 路径用 `/` 分隔（空段忽略）。种子可有上千个文件，所以所有操作都是线性的：目录统计在建树时
//! 一次算好，子树 = 一段连续的文件区间（`order` 里按显示顺序排列），勾选 / 判定只扫这段区间。
//! 树的行为（子树勾选）与下载页的清单勾选一致，但在本 crate 内独立实现，不跨 capability 依赖。

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
};

use super::fetch::FileRow;

/// 超过这个文件数时，默认只展开前两层文件夹，避免首屏就铺开成千上万行。
const LARGE_TREE_FILES: usize = 300;
/// 大树默认展开的文件夹层数（顶层文件夹为第 0 层）。
const LARGE_TREE_OPEN_DEPTH: usize = 2;

/// 目录的汇总统计（含全部子孙文件）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DirStat {
    /// 文件总数。
    pub(crate) files: usize,
    /// 其中可勾选（已归档）的文件数。
    pub(crate) selectable: usize,
    /// 体积合计（饱和相加）。
    pub(crate) size: u64,
}

impl DirStat {
    fn add(&mut self, other: Self) {
        self.files += other.files;
        self.selectable += other.selectable;
        self.size = self.size.saturating_add(other.size);
    }
}

/// 目录勾选状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tri {
    Off,
    On,
    /// 部分文件被勾选。
    Partial,
}

/// 折叠后的一行。`row` 为文件在 `rows` 中的下标，`dir` 为目录下标；`depth` 从 0 起。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Item {
    Dir { dir: usize, depth: usize },
    File { row: usize, depth: usize },
}

#[derive(Debug)]
struct Dir {
    parent: usize,
    depth: usize,
    name: String,
    subdirs: Vec<usize>,
    /// 直属文件（`rows` 下标）。
    files: Vec<usize>,
    /// 子树内全部文件在 `order` 里的区间。
    span: Range<usize>,
    stat: DirStat,
}

impl Dir {
    fn new(parent: usize, depth: usize, name: &str) -> Self {
        Self {
            parent,
            depth,
            name: name.to_owned(),
            subdirs: Vec::new(),
            files: Vec::new(),
            span: 0..0,
            stat: DirStat::default(),
        }
    }
}

#[derive(Debug)]
pub(crate) struct FileTree {
    /// `dirs[0]` 是根（不显示）。
    dirs: Vec<Dir>,
    /// 每个文件行所属目录。
    row_dir: Vec<usize>,
    /// 每个文件行的末段文件名。
    row_name: Vec<String>,
    /// 全部文件行下标，按显示顺序（先子目录后直属文件）。
    order: Vec<usize>,
}

impl FileTree {
    pub(crate) fn build(rows: &[FileRow]) -> Self {
        let mut dirs = vec![Dir::new(0, 0, "")];
        let mut known: HashMap<(usize, &str), usize> = HashMap::new();
        let mut row_dir = Vec::with_capacity(rows.len());
        let mut row_name = Vec::with_capacity(rows.len());
        for (index, row) in rows.iter().enumerate() {
            let mut parts = row.path.split('/').filter(|part| !part.is_empty());
            let mut dir = 0;
            let mut name = "";
            while let Some(part) = parts.next() {
                if parts.clone().next().is_none() {
                    name = part;
                    break;
                }
                let parent = dir;
                dir = *known.entry((parent, part)).or_insert_with(|| {
                    let depth = dirs[parent].depth + 1;
                    dirs.push(Dir::new(parent, depth, part));
                    let created = dirs.len() - 1;
                    dirs[parent].subdirs.push(created);
                    created
                });
            }
            dirs[dir].files.push(index);
            dirs[dir].stat.add(DirStat {
                files: 1,
                selectable: usize::from(row.selectable()),
                size: row.size,
            });
            row_dir.push(dir);
            row_name.push(name.to_owned());
        }
        // 子目录总在父目录之后创建：倒序累加即把每个目录的统计并入父目录。
        for child in (1..dirs.len()).rev() {
            let (parent, stat) = (dirs[child].parent, dirs[child].stat);
            dirs[parent].stat.add(stat);
        }
        for dir in 0..dirs.len() {
            let mut subdirs = std::mem::take(&mut dirs[dir].subdirs);
            subdirs.sort_by_cached_key(|child| sort_key(&dirs[*child].name));
            dirs[dir].subdirs = subdirs;
            let mut files = std::mem::take(&mut dirs[dir].files);
            files.sort_by_cached_key(|file| sort_key(&row_name[*file]));
            dirs[dir].files = files;
        }
        let order = assign_spans(&mut dirs, rows.len());
        Self {
            dirs,
            row_dir,
            row_name,
            order,
        }
    }

    pub(crate) fn dir_name(&self, dir: usize) -> &str {
        self.dirs.get(dir).map_or("", |dir| dir.name.as_str())
    }

    pub(crate) fn dir_stat(&self, dir: usize) -> DirStat {
        self.dirs.get(dir).map(|dir| dir.stat).unwrap_or_default()
    }

    /// 文件的末段名（路径为空时为空串）。
    pub(crate) fn file_name(&self, row: usize) -> &str {
        self.row_name.get(row).map_or("", String::as_str)
    }

    /// 折叠后的可见行（深度优先：先子文件夹及其展开内容，后直属文件）。
    pub(crate) fn visible(&self, collapsed: &HashSet<usize>) -> Vec<Item> {
        let mut out = Vec::with_capacity(self.row_dir.len() + self.dirs.len());
        let mut stack = Vec::new();
        self.push_children(0, 0, &mut stack);
        while let Some(item) = stack.pop() {
            out.push(item);
            if let Item::Dir { dir, depth } = item
                && !collapsed.contains(&dir)
            {
                self.push_children(dir, depth + 1, &mut stack);
            }
        }
        out
    }

    /// 把目录内容按「出栈即显示顺序」压栈：先压文件（逆序），再压子目录（逆序）。
    fn push_children(&self, dir: usize, depth: usize, stack: &mut Vec<Item>) {
        let Some(node) = self.dirs.get(dir) else {
            return;
        };
        stack.extend(
            node.files
                .iter()
                .rev()
                .map(|row| Item::File { row: *row, depth }),
        );
        stack.extend(
            node.subdirs
                .iter()
                .rev()
                .map(|child| Item::Dir { dir: *child, depth }),
        );
    }

    /// 默认折叠的目录：文件不多时全部展开；很多时只展开前两层。
    pub(crate) fn default_collapsed(&self) -> HashSet<usize> {
        if self.row_dir.len() <= LARGE_TREE_FILES {
            return HashSet::new();
        }
        (1..self.dirs.len())
            // 目录自身的 `depth` 比显示层级大 1（根是 0）：显示层级 >= 展开层数的目录折叠。
            .filter(|dir| self.dirs[*dir].depth > LARGE_TREE_OPEN_DEPTH)
            .collect()
    }

    /// 目录的勾选状态；没有可勾选文件时为 `Off`。
    pub(crate) fn dir_check(&self, dir: usize, rows: &[FileRow], selected: &HashSet<u32>) -> Tri {
        let Some(node) = self.dirs.get(dir) else {
            return Tri::Off;
        };
        if node.stat.selectable == 0 {
            return Tri::Off;
        }
        let on = self
            .subtree(node.span.clone(), rows)
            .filter(|row| row.selectable() && selected.contains(&row.idx))
            .count();
        match on {
            0 => Tri::Off,
            on if on == node.stat.selectable => Tri::On,
            _ => Tri::Partial,
        }
    }

    /// 勾选 / 取消整棵子树：子树里的可勾选文件都已勾选时全部取消，否则全部勾上。
    pub(crate) fn toggle_dir(&self, dir: usize, rows: &[FileRow], selected: &mut HashSet<u32>) {
        let Some(node) = self.dirs.get(dir) else {
            return;
        };
        if node.stat.selectable == 0 {
            return;
        }
        let all_on = self.dir_check(dir, rows, selected) == Tri::On;
        for row in self
            .subtree(node.span.clone(), rows)
            .filter(|row| row.selectable())
        {
            if all_on {
                selected.remove(&row.idx);
            } else {
                selected.insert(row.idx);
            }
        }
    }

    /// 整个种子的根目录名：所有文件都在同一个顶层文件夹下时为它的名字，否则（文件直接在根下 / 分属
    /// 多个顶层文件夹 / 没有文件）为 `None`。多文件取回建成的任务组以它命名（`None` 时用任务名）。
    pub(crate) fn root_name(&self) -> Option<&str> {
        let root = self.dirs.first()?;
        match (root.subdirs.as_slice(), root.files.is_empty()) {
            ([only], true) => Some(self.dir_name(*only)),
            _ => None,
        }
    }

    /// 子树（`span` 指向 `order`）内的文件行。
    fn subtree<'a>(
        &'a self,
        span: Range<usize>,
        rows: &'a [FileRow],
    ) -> impl Iterator<Item = &'a FileRow> + 'a {
        self.order
            .get(span)
            .unwrap_or_default()
            .iter()
            .filter_map(move |index| rows.get(*index))
    }
}

/// 排序键：不区分大小写，同名时按原文稳定。
fn sort_key(name: &str) -> (String, String) {
    (name.to_lowercase(), name.to_owned())
}

/// 深度优先遍历，给每个目录分配 `order` 里的区间：子目录内容在前，直属文件在后。
/// 用显式栈，路径再深也不会爆栈。
fn assign_spans(dirs: &mut [Dir], files: usize) -> Vec<usize> {
    let mut order = Vec::with_capacity(files);
    // (目录, 下一个要进入的子目录序号)
    let mut stack: Vec<(usize, usize)> = vec![(0, 0)];
    while let Some(&(dir, next)) = stack.last() {
        if let Some(child) = dirs[dir].subdirs.get(next).copied() {
            if let Some(top) = stack.last_mut() {
                top.1 += 1;
            }
            dirs[child].span.start = order.len();
            stack.push((child, 0));
        } else {
            order.extend(dirs[dir].files.iter().copied());
            dirs[dir].span.end = order.len();
            stack.pop();
        }
    }
    order
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::fetch::FileState;

    fn row(idx: u32, path: &str, size: u64, state: FileState) -> FileRow {
        FileRow {
            idx,
            path: path.to_owned(),
            size,
            state,
        }
    }

    fn ready(idx: u32, path: &str, size: u64) -> FileRow {
        row(idx, path, size, FileState::Ready)
    }

    /// 可见行渲染成文本：目录 `name/`、文件 `name`，每层缩进两个空格。
    fn outline(tree: &FileTree, collapsed: &HashSet<usize>) -> Vec<String> {
        tree.visible(collapsed)
            .into_iter()
            .map(|item| match item {
                Item::Dir { dir, depth } => {
                    format!("{}{}/", "  ".repeat(depth), tree.dir_name(dir))
                }
                Item::File { row, depth } => {
                    format!("{}{}", "  ".repeat(depth), tree.file_name(row))
                }
            })
            .collect()
    }

    fn dir_named(tree: &FileTree, name: &str) -> usize {
        (1..tree.dirs.len())
            .find(|dir| tree.dir_name(*dir) == name)
            .unwrap()
    }

    fn season_rows() -> Vec<FileRow> {
        vec![
            ready(0, "Show/S01/e02.mkv", 200),
            ready(1, "Show/S01/e01.mkv", 100),
            ready(2, "Show/S02/e01.mkv", 300),
            row(3, "Show/S02/e02.mkv", 400, FileState::NotReady),
            ready(4, "Show/readme.txt", 5),
        ]
    }

    #[test]
    fn empty_input_builds_an_empty_tree() {
        let tree = FileTree::build(&[]);
        assert!(tree.visible(&HashSet::new()).is_empty());
        assert_eq!(tree.dir_stat(0), DirStat::default());
        assert!(tree.default_collapsed().is_empty());
        assert_eq!(tree.root_name(), None);
    }

    #[test]
    fn single_file_sits_at_the_root() {
        let rows = vec![ready(7, "movie.mkv", 42)];
        let tree = FileTree::build(&rows);
        assert_eq!(outline(&tree, &HashSet::new()), ["movie.mkv"]);
        assert_eq!(tree.dir_stat(0).files, 1);
        // 文件直接在根下：没有根目录名。
        assert_eq!(tree.root_name(), None);
    }

    #[test]
    fn folders_come_first_and_sort_case_insensitively() {
        let rows = vec![
            ready(0, "b.txt", 1),
            ready(1, "Zeta/x", 1),
            ready(2, "alpha/x", 1),
            ready(3, "A.txt", 1),
        ];
        let tree = FileTree::build(&rows);
        assert_eq!(
            outline(&tree, &HashSet::new()),
            ["alpha/", "  x", "Zeta/", "  x", "A.txt", "b.txt"]
        );
    }

    #[test]
    fn deep_paths_nest_and_odd_separators_are_ignored() {
        let rows = vec![
            ready(0, "/a//b/c/d/e.bin", 9),
            ready(1, "a/b/f.bin", 1),
            ready(2, "", 0),
            ready(3, "///", 0),
        ];
        let tree = FileTree::build(&rows);
        assert_eq!(
            outline(&tree, &HashSet::new()),
            [
                "a/",
                "  b/",
                "    c/",
                "      d/",
                "        e.bin",
                "    f.bin",
                "",
                ""
            ]
        );
        let a = dir_named(&tree, "a");
        assert_eq!(tree.dir_stat(a).files, 2);
        assert_eq!(tree.dir_stat(a).size, 10);
    }

    #[test]
    fn very_deep_paths_do_not_overflow_the_stack() {
        let path = format!("{}file", "d/".repeat(20_000));
        let rows = vec![ready(0, &path, 1)];
        let tree = FileTree::build(&rows);
        assert_eq!(tree.visible(&HashSet::new()).len(), 20_001);
        assert_eq!(tree.dir_check(1, &rows, &HashSet::new()), Tri::Off);
    }

    #[test]
    fn collapsing_a_folder_hides_its_subtree_only() {
        let rows = season_rows();
        let tree = FileTree::build(&rows);
        assert_eq!(
            outline(&tree, &HashSet::new()),
            [
                "Show/",
                "  S01/",
                "    e01.mkv",
                "    e02.mkv",
                "  S02/",
                "    e01.mkv",
                "    e02.mkv",
                "  readme.txt"
            ]
        );
        let collapsed: HashSet<usize> = [dir_named(&tree, "S01")].into();
        assert_eq!(
            outline(&tree, &collapsed),
            [
                "Show/",
                "  S01/",
                "  S02/",
                "    e01.mkv",
                "    e02.mkv",
                "  readme.txt"
            ]
        );
        let collapsed: HashSet<usize> = [dir_named(&tree, "Show")].into();
        assert_eq!(outline(&tree, &collapsed), ["Show/"]);
    }

    #[test]
    fn directory_stats_aggregate_the_whole_subtree() {
        let rows = season_rows();
        let tree = FileTree::build(&rows);
        let show = tree.dir_stat(dir_named(&tree, "Show"));
        assert_eq!((show.files, show.selectable, show.size), (5, 4, 1005));
        let s02 = tree.dir_stat(dir_named(&tree, "S02"));
        assert_eq!((s02.files, s02.selectable, s02.size), (2, 1, 700));
    }

    #[test]
    fn checking_a_folder_selects_the_subtree_and_skips_unarchived_files() {
        let rows = season_rows();
        let tree = FileTree::build(&rows);
        let show = dir_named(&tree, "Show");
        let s02 = dir_named(&tree, "S02");
        let mut selected = HashSet::new();
        assert_eq!(tree.dir_check(show, &rows, &selected), Tri::Off);

        tree.toggle_dir(s02, &rows, &mut selected);
        // 3 号未归档，不会被勾上。
        assert_eq!(selected, [2].into());
        assert_eq!(tree.dir_check(s02, &rows, &selected), Tri::On);
        assert_eq!(tree.dir_check(show, &rows, &selected), Tri::Partial);

        tree.toggle_dir(show, &rows, &mut selected);
        assert_eq!(selected, [0, 1, 2, 4].into());
        assert_eq!(tree.dir_check(show, &rows, &selected), Tri::On);

        // 全选后再点：整棵子树取消。
        tree.toggle_dir(show, &rows, &mut selected);
        assert!(selected.is_empty());
        assert_eq!(tree.dir_check(show, &rows, &selected), Tri::Off);
    }

    #[test]
    fn partial_selection_completes_instead_of_clearing() {
        let rows = season_rows();
        let tree = FileTree::build(&rows);
        let show = dir_named(&tree, "Show");
        let mut selected: HashSet<u32> = [0].into();
        assert_eq!(tree.dir_check(show, &rows, &selected), Tri::Partial);
        tree.toggle_dir(show, &rows, &mut selected);
        assert_eq!(selected, [0, 1, 2, 4].into());
    }

    #[test]
    fn folder_without_selectable_files_cannot_be_checked() {
        let rows = vec![row(0, "d/a", 1, FileState::NotReady)];
        let tree = FileTree::build(&rows);
        let mut selected = HashSet::new();
        tree.toggle_dir(1, &rows, &mut selected);
        assert!(selected.is_empty());
        assert_eq!(tree.dir_check(1, &rows, &selected), Tri::Off);
    }

    #[test]
    fn fetched_files_count_as_selectable() {
        let rows = vec![row(0, "d/a", 1, FileState::Fetched), ready(1, "d/b", 1)];
        let tree = FileTree::build(&rows);
        let mut selected = HashSet::new();
        tree.toggle_dir(1, &rows, &mut selected);
        assert_eq!(selected, [0, 1].into());
    }

    #[test]
    fn large_trees_open_only_the_first_two_levels() {
        let rows: Vec<FileRow> = (0..400)
            .map(|i| ready(i, &format!("top/mid/low/f{i}"), 1))
            .collect();
        let tree = FileTree::build(&rows);
        let collapsed = tree.default_collapsed();
        assert!(!collapsed.contains(&dir_named(&tree, "top")));
        assert!(!collapsed.contains(&dir_named(&tree, "mid")));
        assert!(collapsed.contains(&dir_named(&tree, "low")));
        assert_eq!(outline(&tree, &collapsed), ["top/", "  mid/", "    low/"]);
        // 文件不多时全部展开。
        let small = FileTree::build(&season_rows());
        assert!(small.default_collapsed().is_empty());
    }

    #[test]
    fn root_name_is_the_single_top_level_folder() {
        let tree = FileTree::build(&season_rows());
        assert_eq!(tree.root_name(), Some("Show"));
        // 深层路径：只看顶层。
        let deep = FileTree::build(&[ready(0, "a/b/c/d.bin", 1), ready(1, "a/e.bin", 1)]);
        assert_eq!(deep.root_name(), Some("a"));
    }

    #[test]
    fn root_name_is_missing_without_one_shared_top_folder() {
        let split = FileTree::build(&[ready(0, "A/x", 1), ready(1, "B/y", 1)]);
        assert_eq!(split.root_name(), None);
        let mixed = FileTree::build(&[ready(0, "A/x", 1), ready(1, "z", 1)]);
        assert_eq!(mixed.root_name(), None);
    }
}
