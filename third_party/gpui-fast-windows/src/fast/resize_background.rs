// Modified by Longbridge for gpui-fast.
//! What shows in a window's client area where its last frame does not reach.
//!
//! In a live resize the window's edge and its content reach the screen in
//! different compositions, so for a frame or two part of the client area has
//! no content. Without DirectComposition (`GPUI_DISABLE_DIRECT_COMPOSITION`)
//! that part shows what `WM_ERASEBKGND` painted, the window class's black
//! brush, or the swap chain's own background, black too: a black strip along
//! the edge, on any app that is not black. Both now take the color the last
//! frame showed along its right edge or, while only the height changes, along
//! its bottom one.
//!
//! They stay as they were, black, where one color cannot stand for that
//! edge: where no color shows along more than half of it, as with a gradient
//! or an image, or where a backdrop shows through. So do transparent and
//! blurred windows: DWM adds what GDI paints there to what is behind the
//! window, so only black is see-through.
//!
//! With DirectComposition the window has no surface of its own to paint, and
//! nothing here runs.

use std::cell::Cell;

use gpui::{
    Bounds, Hsla, LayerFrame, Point, Primitive, Quad, Rgba, ScaledPixels, Scene, Size,
    WindowBackgroundAppearance, decode_layer_tile, point,
};
use windows::Win32::{
    Foundation::{COLORREF, RECT, WPARAM},
    Graphics::Gdi::{DC_BRUSH, FillRect, GetStockObject, HBRUSH, HDC, SetDCBrushColor},
    UI::WindowsAndMessaging::GetClientRect,
};

use crate::{WindowsWindow, WindowsWindowInner};

/// How far inside the window's edges its colors are read, in logical pixels:
/// past a border, round corners and a thin scrollbar.
const INSET: f32 = 12.;
/// How many places along each edge are read.
const SAMPLES_PER_EDGE: usize = 8;

const BLACK: Rgba = Rgba {
    r: 0.,
    g: 0.,
    b: 0.,
    a: 1.,
};

#[derive(Default)]
pub(crate) struct ResizeBackground {
    last_frame: Cell<EdgeColors>,
    resized_edge: Cell<Edge>,
    /// Whether the swap chain's background was set to something other than its default.
    swap_chain_colored: Cell<bool>,
}

/// The colors along the edges of a frame, `None` for the class brush.
#[derive(Clone, Copy, Default)]
struct EdgeColors {
    size: Size<ScaledPixels>,
    right: Option<Rgba>,
    bottom: Option<Rgba>,
}

/// An edge the strip appears at.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Edge {
    #[default]
    Right,
    Bottom,
}

impl Edge {
    /// The edge to color now that the window went from `from` to `to`, `self` if it kept its
    /// size: a window is also erased after the frame of its new size was drawn.
    fn after_resize(self, from: Size<ScaledPixels>, to: Size<ScaledPixels>) -> Self {
        // The window's size is rounded to whole pixels on its way through logical ones.
        let differ = |a: ScaledPixels, b: ScaledPixels| (a.0 - b.0).abs() > 0.75;
        if differ(from.width, to.width) {
            Self::Right
        } else if differ(from.height, to.height) {
            Self::Bottom
        } else {
            self
        }
    }
}

impl ResizeBackground {
    /// The color for the strip that appears in a window of `size` now.
    fn strip_color(&self, colors: EdgeColors, size: Size<ScaledPixels>) -> Option<Rgba> {
        let last_size = self.last_frame.get().size;
        let edge = self.resized_edge.get().after_resize(last_size, size);
        self.resized_edge.set(edge);
        match edge {
            Edge::Right => colors.right,
            Edge::Bottom => colors.bottom,
        }
    }
}

/// Called with every frame about to be drawn.
pub(crate) fn frame_drawn(window: &WindowsWindow, scene: &Scene) {
    let renderer = window.state.renderer.borrow();
    if gpui_renderer_d3d11::fast::composes(&renderer) {
        return;
    }
    let scale = window.state.scale_factor.get();
    let size = window.state.logical_size.get().scale(scale);
    let appearance = window.state.background_appearance.get();
    let state = &window.state.fast_resize_background;
    let colors = edge_colors(scene, size, INSET * scale, appearance);
    let color = state.strip_color(colors, size);
    state.last_frame.set(colors);
    if state.swap_chain_colored.replace(color.is_some()) || color.is_some() {
        gpui_renderer_d3d11::fast::set_swap_chain_background(&renderer, color.unwrap_or(BLACK));
    }
}

