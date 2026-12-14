//! BT picker state: immutable torrent identities, cached tree/filter rows and full-selection totals.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};

use fluxdown_protocol::{BtFileDto, CustomCategoryDto};

use super::CategoryIndex;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum FileCategory {
    #[default]
    All,
    Video,
    Subtitle,
    Audio,
    Image,
    Other,
}

impl FileCategory {
    pub(crate) const ALL: [Self; 6] = [
        Self::All,
        Self::Video,
        Self::Subtitle,
        Self::Audio,
        Self::Image,
        Self::Other,
    ];

    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::All => "btFileFilterAll",
            Self::Video => "btFileFilterVideo",
            Self::Subtitle => "btFileFilterSubtitle",
            Self::Audio => "btFileFilterAudio",
            Self::Image => "btFileFilterImage",
            Self::Other => "btFileFilterOther",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SortColumn {
    #[default]
    Name,
    Size,
    Type,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SortDirection {
    #[default]
    Original,
    Ascending,
    Descending,
}

impl SortDirection {
    pub(crate) fn next(self) -> Self {
        match self {
            Self::Original => Self::Ascending,
            Self::Ascending => Self::Descending,
            Self::Descending => Self::Original,
        }
    }

    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Original => "btFileSortOriginal",
            Self::Ascending => "btFileSortAscending",
            Self::Descending => "btFileSortDescending",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NodeCheck {
    None,
    Some,
    All,
}

pub(crate) struct SelectionNode {
    pub(crate) path: String,
    pub(crate) name: String,
    // The torrent file size, or the sum of matching descendants for a directory.
    size: u128,
    pub(crate) index: Option<i32>,
    parent: Option<usize>,
    children: Vec<usize>,
    name_lower: String,
    path_lower: String,
    extension: String,
    category: FileCategory,
    rule: usize,
    matching_count: usize,
    matching_selected: usize,
}

impl SelectionNode {
    pub(crate) fn is_directory(&self) -> bool {
        self.index.is_none()
    }

    pub(crate) fn visible_size(&self) -> u64 {
        self.size.min(u128::from(u64::MAX)) as u64
    }

    pub(crate) fn check(&self) -> NodeCheck {
        if self.matching_selected == 0 {
            NodeCheck::None
        } else if self.matching_selected == self.matching_count {
            NodeCheck::All
        } else {
            NodeCheck::Some
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VisibleRow {
    pub(crate) node: usize,
    pub(crate) depth: usize,
}

pub(crate) struct BtSelection {
    pub(crate) nodes: Vec<SelectionNode>,
    pub(crate) visible: Vec<VisibleRow>,
    pub(crate) extensions: Vec<String>,
    pub(crate) category: FileCategory,
    pub(crate) extension: String,
    pub(crate) sort_column: SortColumn,
    pub(crate) sort_direction: SortDirection,
    pub(crate) category_rules: Vec<CustomCategoryDto>,
    pub(crate) rule_counts: Vec<usize>,
    pub(crate) picked_rules: HashSet<usize>,
    pub(crate) min_size: u64,
    pub(crate) filters_enabled: bool,
    roots: Vec<usize>,
    file_nodes: HashMap<i32, usize>,
    selected: BTreeSet<i32>,
    selected_size: u128,
    collapsed: HashSet<usize>,
    matching: Vec<usize>,
    visible_files: Vec<usize>,
    query: String,
    anchor: Option<usize>,
}

impl BtSelection {
    pub(crate) fn new(
        files: &[BtFileDto],
        selected: impl IntoIterator<Item = i32>,
        mut categories: Vec<CustomCategoryDto>,
    ) -> Self {
        categories.sort_by_key(|category| category.position);
        let other = categories
            .iter()
            .position(|category| category.builtin_type.as_deref() == Some("other"))
            .unwrap_or(categories.len());
        let category_index = CategoryIndex::from_dtos(categories);
        let mut model = Self {
            nodes: Vec::new(),
            visible: Vec::new(),
            extensions: Vec::new(),
            category: FileCategory::All,
            extension: String::new(),
            sort_column: SortColumn::Name,
            sort_direction: SortDirection::Original,
            category_rules: Vec::new(),
            rule_counts: vec![0; category_index.rules().len().max(other + 1)],
            picked_rules: HashSet::new(),
            min_size: 0,
            filters_enabled: true,
            roots: Vec::new(),
            file_nodes: HashMap::new(),
            selected: BTreeSet::new(),
            selected_size: 0,
            collapsed: HashSet::new(),
            matching: Vec::new(),
            visible_files: Vec::new(),
            query: String::new(),
            anchor: None,
        };
        let mut directories = HashMap::<String, usize>::new();
        let mut extensions = BTreeSet::new();
        for file in files {
            let mut parent = None;
            let mut path = String::new();
            let mut parts = file.path.split(['/', '\\']).peekable();
            while let Some(part) = parts.next() {
                if parts.peek().is_some() {
                    if !path.is_empty() {
                        path.push('/');
                    }
                    path.push_str(part);
                    let id = if let Some(id) = directories.get(&path) {
                        *id
                    } else {
                        let id = model.add_node(path.clone(), part.to_owned(), parent, None, 0);
                        directories.insert(path.clone(), id);
                        id
                    };
                    parent = Some(id);
                } else {
                    let id = model.add_node(
                        file.path.clone(),
                        part.to_owned(),
                        parent,
                        Some(file.index),
                        file.size.max(0) as u128,
                    );
                    model.file_nodes.insert(file.index, id);
                    if !model.nodes[id].extension.is_empty() {
                        extensions.insert(model.nodes[id].extension.clone());
                    }
                    let rule = category_index
                        .rule_index_for_file_name(part)
                        .unwrap_or(other);
                    model.nodes[id].rule = rule;
                    model.rule_counts[rule] += 1;
                }
            }
        }
        model.category_rules = category_index.into_dtos();
        model.extensions = extensions.into_iter().collect();
        for index in selected {
            if let Some(&id) = model.file_nodes.get(&index) {
                model.set_file(id, true);
            }
        }
        model.sort_rows();
        model.filter_rows();
        model
    }

    fn add_node(
        &mut self,
        path: String,
        name: String,
        parent: Option<usize>,
        index: Option<i32>,
        size: u128,
    ) -> usize {
        let extension = name
            .rsplit_once('.')
            .filter(|(stem, _)| index.is_some() && !stem.is_empty())
            .map_or_else(String::new, |(_, ext)| ext.to_lowercase());
        let category = category_for_extension(&extension);
        let id = self.nodes.len();
        self.nodes.push(SelectionNode {
            path_lower: path.to_lowercase(),
            name_lower: name.to_lowercase(),
            path,
            name,
            size,
            index,
            parent,
            children: Vec::new(),
            extension,
            category,
            rule: 0,
            matching_count: 0,
            matching_selected: 0,
        });
        if let Some(parent) = parent {
            self.nodes[parent].children.push(id);
        } else {
            self.roots.push(id);
        }
        id
    }

    pub(crate) fn file_count(&self) -> usize {
        self.file_nodes.len()
    }

    pub(crate) fn selected_count(&self) -> usize {
        self.selected.len()
    }

    pub(crate) fn selected_size(&self) -> u64 {
        self.selected_size.min(u64::MAX as u128) as u64
    }

    pub(crate) fn selected_indices(&self) -> Vec<i32> {
        self.selected.iter().copied().collect()
    }

    pub(crate) fn set_query(&mut self, query: &str) {
        let query = query.trim().to_lowercase();
        if query != self.query {
            self.query = query;
            self.filter_rows();
        }
    }

    pub(crate) fn set_category(&mut self, category: FileCategory) {
        self.category = category;
        self.filter_rows();
    }

    pub(crate) fn set_extension(&mut self, extension: &str) {
        self.extension = extension.to_lowercase();
        self.filter_rows();
    }

    pub(crate) fn set_filters_enabled(&mut self, enabled: bool) {
        self.filters_enabled = enabled;
        self.filter_rows();
    }

    pub(crate) fn toggle_rule(&mut self, rule: usize) {
        if !self.picked_rules.remove(&rule) {
            self.picked_rules.insert(rule);
        }
        self.filter_rows();
    }

    pub(crate) fn set_min_size(&mut self, bytes: u64) {
        self.min_size = bytes;
        self.filter_rows();
    }

    pub(crate) fn is_filtered(&self) -> bool {
        self.filters_enabled
            && (!self.query.is_empty()
                || self.category != FileCategory::All
                || !self.extension.is_empty()
                || !self.picked_rules.is_empty()
                || self.min_size > 0)
    }

    pub(crate) fn cycle_sort(&mut self, column: SortColumn) {
        self.sort_direction = if self.sort_column == column {
            self.sort_direction.next()
        } else {
            SortDirection::Ascending
        };
        self.sort_column = column;
        self.sort_rows();
        self.flatten();
    }

    pub(crate) fn expanded(&self, id: usize) -> bool {
        self.is_filtered() || !self.collapsed.contains(&id)
    }

    pub(crate) fn toggle_expanded(&mut self, id: usize) {
        if !self.collapsed.remove(&id) {
            self.collapsed.insert(id);
        }
        self.flatten();
    }

    pub(crate) fn set_matching(&mut self, checked: bool) {
        // Work on stable node identities; hidden/collapsed matches are deliberately included.
        for position in 0..self.matching.len() {
            self.set_file(self.matching[position], checked);
        }
    }

    pub(crate) fn toggle_node(&mut self, id: usize, shift: bool) {
        let checked = self.nodes[id].check() != NodeCheck::All;
        if self.nodes[id].is_directory() {
            let mut stack = vec![id];
            while let Some(node) = stack.pop() {
                if self.nodes[node].matching_count == 0 {
                    continue;
                }
                if self.nodes[node].is_directory() {
                    stack.extend(self.nodes[node].children.iter().copied());
                } else {
                    self.set_file(node, checked);
                }
            }
            return;
        }
        if shift
            && let Some(anchor) = self.anchor
            && let Some(start) = self.visible_files.iter().position(|node| *node == anchor)
            && let Some(end) = self.visible_files.iter().position(|node| *node == id)
        {
            for position in start.min(end)..=start.max(end) {
                self.set_file(self.visible_files[position], checked);
            }
        } else {
            self.set_file(id, checked);
        }
        self.anchor = Some(id);
    }

    fn set_file(&mut self, id: usize, checked: bool) {
        let Some(index) = self.nodes[id].index else {
            return;
        };
        let changed = if checked {
            self.selected.insert(index)
        } else {
            self.selected.remove(&index)
        };
        if !changed {
            return;
        }
        if checked {
            self.selected_size += self.nodes[id].size;
        } else {
            self.selected_size -= self.nodes[id].size;
        }
        if self.nodes[id].matching_count > 0 {
            let mut node = Some(id);
            while let Some(id) = node {
                if checked {
                    self.nodes[id].matching_selected += 1;
                } else {
                    self.nodes[id].matching_selected -= 1;
                }
                node = self.nodes[id].parent;
            }
        }
    }

    fn filter_rows(&mut self) {
        self.matching.clear();
        let filtered = self.is_filtered();
        for (id, node) in self.nodes.iter_mut().enumerate() {
            if node.is_directory() {
                node.size = 0;
            }
            let matches = node.index.is_some()
                && (!filtered
                    || ((self.query.is_empty() || node.path_lower.contains(&self.query))
                        && (self.category == FileCategory::All || self.category == node.category)
                        && (self.extension.is_empty() || self.extension == node.extension)
                        && (self.picked_rules.is_empty()
                            || self.picked_rules.contains(&node.rule))
                        && node.size >= u128::from(self.min_size)));
            node.matching_count = usize::from(matches);
            node.matching_selected = usize::from(
                matches
                    && node
                        .index
                        .is_some_and(|index| self.selected.contains(&index)),
            );
            if matches {
                self.matching.push(id);
            }
        }
        // Parents precede children, so each matching subtree is counted once.
        for id in (0..self.nodes.len()).rev() {
            let node = &self.nodes[id];
            if node.matching_count > 0
                && let Some(parent) = node.parent
            {
                let (count, selected, size) =
                    (node.matching_count, node.matching_selected, node.size);
                let parent = &mut self.nodes[parent];
                parent.matching_count += count;
                parent.matching_selected += selected;
                parent.size += size;
            }
        }
        if self.sort_column == SortColumn::Size && self.sort_direction != SortDirection::Original {
            self.sort_rows();
        }
        self.flatten();
    }

    fn sort_rows(&mut self) {
        let column = self.sort_column;
        let direction = self.sort_direction;
        // Temporarily take each sibling vector, so comparison borrows the immutable node table.
        for id in 0..self.nodes.len() {
            let mut children = std::mem::take(&mut self.nodes[id].children);
            children.sort_unstable_by(|a, b| compare_nodes(&self.nodes, *a, *b, column, direction));
            self.nodes[id].children = children;
        }
        self.roots
            .sort_unstable_by(|a, b| compare_nodes(&self.nodes, *a, *b, column, direction));
    }

    fn flatten(&mut self) {
        self.visible.clear();
        self.visible_files.clear();
        let mut stack: Vec<_> = self.roots.iter().rev().map(|id| (*id, 0)).collect();
        let filtered = self.is_filtered();
        while let Some((id, depth)) = stack.pop() {
            let node = &self.nodes[id];
            if node.matching_count == 0 {
                continue;
            }
            self.visible.push(VisibleRow { node: id, depth });
            if node.is_directory() {
                if filtered || !self.collapsed.contains(&id) {
                    stack.extend(node.children.iter().rev().map(|child| (*child, depth + 1)));
                }
            } else {
                self.visible_files.push(id);
            }
        }
    }
}

fn compare_nodes(
    nodes: &[SelectionNode],
    a: usize,
    b: usize,
    column: SortColumn,
    direction: SortDirection,
) -> Ordering {
    let left = &nodes[a];
    let right = &nodes[b];
    right
        .is_directory()
        .cmp(&left.is_directory())
        .then_with(|| {
            let order = match direction {
                SortDirection::Original => Ordering::Equal,
                _ => match column {
                    SortColumn::Name => left.name_lower.cmp(&right.name_lower),
                    SortColumn::Size => left.size.cmp(&right.size),
                    SortColumn::Type => left.extension.cmp(&right.extension),
                },
            };
            if direction == SortDirection::Descending {
                order.reverse()
            } else {
                order
            }
        })
        .then_with(|| a.cmp(&b))
}

fn category_for_extension(extension: &str) -> FileCategory {
    match extension {
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "webm" | "m4v" | "ts" | "m2ts" | "mpeg" | "mpg"
        | "flv" | "rmvb" | "3gp" => FileCategory::Video,
        "srt" | "ass" | "ssa" | "sub" | "vtt" | "smi" | "idx" | "sup" => FileCategory::Subtitle,
        "mp3" | "flac" | "aac" | "m4a" | "wav" | "ogg" | "opus" | "ape" | "wma" | "aiff" => {
            FileCategory::Audio
        }
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "svg" | "avif" | "heic" | "tif"
        | "tiff" => FileCategory::Image,
        _ => FileCategory::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::{BtSelection, FileCategory, NodeCheck, SortColumn, SortDirection};
    use fluxdown_protocol::BtFileDto;
    use serde::Deserialize;

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Fixture {
        files: Vec<BtFileDto>,
        cases: Vec<Case>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Case {
        name: String,
        query: Option<String>,
        category: Option<String>,
        extension: Option<String>,
        sort: Option<Sort>,
        collapsed: Option<Vec<String>>,
        selected: Vec<i32>,
        expected_matching: Vec<i32>,
        expected_visible: Vec<i32>,
        expected_count: usize,
        expected_size: u64,
    }
    #[derive(Deserialize)]
    struct Sort {
        column: String,
        direction: String,
    }

    fn fixture() -> Fixture {
        serde_json::from_str(include_str!("../../tests/fixtures/bt_selection_cases.json")).unwrap()
    }

    #[test]
    fn shared_selection_cases_preserve_torrent_identity_and_full_totals() {
        let fixture = fixture();
        for case in fixture.cases {
            let mut model = BtSelection::new(&fixture.files, case.selected, Vec::new());
            if let Some(query) = case.query {
                model.set_query(&query);
            }
            if let Some(category) = case.category {
                model.set_category(match category.as_str() {
                    "video" => FileCategory::Video,
                    "subtitle" => FileCategory::Subtitle,
                    "audio" => FileCategory::Audio,
                    "image" => FileCategory::Image,
                    "other" => FileCategory::Other,
                    _ => FileCategory::All,
                });
            }
            if let Some(extension) = case.extension {
                model.set_extension(&extension);
            }
            if let Some(sort) = case.sort {
                model.sort_column = if sort.column == "size" {
                    SortColumn::Size
                } else {
                    SortColumn::Name
                };
                model.sort_direction = match sort.direction.as_str() {
                    "ascending" => SortDirection::Ascending,
                    "descending" => SortDirection::Descending,
                    _ => SortDirection::Original,
                };
                model.sort_rows();
                model.flatten();
            }
            for path in case.collapsed.unwrap_or_default() {
                let id = model
                    .nodes
                    .iter()
                    .position(|node| node.is_directory() && node.path == path)
                    .unwrap();
                model.toggle_expanded(id);
            }
            let matching: Vec<_> = model
                .matching
                .iter()
                .filter_map(|id| model.nodes[*id].index)
                .collect();
            let visible: Vec<_> = model
                .visible_files
                .iter()
                .filter_map(|id| model.nodes[*id].index)
                .collect();
            assert_eq!(matching, case.expected_matching, "{} matching", case.name);
            assert_eq!(visible, case.expected_visible, "{} visible", case.name);
            assert_eq!(
                model.selected_count(),
                case.expected_count,
                "{} count",
                case.name
            );
            assert_eq!(
                model.selected_size(),
                case.expected_size,
                "{} size",
                case.name
            );
        }
    }

    #[test]
    fn legacy_windows_paths_share_collapsible_torrent_folders() {
        let files = [
            (17, "Pack/movie.mkv", 1000),
            (42, r"Pack\Subs\en.srt", 8),
            (11, "Pack/Subs/fr.srt", 12),
            (3, "readme.txt", 5),
        ]
        .map(|(index, path, size)| BtFileDto {
            index,
            path: path.to_owned(),
            size,
        });
        let mut model = BtSelection::new(&files, [17], Vec::new());
        let subs = model
            .nodes
            .iter()
            .position(|node| node.is_directory() && node.path == "Pack/Subs")
            .expect("subtitle directory");
        model.toggle_expanded(subs);
        let visible: Vec<_> = model
            .visible_files
            .iter()
            .filter_map(|&id| model.nodes[id].index)
            .collect();
        assert_eq!(visible, [17, 3]);
        model.toggle_node(subs, false);
        assert_eq!(model.selected_indices(), [11, 17, 42]);
        assert_eq!(model.selected_size(), 1020);
    }

    #[test]
    fn directory_tristate_and_filtered_actions_have_distinct_scopes() {
        let mut model = BtSelection::new(&fixture().files, [17], Vec::new());
        let pack = model
            .nodes
            .iter()
            .position(|node| node.path == "Pack")
            .unwrap();
        assert_eq!(model.nodes[pack].check(), NodeCheck::Some);
        model.toggle_expanded(pack);
        assert!(!model.expanded(pack));
        model.set_category(FileCategory::Subtitle);
        assert!(model.expanded(pack));
        model.set_matching(false);
        assert_eq!(model.selected_indices(), vec![17]);
        model.toggle_node(pack, false);
        assert_eq!(model.nodes[pack].check(), NodeCheck::All);
        assert_eq!(model.selected_indices(), vec![9, 17, 42]);
        model.toggle_node(pack, false);
        assert_eq!(model.nodes[pack].check(), NodeCheck::None);
        assert_eq!(model.selected_indices(), vec![17]);
        model.set_category(FileCategory::All);
        assert!(!model.expanded(pack));
        assert_eq!(model.nodes[pack].check(), NodeCheck::Some);
        model.toggle_node(pack, false);
        assert_eq!(model.selected_indices(), vec![2, 9, 17, 42, 63]);
    }

    #[test]
    fn filtered_directory_sizes_and_size_sort_follow_matching_descendants() {
        fn root_sizes(model: &BtSelection) -> Vec<(&str, u64)> {
            model
                .visible
                .iter()
                .filter(|row| row.depth == 0)
                .map(|row| {
                    let node = &model.nodes[row.node];
                    (node.path.as_str(), node.visible_size())
                })
                .collect()
        }

        let files = [
            (17, "Big/movie.mkv", 1000),
            (42, "Big/Subs/en.srt", 8),
            (5, "Small/movie.mkv", 100),
            (9, "Small/en.srt", 50),
        ]
        .map(|(index, path, size)| BtFileDto {
            index,
            path: path.to_owned(),
            size,
        });
        let mut model = BtSelection::new(&files, [17], Vec::new());
        model.cycle_sort(SortColumn::Size);
        assert_eq!(root_sizes(&model), [("Small", 150), ("Big", 1008)]);

        model.set_category(FileCategory::Subtitle);
        assert_eq!(root_sizes(&model), [("Big", 8), ("Small", 50)]);
        model.toggle_node(model.visible[0].node, false);
        assert_eq!(model.selected_indices(), [17, 42]);
        assert_eq!(model.selected_size(), 1008);

        model.set_filters_enabled(false);
        assert_eq!(root_sizes(&model), [("Small", 150), ("Big", 1008)]);
        model.set_filters_enabled(true);
        model.cycle_sort(SortColumn::Size);
        assert_eq!(root_sizes(&model), [("Small", 50), ("Big", 8)]);
    }

    #[test]
    fn custom_category_size_and_search_intersect_without_clearing_hidden_selections() {
        let mut categories = fluxdown_protocol::CustomCategoryDto::builtin_defaults();
        let mut subtitles = categories[1].clone();
        subtitles.id = "custom_subtitles".to_owned();
        subtitles.builtin_type = None;
        subtitles.position = -1;
        subtitles.match_mode = "regex".to_owned();
        subtitles.regex_pattern = String::from(r"\.(srt|ass)$");
        categories.push(subtitles);
        let mut model = BtSelection::new(&fixture().files, [9, 17], categories);
        let rule = model
            .category_rules
            .iter()
            .position(|category| category.id == "custom_subtitles")
            .unwrap();
        assert_eq!(model.rule_counts[rule], 2);
        model.toggle_rule(rule);
        model.set_min_size(30);
        model.set_query("PACK");
        model.cycle_sort(SortColumn::Type);
        model.set_matching(true);
        assert_eq!(model.selected_indices(), [9, 17, 42]);
        model.set_matching(false);
        assert_eq!(model.selected_indices(), [9, 17]);
        model.set_min_size(31);
        assert!(model.visible.is_empty());
    }

    #[test]
    fn third_sort_click_restores_original_siblings_without_changing_selection() {
        let mut model = BtSelection::new(&fixture().files, [17, 42], Vec::new());
        let original = model.visible_files.clone();
        model.cycle_sort(SortColumn::Name);
        assert_ne!(model.visible_files, original);
        model.cycle_sort(SortColumn::Name);
        model.cycle_sort(SortColumn::Name);
        assert_eq!(model.visible_files, original);
        assert_eq!(model.selected_indices(), vec![17, 42]);
    }

    #[test]
    fn type_sort_keeps_folders_and_uses_the_filename_extension() {
        let mut model = BtSelection::new(&fixture().files, [42], Vec::new());
        model.cycle_sort(SortColumn::Type);
        let indices: Vec<_> = model
            .visible_files
            .iter()
            .filter_map(|&id| model.nodes[id].index)
            .collect();
        assert_eq!(indices, [9, 42, 17, 2, 63, 5, 88]);
        assert_eq!(model.selected_indices(), [42]);
    }

    #[test]
    fn large_sizes_negative_sentinels_and_stale_indices_do_not_corrupt_totals() {
        let mut files = fixture().files;
        files[0].size = i64::MAX;
        files[1].size = i64::MAX;
        files[2].size = -1;
        let mut model = BtSelection::new(&files, [17, 42, 2, 99999], Vec::new());
        assert_eq!(model.selected_count(), 3);
        assert_eq!(model.selected_size(), u64::MAX - 1);
        model.set_query("no matches");
        model.set_matching(false);
        assert_eq!(model.selected_count(), 3);
        model.set_query("");
        model.set_matching(false);
        assert_eq!(model.selected_size(), 0);
        assert_eq!(model.selected_count(), 0);
    }

    #[test]
    fn shift_uses_current_visible_file_order_for_selection_and_deselection() {
        let mut model = BtSelection::new(&fixture().files, [], Vec::new());
        model.cycle_sort(SortColumn::Size);
        let visible = model.visible_files.clone();
        let start = visible[0];
        let end = visible[2];
        model.toggle_node(start, false);
        model.toggle_node(end, true);
        let mut expected: Vec<_> = visible[..=2]
            .iter()
            .filter_map(|id| model.nodes[*id].index)
            .collect();
        expected.sort();
        assert_eq!(model.selected_indices(), expected);
        model.toggle_node(start, true);
        assert!(model.selected_indices().is_empty());
        // A hidden anchor cannot pull hidden rows into a new range.
        model.toggle_node(start, false);
        model.set_query("readme");
        let only = model.visible_files[0];
        model.toggle_node(only, true);
        assert_eq!(model.selected_count(), 2);
    }
}
