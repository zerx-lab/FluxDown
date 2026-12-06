//! 任务列表的布局：列表 / 网格，偏好值解析，表格列的取舍与网格列数。

/// 偏好 `ui.offline_layout` 的两个取值。
const LIST: &str = "list";
const GRID: &str = "grid";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Layout {
    #[default]
    List,
    Grid,
}

impl Layout {
    /// 写进偏好的值。
    pub(crate) const fn pref_value(self) -> &'static str {
        match self {
            Self::List => LIST,
            Self::Grid => GRID,
        }
    }

    /// 偏好值 → 布局；缺省、不是字符串或不认识的值都按列表。
    pub(crate) fn from_pref(value: Option<&str>) -> Self {
        match value {
            Some(GRID) => Self::Grid,
            _ => Self::List,
        }
    }
}

/// 列表布局各列的宽度（基准 px，调用方按文字缩放换算）。名称列占满剩余宽度。
pub(crate) const SIZE_WIDTH: f32 = 96.;
pub(crate) const STATUS_WIDTH: f32 = 176.;
pub(crate) const SPEED_WIDTH: f32 = 88.;
pub(crate) const ETA_WIDTH: f32 = 96.;
pub(crate) const RETENTION_WIDTH: f32 = 148.;
pub(crate) const ACTIONS_WIDTH: f32 = 128.;
/// 行首选择勾选框占的宽度。
const SELECT_WIDTH: f32 = 16.;
/// 名称列至少要留出的宽度。
const NAME_MIN_WIDTH: f32 = 240.;
/// 列与列之间的间距（基准 px，与视图的 `spacing.md` 对齐，只用于估算能放下几列）。
const COLUMN_GAP: f32 = 12.;

/// 列表布局里哪些可选列显示。名称、状态 / 进度、操作三列总是显示。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Columns {
    pub(crate) size: bool,
    pub(crate) speed: bool,
    pub(crate) eta: bool,
    pub(crate) retention: bool,
}

impl Columns {
    /// `available` 为表格内容宽度（基准 px，已除以文字缩放）。`live` 为假（没有进行中的任务）时
    /// 速度与剩余时间两列不显示，把宽度让给名称。放不下时按
    /// 「保留期限 → 剩余时间 → 速度 → 大小」的顺序丢弃可选列。
    pub(crate) fn fit(available: f32, live: bool) -> Self {
        let mut columns = Self {
            size: true,
            speed: live,
            eta: live,
            retention: true,
        };
        while columns.width() > available {
            if columns.retention {
                columns.retention = false;
            } else if columns.eta {
                columns.eta = false;
            } else if columns.speed {
                columns.speed = false;
            } else if columns.size {
                columns.size = false;
            } else {
                break;
            }
        }
        columns
    }

    /// 这组列（含名称最小宽度与列间距）需要的宽度。
    fn width(self) -> f32 {
        let optional = [
            (self.size, SIZE_WIDTH),
            (self.speed, SPEED_WIDTH),
            (self.eta, ETA_WIDTH),
            (self.retention, RETENTION_WIDTH),
        ];
        let mut width =
            SELECT_WIDTH + NAME_MIN_WIDTH + STATUS_WIDTH + ACTIONS_WIDTH + 3. * COLUMN_GAP;
        for (shown, column) in optional {
            if shown {
                width += column + COLUMN_GAP;
            }
        }
        width
    }
}

/// 网格布局的列数：每列至少 `min_card` 宽、列间距 `gap`，`available` 内放得下几列（至少 1）。
pub(crate) fn grid_columns(available: f32, min_card: f32, gap: f32) -> usize {
    if !(available.is_finite() && min_card.is_finite() && gap.is_finite()) || min_card <= 0. {
        return 1;
    }
    let fits = ((available + gap) / (min_card + gap)).floor();
    // `f32 as usize` 饱和：负数 / NaN 为 0。
    (fits as usize).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_unknown_values_fall_back_to_list() {
        assert_eq!(Layout::from_pref(None), Layout::List);
        for raw in ["", "List", "GRID", "table", "grid "] {
            assert_eq!(Layout::from_pref(Some(raw)), Layout::List, "{raw:?}");
        }
        assert_eq!(Layout::from_pref(Some("list")), Layout::List);
        assert_eq!(Layout::from_pref(Some("grid")), Layout::Grid);
    }

    #[test]
    fn pref_values_round_trip() {
        for layout in [Layout::List, Layout::Grid] {
            assert_eq!(Layout::from_pref(Some(layout.pref_value())), layout);
        }
    }

    #[test]
    fn wide_tables_show_every_column() {
        let all = Columns::fit(1200., true);
        assert!(all.size && all.speed && all.eta && all.retention);
    }

    #[test]
    fn idle_tables_skip_live_columns() {
        let idle = Columns::fit(1200., false);
        assert!(idle.size && idle.retention);
        assert!(!idle.speed && !idle.eta);
        // 空出的宽度让保留期限在更窄的表格里也能留下。
        let narrow = 900.;
        assert!(!Columns::fit(narrow, true).retention);
        assert!(Columns::fit(narrow, false).retention);
    }

    #[test]
    fn narrow_tables_drop_columns_in_priority_order() {
        let mut previous = Columns::fit(2000., true);
        let mut width = 2000.;
        while width > 0. {
            let columns = Columns::fit(width, true);
            // 宽度变小只会丢列，不会重新出现。
            assert!(columns.retention <= previous.retention);
            assert!(columns.eta <= previous.eta);
            assert!(columns.speed <= previous.speed);
            assert!(columns.size <= previous.size);
            // 保留期限先丢，再是剩余时间、速度、大小。
            if columns.retention {
                assert!(columns.eta && columns.speed && columns.size);
            }
            if columns.eta {
                assert!(columns.speed && columns.size);
            }
            if columns.speed {
                assert!(columns.size);
            }
            previous = columns;
            width -= 7.;
        }
        let none = Columns::fit(0., true);
        assert!(!none.size && !none.speed && !none.eta && !none.retention);
    }

    #[test]
    fn dropped_columns_leave_room_for_the_name() {
        for live in [true, false] {
            for width in [500., 640., 760., 900., 1100.] {
                let columns = Columns::fit(width, live);
                assert!(
                    columns.width() <= width || columns == Columns::fit(0., live),
                    "{width}: {columns:?}"
                );
            }
        }
    }

    #[test]
    fn grid_columns_fit_the_width_and_never_drop_below_one() {
        assert_eq!(grid_columns(0., 220., 12.), 1);
        assert_eq!(grid_columns(-50., 220., 12.), 1);
        assert_eq!(grid_columns(219., 220., 12.), 1);
        assert_eq!(grid_columns(220., 220., 12.), 1);
        // 两列需要 2 × 220 + 12。
        assert_eq!(grid_columns(451., 220., 12.), 1);
        assert_eq!(grid_columns(452., 220., 12.), 2);
        assert_eq!(grid_columns(1000., 220., 12.), 4);
        assert_eq!(grid_columns(f32::NAN, 220., 12.), 1);
        assert_eq!(grid_columns(500., 0., 12.), 1);
    }
}