fn edge_colors(
    scene: &Scene,
    size: Size<ScaledPixels>,
    inset: f32,
    appearance: WindowBackgroundAppearance,
) -> EdgeColors {
    if see_through(appearance) {
        return EdgeColors {
            size,
            ..Default::default()
        };
    }
    let (width, height) = (size.width.0, size.height.0);
    let right = (width - inset).max(width / 2.);
    let bottom = (height - inset).max(height / 2.);
    let mut samples: [Sample; SAMPLES_PER_EDGE * 2] = std::array::from_fn(|index| {
        let along = ((index % SAMPLES_PER_EDGE) as f32 + 0.5) / SAMPLES_PER_EDGE as f32;
        Sample::new(if index < SAMPLES_PER_EDGE {
            point(ScaledPixels(right), ScaledPixels(height * along))
        } else {
            point(ScaledPixels(width * along), ScaledPixels(bottom))
        })
    });
    let corner = point(ScaledPixels(right), ScaledPixels(bottom));

    // Primitives are in drawing order, so the last one over a sample is on top.
    for sprite in &scene.polychrome_sprites {
        let bounds = sprite.bounds.intersect(&sprite.content_mask.bounds);
        if !reaches_edge(&bounds, corner) {
            continue;
        }
        let tile = decode_layer_tile(sprite.tile.texture_id, sprite.tile.tile_id).and_then(
            |(key, tile)| {
                let layer = scene.layers.frames.iter().find(|layer| layer.key == key)?;
                Some((layer, layer.tile_bounds(tile).origin - sprite.bounds.origin))
            },
        );
        for sample in samples.iter_mut() {
            if bounds.contains(&sample.position) {
                sample.sprite = Some((sprite.order, tile));
            }
        }
    }
    for quad in scene.quads.iter().rev() {
        if !samples
            .iter()
            .any(|sample| matches!(sample.shows, Shows::Unknown))
        {
            break;
        }
        let bounds = quad.bounds.intersect(&quad.content_mask.bounds);
        if !reaches_edge(&bounds, corner) {
            continue;
        }
        for sample in samples.iter_mut() {
            if matches!(sample.shows, Shows::Unknown) && bounds.contains(&sample.position) {
                match sample.sprite {
                    // Sprites are drawn after the quads of the same order.
                    Some((order, tile)) if order >= quad.order => sample.reach_sprite(tile),
                    _ => sample.reach_quad(quad),
                }
            }
        }
    }
    // What the renderer clears the frame to.
    let clear = (appearance == WindowBackgroundAppearance::Opaque).then(|| gpui::white().into());
    for sample in samples.iter_mut() {
        if matches!(sample.shows, Shows::Unknown) {
            match sample.sprite {
                Some((_, tile)) => sample.reach_sprite(tile),
                None => sample.reach(clear),
            }
        }
    }
    for layer in &scene.layers.frames {
        look_into_layer(layer, &mut samples, corner);
    }

    let (right, bottom) = samples.split_at(SAMPLES_PER_EDGE);
    EdgeColors {
        size,
        right: most_shown(right),
        bottom: most_shown(bottom),
    }
}

/// Whether what GDI paints in a window of this appearance is added to what is behind it.
fn see_through(appearance: WindowBackgroundAppearance) -> bool {
    use WindowBackgroundAppearance::{Blurred, Transparent};
    matches!(appearance, Transparent | Blurred)
}

/// Whether `bounds` can cover a sample, all of which are on the lines left of and above `corner`.
/// Most primitives cannot.
fn reaches_edge(bounds: &Bounds<ScaledPixels>, corner: Point<ScaledPixels>) -> bool {
    bounds.right() > corner.x || bounds.bottom() > corner.y
}

