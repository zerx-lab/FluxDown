//! BT-only picker controls; HLS and plugin selection retain their existing paths.

use std::ops::Range;

use fluxdown_ui_components::{
    ControlExt as _, FluxIcon, check_mark, field_hint, tabular_numbers, tooltip_view,
};
use fluxdown_ui_theme::active_theme;
use gpui::{
    Anchor, AnyElement, ClickEvent, Context, Div, InteractiveElement as _, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement as _, Styled, div,
    prelude::FluentBuilder as _, uniform_list,
};
use gpui_component::{
    Disableable as _, Icon,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};

use super::{SelectionState, SelectionView};
use crate::model::{
    bt_selection::{BtSelection, FileCategory, NodeCheck, SortColumn, SortDirection},
    format_bytes,
};

pub(super) const BT_CATEGORY_KEYS: [(&str, &str); 7] = [
    ("video", "categoryVideo"),
    ("audio", "categoryAudio"),
    ("document", "categoryDocument"),
    ("image", "categoryImage"),
    ("program", "categoryProgram"),
    ("archive", "categoryArchive"),
    ("other", "categoryOther"),
];

const BT_MIN_SIZES: [(u64, u8, usize); 4] = [
    (0, 0, 0),
    (10 << 20, 10, 2),
    (100 << 20, 100, 2),
    (1 << 30, 1, 3),
];

