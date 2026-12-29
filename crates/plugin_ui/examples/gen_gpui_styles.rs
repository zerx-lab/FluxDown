//! 从 GPUI 反射表生成网页兼容层的零参样式表 `packages/plugin-ui/src/gpui/styles.gen.ts`。
//!
//! 枚举方式与 `gpui-shell` 的 `style.rs::table()` 一致（`StyledExt` 先于 `Styled`，再补字重），
//! 每个方法对空 `StyleRefinement` 求值后翻成 NSH style 属性。
//! 用法：`cargo run -p fluxdown_ui_plugin_ui --example gen_gpui_styles [-- --check]`。

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::Write as _;
use std::path::PathBuf;

use gpui::{
    AbsoluteLength, AlignContent, AlignItems, CursorStyle, DefiniteLength, Display, FlexDirection,
    FlexWrap, FontStyle, GridPlacement, GridTemplate, GridTemplateMinSize, Hsla, Length, Overflow,
    Position, Rgba, StyleRefinement, TextAlign, TextOverflow, Visibility, WhiteSpace,
};
use gpui_base::StyledExt as _;
use serde_json::{Map, Value, json};

type NullaryFn = fn(StyleRefinement) -> StyleRefinement;

const EXTRA_NULLARY: &[(&str, NullaryFn)] = &[
    ("font_thin", |style| style.font_thin()),
    ("font_extralight", |style| style.font_extralight()),
    ("font_light", |style| style.font_light()),
    ("font_normal", |style| style.font_normal()),
    ("font_medium", |style| style.font_medium()),
    ("font_semibold", |style| style.font_semibold()),
    ("font_bold", |style| style.font_bold()),
    ("font_extrabold", |style| style.font_extrabold()),
    ("font_black", |style| style.font_black()),
];

#[derive(Default)]
struct Converted {
    style: Map<String, Value>,
    /// NSH 无对应能力的 GPUI 字段。
    unmapped: Vec<&'static str>,
}

impl Converted {
    fn set(&mut self, key: &str, value: Value) {
        self.style.insert(key.to_owned(), value);
    }

    fn opt(&mut self, key: &str, value: Option<Value>) {
        if let Some(value) = value {
            self.set(key, value);
        }
    }
}

/// 保留 4 位小数，整数写成整数。
fn number(value: f32) -> Value {
    let rounded = (f64::from(value) * 10_000.0).round() / 10_000.0;
    if rounded.fract() == 0.0 {
        json!(rounded as i64)
    } else {
        json!(rounded)
    }
}

fn unit(value: f32, suffix: &str) -> Value {
    json!(format!("{}{suffix}", number(value)))
}

fn absolute(length: AbsoluteLength) -> Value {
    match length {
        AbsoluteLength::Pixels(pixels) => number(f32::from(pixels)),
        // rem 随 `window.set_rem_size` 变化，运行时再换算。
        AbsoluteLength::Rems(rems) => unit(rems.0, "rem"),
    }
}

fn definite(length: DefiniteLength) -> Value {
    match length {
        DefiniteLength::Absolute(length) => absolute(length),
        DefiniteLength::Fraction(fraction) => unit(fraction * 100.0, "%"),
    }
}

fn length(value: Length) -> Value {
    match value {
        Length::Definite(value) => definite(value),
        Length::Auto => json!("auto"),
    }
}

fn color(value: Hsla) -> Value {
    let rgba = Rgba::from(value);
    let channel = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    json!(format!(
        "#{:02x}{:02x}{:02x}{:02x}",
        channel(rgba.r),
        channel(rgba.g),
        channel(rgba.b),
        channel(rgba.a)
    ))
}

fn overflow(value: Overflow) -> Value {
    json!(match value {
        Overflow::Visible => "visible",
        Overflow::Clip => "clip",
        Overflow::Hidden => "hidden",
        Overflow::Scroll => "scroll",
    })
}

fn align_items(value: AlignItems) -> Value {
    json!(match value {
        AlignItems::Start | AlignItems::FlexStart => "flex-start",
        AlignItems::End | AlignItems::FlexEnd => "flex-end",
        AlignItems::Center => "center",
        AlignItems::Baseline => "baseline",
        AlignItems::Stretch => "stretch",
    })
}

fn align_content(value: AlignContent) -> Value {
    json!(match value {
        AlignContent::Start | AlignContent::FlexStart => "flex-start",
        AlignContent::End | AlignContent::FlexEnd => "flex-end",
        AlignContent::Center => "center",
        AlignContent::Stretch => "stretch",
        AlignContent::SpaceBetween => "space-between",
        AlignContent::SpaceEvenly => "space-evenly",
        AlignContent::SpaceAround => "space-around",
    })
}