/// Finds what the samples that show `layer` show of its content.
fn look_into_layer(layer: &LayerFrame, samples: &mut [Sample], window_corner: Point<ScaledPixels>) {
    let shows_layer = |sample: &Sample| match sample.shows {
        Shows::Layer(shown, offset) if shown.key == layer.key => Some(offset),
        _ => None,
    };
    // Every tile of a layer is drawn at the same offset from its content.
    let Some(offset) = samples.iter().find_map(shows_layer) else {
        return;
    };
    for primitive in layer.content.primitives_from_top() {
        let (bounds, mask) = match primitive {
            Primitive::Quad(quad) => (quad.bounds, quad.content_mask.bounds),
            Primitive::PolychromeSprite(sprite) => (sprite.bounds, sprite.content_mask.bounds),
            _ => continue,
        };
        let bounds = bounds.intersect(&mask);
        if !reaches_edge(&bounds, window_corner + offset) {
            continue;
        }
        if !samples.iter().any(|sample| shows_layer(sample).is_some()) {
            break;
        }
        for sample in samples.iter_mut() {
            if shows_layer(sample).is_some() && bounds.contains(&(sample.position + offset)) {
                match primitive {
                    Primitive::Quad(quad) => sample.reach_quad(quad),
                    _ => sample.reach(None),
                }
            }
        }
    }
    for sample in samples.iter_mut() {
        if shows_layer(sample).is_some() {
            sample.reach(Some(layer.background));
        }
    }
}

/// The color more than half of `samples` show.
fn most_shown(samples: &[Sample]) -> Option<Rgba> {
    let color = |sample: &Sample| match sample.shows {
        Shows::Color(color) => Some(color),
        _ => None,
    };
    samples.iter().filter_map(color).find(|candidate| {
        // As they reach the screen, in 8 bits per channel.
        let same = |other: Rgba| colorref(other) == colorref(*candidate);
        let count = samples
            .iter()
            .filter_map(color)
            .filter(|c| same(*c))
            .count();
        count * 2 > samples.len()
    })
}