impl SelectionView {
    pub(super) fn render_bt(&self, cx: &mut Context<Self>) -> Div {
        let SelectionState::Bt { selection, .. } = &self.state else {
            return div();
        };
        let tokens = active_theme(cx).tokens().clone();
        let filtered = selection.is_filtered();
        let no_matches = selection.visible.is_empty();
        let multi_file = selection.file_count() > 1;
        let toolbar = h_flex()
            .items_center()
            .flex_wrap()
            .gap(tokens.spacing.sm)
            .child(
                Button::new("bt-select-matches")
                    .outline()
                    .control(cx)
                    .label(if filtered {
                        self.strings.bt_select_visible.clone()
                    } else {
                        self.strings.select_all.clone()
                    })
                    .disabled(self.submitting || no_matches)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        if let SelectionState::Bt { selection, .. } = &mut this.state {
                            selection.set_matching(true);
                        }
                        cx.notify();
                    })),
            )
            .child(
                Button::new("bt-deselect-matches")
                    .outline()
                    .control(cx)
                    .label(if filtered {
                        self.strings.bt_clear_visible.clone()
                    } else {
                        self.strings.deselect_all.clone()
                    })
                    .disabled(self.submitting || no_matches)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        if let SelectionState::Bt { selection, .. } = &mut this.state {
                            selection.set_matching(false);
                        }
                        cx.notify();
                    })),
            )
            .when(multi_file, |toolbar| {
                toolbar.child(
                    Button::new("bt-toggle-filters")
                        .outline()
                        .control(cx)
                        .disabled(self.submitting)
                        .label(if selection.filters_enabled {
                            self.strings.bt_filter_hide.clone()
                        } else {
                            self.strings.bt_filter_show.clone()
                        })
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            if let SelectionState::Bt { selection, .. } = &mut this.state {
                                selection.set_filters_enabled(!selection.filters_enabled);
                                cx.notify();
                            }
                        })),
                )
            })
            .child(
                div()
                    .flex_1()
                    .text_right()
                    .text_size(tokens.typography.xs.size)
                    .line_height(tokens.typography.xs.line_height)
                    .font_features(tabular_numbers())
                    .text_color(tokens.colors.muted_foreground)
                    .child(SharedString::from(format!(
                        "{} · {}",
                        self.strings
                            .selected_count
                            .replace("{n}", &selection.selected_count().to_string()),
                        format_bytes(selection.selected_size())
                    ))),
            );
        let sorts = multi_file.then(|| {
            h_flex()
                .items_center()
                .flex_wrap()
                .gap(tokens.spacing.xs)
                .child(self.bt_sort_button(SortColumn::Name, cx))
                .child(self.bt_sort_button(SortColumn::Type, cx))
                .child(self.bt_sort_button(SortColumn::Size, cx))
        });
        let list = uniform_list(
            "bt-selection-tree",
            selection.visible.len(),
            cx.processor(|this, range: Range<usize>, _, cx| {
                range
                    .map(|position| this.bt_selection_row(position, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .flex_1()
        .min_h_0()
        .w_full();
        v_flex()
            .size_full()
            .gap(tokens.spacing.sm)
            .px(tokens.spacing.md)
            .pb(tokens.spacing.md)
            .children(self.render_name(cx))
            .children(self.render_save_dir(cx))
            .child(toolbar)
            .children(sorts)
            .when(selection.filters_enabled, |body| {
                body.child(self.render_bt_filters(selection, cx))
            })
            .when(filtered && no_matches, |body| {
                body.child(field_hint(self.strings.bt_filter_no_matches.clone(), cx))
            })
            .child(list)
    }

    fn render_bt_filters(&self, selection: &BtSelection, cx: &mut Context<Self>) -> Div {
        let spacing = active_theme(cx).tokens().spacing.sm;
        let rules = h_flex().flex_wrap().gap(spacing).children(
            selection
                .rule_counts
                .iter()
                .enumerate()
                .filter_map(|(index, count)| {
                    if *count == 0 {
                        return None;
                    }
                    let rule = selection.category_rules.get(index);
                    let kind = rule.map_or(Some("other"), |rule| rule.builtin_type.as_deref());
                    let label = BT_CATEGORY_KEYS
                        .iter()
                        .position(|(id, _)| Some(*id) == kind)
                        .map_or_else(
                            || rule.map_or("", |rule| rule.name.as_str()),
                            |i| self.strings.bt_rule_names[i].as_ref(),
                        );
                    let button = Button::new(("bt-category", index));
                    let button = if selection.picked_rules.contains(&index) {
                        button.primary()
                    } else {
                        button.outline()
                    };
                    Some(
                        button
                            .control(cx)
                            .disabled(self.submitting)
                            .label(format!("{label} {count}"))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                if let SelectionState::Bt { selection, .. } = &mut this.state {
                                    selection.toggle_rule(index);
                                    cx.notify();
                                }
                            })),
                    )
                }),
        );
        let sizes = h_flex()
            .items_center()
            .flex_wrap()
            .gap(spacing)
            .child(self.strings.bt_filter_min_size.clone())
            .children(
                BT_MIN_SIZES
                    .iter()
                    .enumerate()
                    .map(|(index, &(size, value, power))| {
                        let button = Button::new(("bt-min-size", index));
                        let button = if selection.min_size == size {
                            button.primary()
                        } else {
                            button.outline()
                        };
                        button
                            .control(cx)
                            .disabled(self.submitting)
                            .label(if size == 0 {
                                self.strings.bt_filter_any_size.clone()
                            } else {
                                let units = fluxdown_ui_components::size_units::labels();
                                let unit = units.get(power).copied().unwrap_or("B");
                                SharedString::from(format!("{value} {unit}"))
                            })
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                if let SelectionState::Bt { selection, .. } = &mut this.state {
                                    selection.set_min_size(size);
                                    cx.notify();
                                }
                            }))
                    }),
            );
        v_flex()
            .gap(spacing)
            .children(
                self.bt_search_input
                    .as_ref()
                    .map(|input| Input::new(input).control(cx).w_full()),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(spacing)
                    .child(self.bt_category_menu(cx))
                    .child(self.bt_extension_menu(cx)),
            )
            .child(rules)
            .child(sizes)
    }

    fn bt_category_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let SelectionState::Bt { selection, .. } = &self.state else {
            return div().into_any_element();
        };
        let current = selection.category;
        let labels = self.strings.bt_categories.clone();
        let position = FileCategory::ALL
            .iter()
            .position(|category| *category == current)
            .unwrap_or(0);
        let view = cx.weak_entity();
        Button::new("bt-selection-category")
            .outline()
            .control(cx)
            .disabled(self.submitting)
            .label(labels[position].clone())
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                FileCategory::ALL
                    .iter()
                    .enumerate()
                    .fold(menu, |menu, (position, category)| {
                        let view = view.clone();
                        let category = *category;
                        menu.item(
                            PopupMenuItem::new(labels[position].clone())
                                .checked(category == current)
                                .on_click(move |_, _, cx| {
                                    let Ok(()) = view.update(cx, |this, cx| {
                                        if let SelectionState::Bt { selection, .. } =
                                            &mut this.state
                                        {
                                            selection.set_category(category);
                                        }
                                        cx.notify();
                                    }) else {
                                        return;
                                    };
                                }),
                        )
                    })
            })
            .into_any_element()
    }

    fn bt_extension_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let SelectionState::Bt { selection, .. } = &self.state else {
            return div().into_any_element();
        };
        let current = selection.extension.clone();
        let all_label = self.strings.bt_extension_all.clone();
        let label = if current.is_empty() {
            all_label.clone()
        } else {
            SharedString::from(current.clone())
        };
        let view = cx.weak_entity();
        Button::new("bt-selection-extension")
            .outline()
            .control(cx)
            .disabled(self.submitting)
            .label(label)
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, cx| {
                // The extension list is copied only when opening the menu, never on each render.
                let Ok(extensions) = view.update(cx, |this, _| {
                    if let SelectionState::Bt { selection, .. } = &this.state {
                        selection.extensions.clone()
                    } else {
                        Vec::new()
                    }
                }) else {
                    return menu;
                };
                std::iter::once(String::new())
                    .chain(extensions)
                    .fold(menu, |menu, extension| {
                        let view = view.clone();
                        let label = if extension.is_empty() {
                            all_label.clone()
                        } else {
                            SharedString::from(extension.clone())
                        };
                        menu.item(
                            PopupMenuItem::new(label)
                                .checked(extension == current)
                                .on_click(move |_, _, cx| {
                                    let Ok(()) = view.update(cx, |this, cx| {
                                        if let SelectionState::Bt { selection, .. } =
                                            &mut this.state
                                        {
                                            selection.set_extension(&extension);
                                        }
                                        cx.notify();
                                    }) else {
                                        return;
                                    };
                                }),
                        )
                    })
            })
            .into_any_element()
    }

    fn bt_sort_button(&self, column: SortColumn, cx: &mut Context<Self>) -> Button {
        let SelectionState::Bt { selection, .. } = &self.state else {
            return Button::new("bt-sort-unused");
        };
        let direction = if selection.sort_column == column {
            selection.sort_direction
        } else {
            SortDirection::Original
        };
        let (icon, position) = match direction {
            SortDirection::Original => (FluxIcon::ArrowUpDown, 0),
            SortDirection::Ascending => (FluxIcon::ArrowUp, 1),
            SortDirection::Descending => (FluxIcon::ArrowDown, 2),
        };
        let (id, label) = match column {
            SortColumn::Name => ("bt-selection-sort-name", self.strings.name.clone()),
            SortColumn::Size => ("bt-selection-sort-size", self.strings.bt_size.clone()),
            SortColumn::Type => ("bt-selection-sort-type", self.strings.bt_sort_type.clone()),
        };
        Button::new(id)
            .ghost()
            .control(cx)
            .disabled(self.submitting)
            .label(label)
            .icon(icon)
            .tooltip(self.strings.bt_sort_labels[position].clone())
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                if let SelectionState::Bt { selection, .. } = &mut this.state {
                    selection.cycle_sort(column);
                }
                cx.notify();
            }))
    }

    fn bt_selection_row(&self, position: usize, cx: &mut Context<Self>) -> AnyElement {
        let SelectionState::Bt { selection, .. } = &self.state else {
            return div().into_any_element();
        };
        let Some(row) = selection.visible.get(position) else {
            return div().into_any_element();
        };
        let Some(node) = selection.nodes.get(row.node) else {
            return div().into_any_element();
        };
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let hover = theme.extended().colors.row_hover;
        let id = row.node;
        let directory = node.is_directory();
        let expanded = selection.expanded(id);
        let state = match node.check() {
            NodeCheck::None => fluxdown_ui_components::CheckState::Unchecked,
            NodeCheck::Some => fluxdown_ui_components::CheckState::Indeterminate,
            NodeCheck::All => fluxdown_ui_components::CheckState::Checked,
        };
        let full_path = SharedString::from(node.path.as_str());
        let label = if directory || selection.sort_direction == SortDirection::Original {
            SharedString::from(node.name.as_str())
        } else {
            full_path.clone()
        };
        let chevron = div()
            .id(("bt-selection-expand", id))
            .flex_none()
            .w(tokens.spacing.md)
            .when(directory && !selection.is_filtered(), |element| {
                element
                    .cursor_pointer()
                    .child(
                        Icon::new(if expanded {
                            FluxIcon::ChevronDown
                        } else {
                            FluxIcon::ChevronRight
                        })
                        .size(tokens.spacing.md),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        if this.submitting {
                            return;
                        }
                        if let SelectionState::Bt { selection, .. } = &mut this.state {
                            selection.toggle_expanded(id);
                        }
                        cx.notify();
                    }))
            });
        h_flex()
            .id(("bt-selection-row", id))
            .w_full()
            .min_w_0()
            .h(tokens.spacing.lg + tokens.spacing.md)
            .pl(tokens.spacing.xs + tokens.spacing.md * row.depth.min(12) as f32)
            .pr(tokens.spacing.sm)
            .gap(tokens.spacing.xs)
            .items_center()
            .cursor_pointer()
            .rounded(tokens.radius.sm)
            .text_size(tokens.typography.sm.size)
            .line_height(tokens.typography.sm.line_height)
            .when(node.check() != NodeCheck::None, |row| {
                row.bg(tokens.colors.accent)
            })
            .hover(move |style| style.bg(hover))
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                if this.submitting {
                    return;
                }
                if let SelectionState::Bt { selection, .. } = &mut this.state {
                    selection.toggle_node(id, event.modifiers().shift);
                }
                cx.notify();
            }))
            .child(chevron)
            .child(check_mark(state, cx))
            .child(
                Icon::new(if directory {
                    if expanded {
                        FluxIcon::FolderOpen
                    } else {
                        FluxIcon::Folder
                    }
                } else {
                    FluxIcon::File
                })
                .size(tokens.spacing.md)
                .flex_none(),
            )
            .child(
                div()
                    .id(("bt-selection-name", position))
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis_middle()
                    .whitespace_nowrap()
                    .child(label)
                    .tooltip(move |window, cx| tooltip_view(full_path.clone(), window, cx)),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(tokens.typography.xs.size)
                    .font_features(tabular_numbers())
                    .text_color(tokens.colors.muted_foreground)
                    .child(SharedString::from(format_bytes(
                        node.size.min(u64::MAX as u128) as u64,
                    ))),
            )
            .into_any_element()
    }
}