fn cursor(value: CursorStyle) -> Value {
    json!(match value {
        CursorStyle::Arrow => "default",
        CursorStyle::IBeam => "text",
        CursorStyle::Crosshair => "crosshair",
        CursorStyle::ClosedHand => "grabbing",
        CursorStyle::OpenHand => "grab",
        CursorStyle::PointingHand => "pointer",
        CursorStyle::ResizeLeft => "w-resize",
        CursorStyle::ResizeRight => "e-resize",
        CursorStyle::ResizeLeftRight => "ew-resize",
        CursorStyle::ResizeUp => "n-resize",
        CursorStyle::ResizeDown => "s-resize",
        CursorStyle::ResizeUpDown => "ns-resize",
        CursorStyle::ResizeUpLeftDownRight => "nwse-resize",
        CursorStyle::ResizeUpRightDownLeft => "nesw-resize",
        CursorStyle::ResizeColumn => "col-resize",
        CursorStyle::ResizeRow => "row-resize",
        CursorStyle::IBeamCursorForVerticalLayout => "vertical-text",
        CursorStyle::OperationNotAllowed => "not-allowed",
        CursorStyle::DragLink => "alias",
        CursorStyle::DragCopy => "copy",
        CursorStyle::ContextualMenu => "context-menu",
    })
}

fn grid_template(template: GridTemplate) -> Value {
    let min = match template.min_size {
        GridTemplateMinSize::Zero => "0",
        GridTemplateMinSize::MinContent => "min-content",
        GridTemplateMinSize::MaxContent => "max-content",
    };
    json!(format!("repeat({}, minmax({min}, 1fr))", template.repeat))
}

fn placement(value: &GridPlacement) -> String {
    match value {
        GridPlacement::Line(line) => line.to_string(),
        GridPlacement::Span(span) => format!("span {span}"),
        GridPlacement::Auto => "auto".to_owned(),
    }
}