/// A place in the frame, looked at from the top down.
struct Sample<'a> {
    position: Point<ScaledPixels>,
    /// The topmost sprite here: its draw order and, if it is a scroll layer's tile, the layer and
    /// how far its content is from where it shows.
    sprite: Option<(u32, Option<(&'a LayerFrame, Point<ScaledPixels>)>)>,
    /// The translucent quads so far, blended, with premultiplied alpha.
    front: Rgba,
    /// What is below them.
    shows: Shows<'a>,
}

#[derive(Clone, Copy)]
enum Shows<'a> {
    Unknown,
    Layer(&'a LayerFrame, Point<ScaledPixels>),
    /// The final color, with `front` blended over it.
    Color(Rgba),
    NoOneColor,
}

impl<'a> Sample<'a> {
    fn new(position: Point<ScaledPixels>) -> Self {
        Self {
            position,
            sprite: None,
            front: Rgba { a: 0., ..BLACK },
            shows: Shows::Unknown,
        }
    }

    fn reach_quad(&mut self, quad: &Quad) {
        if quad.background.is_transparent() {
            return;
        }
        match quad.background.as_solid() {
            Some(color) if !color.is_opaque() => self.look_through(color),
            color => self.reach(color.map(Rgba::from)),
        }
    }

    fn look_through(&mut self, color: Hsla) {
        let color = Rgba::from(color);
        let front = self.front;
        let alpha = (1. - front.a) * color.a;
        self.front = Rgba {
            r: front.r + color.r * alpha,
            g: front.g + color.g * alpha,
            b: front.b + color.b * alpha,
            a: front.a + alpha,
        };
    }

    fn reach_sprite(&mut self, tile: Option<(&'a LayerFrame, Point<ScaledPixels>)>) {
        self.shows = match tile {
            Some((layer, offset)) => Shows::Layer(layer, offset),
            None => Shows::NoOneColor,
        };
    }

    /// Reaches something opaque, of one color or none.
    fn reach(&mut self, color: Option<Rgba>) {
        let front = self.front;
        self.shows = color.map_or(Shows::NoOneColor, |back| {
            Shows::Color(Rgba {
                r: front.r + back.r * (1. - front.a),
                g: front.g + back.g * (1. - front.a),
                b: front.b + back.b * (1. - front.a),
                a: 1.,
            })
        });
    }
}

/// Handles `WM_ERASEBKGND`; `None` leaves it to the class brush.
pub(crate) fn erase(window: &WindowsWindowInner, wparam: WPARAM) -> Option<isize> {
    if see_through(window.state.background_appearance.get()) {
        return None;
    }
    let state = &window.state.fast_resize_background;
    let hdc = HDC(wparam.0 as _);
    let mut client = RECT::default();
    unsafe {
        GetClientRect(window.hwnd, &mut client).ok()?;
        let size = Size {
            width: ScaledPixels(client.right as f32),
            height: ScaledPixels(client.bottom as f32),
        };
        let color = state.strip_color(state.last_frame.get(), size)?;
        SetDCBrushColor(hdc, colorref(color));
        FillRect(hdc, &client, HBRUSH(GetStockObject(DC_BRUSH).0));
    }
    Some(1)
}

fn colorref(color: Rgba) -> COLORREF {
    let channel = |value: f32| (value.clamp(0., 1.) * 255.).round() as u32;
    COLORREF(channel(color.r) | channel(color.g) << 8 | channel(color.b) << 16)
}

#[cfg(test)]
mod tests {
    use gpui::{
        AtlasTextureId, AtlasTextureKind, AtlasTile, Background, Bounds, ContentMask,
        PolychromeSprite, Quad, ScaledPixels, Scene, WindowBackgroundAppearance, hsla,
        linear_color_stop, linear_gradient, point, rgb, size,
    };

    use super::{Edge, colorref, edge_colors};
    use WindowBackgroundAppearance::{Blurred, MicaBackdrop, Opaque, Transparent};

    type TestQuad = (u32, Bounds<ScaledPixels>, Bounds<ScaledPixels>, Background);

    const WHITE: Option<u32> = Some(0xffffff);
    /// `rgb(0x123456)` as a `COLORREF`.
    const DARK: Option<u32> = Some(0x563412);

    fn bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
        Bounds::new(
            point(ScaledPixels(x), ScaledPixels(y)),
            size(ScaledPixels(width), ScaledPixels(height)),
        )
    }

    fn whole() -> Bounds<ScaledPixels> {
        bounds(0., 0., 800., 600.)
    }

    fn quad(order: u32, bounds: Bounds<ScaledPixels>, color: u32) -> TestQuad {
        (order, bounds, bounds, rgb(color).into())
    }

    fn scene(quads: &[TestQuad]) -> Scene {
        let mut scene = Scene::default();
        for (order, bounds, mask, background) in quads {
            scene.quads.push(Quad {
                order: *order,
                border_style: Default::default(),
                bounds: *bounds,
                content_mask: ContentMask { bounds: *mask },
                background: *background,
                border_color: Default::default(),
                corner_radii: Default::default(),
                border_widths: Default::default(),
            });
        }
        scene
    }

    fn colors_of(scene: &Scene, appearance: WindowBackgroundAppearance) -> [Option<u32>; 2] {
        let colors = edge_colors(scene, whole().size, 12., appearance);
        [colors.right, colors.bottom].map(|color| color.map(|color| colorref(color).0))
    }

    /// The color of both edges, which must be the same.
    fn color_of(scene: &Scene, appearance: WindowBackgroundAppearance) -> Option<u32> {
        let [right, bottom] = colors_of(scene, appearance);
        assert_eq!(right, bottom);
        right
    }

    fn color(quads: &[TestQuad], appearance: WindowBackgroundAppearance) -> Option<u32> {
        color_of(&scene(quads), appearance)
    }

    #[test]
    fn resizing_shows_the_color_visible_at_the_edges() {
        let root = quad(1, whole(), 0x123456);
        let child = quad(2, bounds(0., 0., 80., 60.), 0xff0000);
        let scrollbar = quad(2, bounds(792., 0., 8., 600.), 0xffff00);
        assert_eq!(color(&[root, child, scrollbar], Opaque), DARK);

        // A bordered root is painted in pieces of one order that all have its bounds.
        let strip = (1, whole(), bounds(0., 0., 800., 1.), rgb(0x00ff00).into());
        let interior = (1, whole(), bounds(1., 1., 798., 598.), rgb(0x123456).into());
        assert_eq!(color(&[strip, interior, child], Opaque), DARK);

        // Panes that fill the window without a root color, and a page over a light root.
        let title = quad(1, bounds(0., 0., 800., 40.), 0x202024);
        let body = quad(1, bounds(0., 40., 800., 560.), 0x123456);
        assert_eq!(color(&[title, body], Opaque), DARK);
        let light_root = quad(1, whole(), 0xffffff);
        let page = quad(2, whole(), 0x123456);
        assert_eq!(color(&[light_root, page], Opaque), DARK);

        // A light status bar under a dark page, and an edge split evenly.
        let status = quad(3, bounds(0., 576., 800., 24.), 0xffffff);
        let scene_with_status = scene(&[light_root, page, status]);
        assert_eq!(colors_of(&scene_with_status, Opaque), [DARK, WHITE]);
        let half = quad(3, bounds(0., 0., 400., 600.), 0x202024);
        assert_eq!(colors_of(&scene(&[page, half]), Opaque), [DARK, None]);

        // A dimmed root.
        let dim = (2, whole(), whole(), hsla(0., 0., 0., 0.5).into());
        assert_eq!(color(&[light_root, dim], Opaque), Some(0x808080));
    }

    #[test]
    fn the_strip_takes_the_color_of_the_edge_being_dragged() {
        let from = whole().size;
        let to = |width, height| size(ScaledPixels(width), ScaledPixels(height));
        for edge in [Edge::Right, Edge::Bottom] {
            assert_eq!(edge.after_resize(from, to(820., 600.)), Edge::Right);
            assert_eq!(edge.after_resize(from, to(820., 620.)), Edge::Right);
            assert_eq!(edge.after_resize(from, to(800., 620.)), Edge::Bottom);
            assert_eq!(edge.after_resize(from, to(800., 580.)), Edge::Bottom);
            assert_eq!(edge.after_resize(from, to(800.4, 600.4)), edge);
        }
    }

    #[test]
    fn resizing_shows_the_clear_color_where_nothing_covers_it() {
        let child = quad(1, bounds(0., 0., 80., 60.), 0xff0000);
        for quads in [&[][..], &[child]] {
            assert_eq!(color(quads, Opaque), WHITE);
            assert_eq!(color(quads, MicaBackdrop), None);
        }
    }

    #[test]
    fn resizing_leaves_the_class_brush_without_one_opaque_color() {
        let root = quad(1, whole(), 0x123456);
        assert_eq!(color(&[root], MicaBackdrop), DARK);
        assert_eq!(color(&[root], Transparent), None);
        assert_eq!(color(&[root], Blurred), None);

        let gradient = linear_gradient(
            90.,
            linear_color_stop(rgb(0x123456), 0.),
            linear_color_stop(rgb(0xff0000), 1.),
        );
        let gradient = (2, whole(), whole(), gradient);
        assert_eq!(color(&[root, gradient], Opaque), None);
    }

    #[test]
    fn resizing_sees_images_and_scroll_layers() {
        let sprite = |order, texture_id| PolychromeSprite {
            order,
            pad: 0,
            tile: AtlasTile {
                texture_id,
                tile_id: gpui::layer_tile_id(gpui::TileCoord { x: 0, y: 0 }),
                padding: 0,
                bounds: Default::default(),
            },
            grayscale: false.into(),
            opacity: 1.,
            bounds: whole(),
            content_mask: ContentMask { bounds: whole() },
            corner_radii: Default::default(),
        };
        let image = AtlasTextureId {
            index: 0,
            kind: AtlasTextureKind::Polychrome,
        };

        let mut over = scene(&[quad(1, whole(), 0x123456)]);
        over.polychrome_sprites.push(sprite(1, image));
        assert_eq!(color_of(&over, Opaque), None);
        let mut under = scene(&[quad(2, whole(), 0x123456)]);
        under.polychrome_sprites.push(sprite(1, image));
        assert_eq!(color_of(&under, Opaque), DARK);

        // A scroll layer, scrolled down 256 pixels: its background, then a page in its content.
        let key = gpui::LayerKey(3);
        let tiled = |content: Scene| {
            let mut scene = scene(&[quad(1, whole(), 0xffffff)]);
            let mut tile = sprite(2, gpui::layer_tile_texture_id(key));
            tile.tile.tile_id = gpui::layer_tile_id(gpui::TileCoord { x: 0, y: 1 });
            scene.polychrome_sprites.push(tile);
            scene.layers.frames.push(gpui::LayerFrame {
                key,
                generation: 0,
                background: rgb(0xffffff),
                tile_size: 256,
                content: content.into(),
                dirty_tiles: Default::default(),
            });
            scene
        };
        assert_eq!(color_of(&tiled(Scene::default()), Opaque), WHITE);
        let mut content = Scene::default();
        let above = quad(0, bounds(0., 0., 800., 256.), 0xff0000);
        let page = quad(0, bounds(0., 256., 800., 600.), 0x123456);
        for quad in scene(&[above, page]).quads {
            content.insert_primitive(quad);
        }
        assert_eq!(color_of(&tiled(content), Opaque), DARK);
    }
}