fn convert(refinement: StyleRefinement) -> Converted {
    let mut out = Converted::default();
    // 穷举解构：GPUI 新增样式字段时这里编译失败，不会静默丢失。
    let StyleRefinement {
        display,
        visibility,
        overflow: overflow_axes,
        scrollbar_width,
        allow_concurrent_scroll,
        restrict_scroll_to_axis,
        position,
        inset,
        size,
        min_size,
        max_size,
        aspect_ratio,
        margin,
        padding,
        border_widths,
        align_items: items,
        align_self,
        align_content: content,
        justify_content,
        gap,
        flex_direction,
        flex_wrap,
        flex_basis,
        flex_grow,
        flex_shrink,
        background,
        border_color,
        border_style,
        corner_radii,
        box_shadow,
        text,
        mouse_cursor,
        opacity,
        grid_cols,
        grid_rows,
        grid_location,
        #[cfg(debug_assertions)]
        debug,
        #[cfg(debug_assertions)]
        debug_below,
    } = refinement;

    out.opt(
        "display",
        display.map(|value| {
            json!(match value {
                Display::Block => "block",
                Display::Flex => "flex",
                Display::Grid => "grid",
                Display::None => "none",
            })
        }),
    );
    // NSH 的 visibility 与 CSS 一致。
    out.opt(
        "visibility",
        visibility.map(|value| {
            json!(match value {
                Visibility::Visible => "visible",
                Visibility::Hidden => "hidden",
            })
        }),
    );
    out.opt("overflowX", overflow_axes.x.map(overflow));
    out.opt("overflowY", overflow_axes.y.map(overflow));
    if scrollbar_width.is_some() {
        out.unmapped.push("scrollbar_width");
    }
    if allow_concurrent_scroll.is_some() {
        out.unmapped.push("allow_concurrent_scroll");
    }
    if restrict_scroll_to_axis.is_some() {
        out.unmapped.push("restrict_scroll_to_axis");
    }
    out.opt(
        "position",
        position.map(|value| {
            json!(match value {
                Position::Relative => "relative",
                Position::Absolute => "absolute",
            })
        }),
    );

    out.opt("top", inset.top.map(length));
    out.opt("right", inset.right.map(length));
    out.opt("bottom", inset.bottom.map(length));
    out.opt("left", inset.left.map(length));
    out.opt("width", size.width.map(length));
    out.opt("height", size.height.map(length));
    out.opt("minWidth", min_size.width.map(length));
    out.opt("minHeight", min_size.height.map(length));
    out.opt("maxWidth", max_size.width.map(length));
    out.opt("maxHeight", max_size.height.map(length));
    out.opt("aspectRatio", aspect_ratio.map(number));
    out.opt("marginTop", margin.top.map(length));
    out.opt("marginRight", margin.right.map(length));
    out.opt("marginBottom", margin.bottom.map(length));
    out.opt("marginLeft", margin.left.map(length));
    out.opt("paddingTop", padding.top.map(definite));
    out.opt("paddingRight", padding.right.map(definite));
    out.opt("paddingBottom", padding.bottom.map(definite));
    out.opt("paddingLeft", padding.left.map(definite));
    out.opt("borderTopWidth", border_widths.top.map(absolute));
    out.opt("borderRightWidth", border_widths.right.map(absolute));
    out.opt("borderBottomWidth", border_widths.bottom.map(absolute));
    out.opt("borderLeftWidth", border_widths.left.map(absolute));

    out.opt("alignItems", items.map(align_items));
    out.opt("alignSelf", align_self.map(align_items));
    out.opt("alignContent", content.map(align_content));
    out.opt("justifyContent", justify_content.map(align_content));
    out.opt("columnGap", gap.width.map(definite));
    out.opt("rowGap", gap.height.map(definite));
    out.opt(
        "flexDirection",
        flex_direction.map(|value| {
            json!(match value {
                FlexDirection::Row => "row",
                FlexDirection::Column => "column",
                FlexDirection::RowReverse => "row-reverse",
                FlexDirection::ColumnReverse => "column-reverse",
            })
        }),
    );
    out.opt(
        "flexWrap",
        flex_wrap.map(|value| {
            json!(match value {
                FlexWrap::NoWrap => "nowrap",
                FlexWrap::Wrap => "wrap",
                FlexWrap::WrapReverse => "wrap-reverse",
            })
        }),
    );
    out.opt("flexBasis", flex_basis.map(length));
    out.opt("flexGrow", flex_grow.map(number));
    out.opt("flexShrink", flex_shrink.map(number));

    if background.is_some() {
        // 零参样式里没有背景色方法；`bg(...)` 走参数样式。
        out.unmapped.push("background");
    }
    out.opt("borderColor", border_color.map(color));
    out.opt(
        "borderStyle",
        border_style.map(|value| json!(format!("{value:?}").to_lowercase())),
    );
    out.opt("borderTopLeftRadius", corner_radii.top_left.map(absolute));
    out.opt("borderTopRightRadius", corner_radii.top_right.map(absolute));
    out.opt(
        "borderBottomRightRadius",
        corner_radii.bottom_right.map(absolute),
    );
    out.opt(
        "borderBottomLeftRadius",
        corner_radii.bottom_left.map(absolute),
    );
    out.opt(
        "boxShadow",
        box_shadow.map(|layers| {
            // GPUI 后画的在上、模糊值是标准差；CSS 先写的在上、模糊值是其两倍。
            layers
                .iter()
                .rev()
                .map(|layer| {
                    json!({
                        "x": number(f32::from(layer.offset.x)),
                        "y": number(f32::from(layer.offset.y)),
                        "blur": number(f32::from(layer.blur_radius) * 2.0),
                        "spread": number(f32::from(layer.spread_radius)),
                        "color": color(layer.color),
                        "inset": layer.inset,
                    })
                })
                .collect()
        }),
    );

    out.opt("color", text.color.map(color));
    out.opt(
        "fontFamily",
        text.font_family.map(|value| json!(value.to_string())),
    );
    if text.font_features.is_some() {
        out.unmapped.push("font_features");
    }
    if text.font_fallbacks.is_some() {
        out.unmapped.push("font_fallbacks");
    }
    out.opt("fontSize", text.font_size.map(absolute));
    match text.line_height {
        // NSH 的 lineHeight 只收点数；倍数在渲染时乘当前字号。
        Some(DefiniteLength::Fraction(ratio)) => out.set("lineHeightRatio", number(ratio)),
        Some(DefiniteLength::Absolute(value)) => out.set("lineHeight", absolute(value)),
        None => {}
    }
    out.opt("fontWeight", text.font_weight.map(|value| number(value.0)));
    out.opt(
        "fontStyle",
        text.font_style.map(|value| {
            json!(match value {
                FontStyle::Normal => "normal",
                FontStyle::Italic | FontStyle::Oblique => "italic",
            })
        }),
    );
    out.opt("textBackgroundColor", text.background_color.map(color));
    // 装饰线：下划线与删除线各自记录，渲染时合并成 textDecorationLine。
    if let Some(underline) = text.underline {
        out.set("underline", json!(true));
        out.opt("textDecorationColor", underline.color.map(color));
        if underline.wavy {
            out.set("textDecorationStyle", json!("wavy"));
        }
        if f32::from(underline.thickness) > 1.0 {
            out.unmapped.push("text_decoration_thickness");
        }
    }
    if let Some(strikethrough) = text.strikethrough {
        out.set("lineThrough", json!(true));
        out.opt("textDecorationColor", strikethrough.color.map(color));
    }
    out.opt(
        "whiteSpace",
        text.white_space.map(|value| {
            json!(match value {
                WhiteSpace::Normal => "normal",
                WhiteSpace::Nowrap => "nowrap",
            })
        }),
    );
    out.opt(
        "textOverflow",
        text.text_overflow.map(|value| {
            json!(match value {
                TextOverflow::Truncate(_) => "ellipsis",
                TextOverflow::TruncateStart(_) => "ellipsis-start",
                TextOverflow::TruncateMiddle(_) => "ellipsis-middle",
            })
        }),
    );
    out.opt(
        "textAlign",
        text.text_align.map(|value| {
            json!(match value {
                TextAlign::Left => "left",
                TextAlign::Center => "center",
                TextAlign::Right => "right",
            })
        }),
    );
    out.opt("lineClamp", text.line_clamp.map(|value| json!(value)));

    out.opt("cursor", mouse_cursor.map(cursor));
    out.opt("opacity", opacity.map(number));
    out.opt("gridTemplateColumns", grid_cols.map(grid_template));
    out.opt("gridTemplateRows", grid_rows.map(grid_template));
    if let Some(location) = grid_location {
        for (key, range) in [("gridColumn", location.column), ("gridRow", location.row)] {
            if range.start != GridPlacement::Auto || range.end != GridPlacement::Auto {
                out.set(
                    key,
                    json!(format!(
                        "{} / {}",
                        placement(&range.start),
                        placement(&range.end)
                    )),
                );
            }
        }
    }
    #[cfg(debug_assertions)]
    {
        if debug.is_some() {
            out.unmapped.push("debug");
        }
        if debug_below.is_some() {
            out.unmapped.push("debug_below");
        }
    }
    out
}

fn main() -> Result<(), Box<dyn Error>> {
    // 同名时靠前者胜出，与 gpui-shell 的索引表一致。
    let mut styles: BTreeMap<&'static str, StyleRefinement> = BTreeMap::new();
    for method in [
        gpui_base::styled_ext_reflection_methods::<StyleRefinement>(),
        gpui::styled_reflection::methods::<StyleRefinement>(),
    ]
    .into_iter()
    .flatten()
    {
        styles
            .entry(method.name)
            .or_insert_with(|| method.invoke(StyleRefinement::default()));
    }
    for (name, apply) in EXTRA_NULLARY {
        styles
            .entry(name)
            .or_insert_with(|| apply(StyleRefinement::default()));
    }

    let mut groups: Vec<String> = Vec::new();
    let mut indices: BTreeMap<String, usize> = BTreeMap::new();
    let mut names = String::new();
    let mut unmapped = String::new();
    for (name, refinement) in styles {
        let converted = convert(refinement);
        if !converted.unmapped.is_empty() {
            writeln!(
                unmapped,
                "  {name}: {},",
                serde_json::to_string(&converted.unmapped.join(", "))?
            )?;
        }
        let group = serde_json::to_string(&converted.style)?;
        let index = *indices.entry(group.clone()).or_insert_with(|| {
            groups.push(group);
            groups.len() - 1
        });
        writeln!(names, "  {name}: {index},")?;
    }

    let mut output = String::from(
        "// 由 `cargo run -p fluxdown_ui_plugin_ui --example gen_gpui_styles` 生成，勿手改。\n\n\
         /** 去重后的样式值；零参方法名经 `NULLARY_STYLES` 指向这里。 */\n\
         // `Array.of<T>` 逐项检查类型；数组字面量会让 tsc 推导出过大的联合类型。\n\
         export const STYLE_GROUPS = Array.of<Readonly<Record<string, unknown>>>(\n",
    );
    for group in &groups {
        writeln!(output, "  {group},")?;
    }
    output.push_str(
        ");\n\n/** GPUI 全部零参样式方法。 */\n\
         export const NULLARY_STYLES: Readonly<Record<string, number>> = {\n",
    );
    output.push_str(&names);
    output.push_str(
        "};\n\n/** NSH 无法表达的字段（方法名 → 字段名）；这些部分调用后不生效。 */\n\
         export const UNMAPPED_STYLES: Readonly<Record<string, string>> = {\n",
    );
    output.push_str(&unmapped);
    output.push_str("};\n");

    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/plugin-ui/src/gpui/styles.gen.ts");
    if std::env::args().any(|arg| arg == "--check") {
        if std::fs::read_to_string(&path)? != output {
            return Err(format!("{} 已过期，请重新生成", path.display()).into());
        }
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, output)?;
    Ok(())
}
