// Modified by Longbridge for gpui-fast.
//! Shape warm lines under a shared lock. Only the second pass can populate
//! the tab, format and fallback caches, even for lines spanning many formats.

use std::cell::Cell;
use std::ops::Deref;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

use anyhow::Result;
use gpui::{FontId, FontRun, LineLayout, Pixels};
use gpui_util::{ResultExt, collections::FxHashMap};
use windows::{
    Win32::Graphics::DirectWrite::{
        DWRITE_FONT_STRETCH_NORMAL, DWRITE_READING_DIRECTION_RIGHT_TO_LEFT,
        DWRITE_WORD_WRAPPING_NO_WRAP, IDWriteTextFormat1,
    },
    core::Interface,
};

use crate::direct_write::{
    DirectWriteComponents, DirectWriteState, DirectWriteTextSystem, StringIndexConverter,
};

/// Bounds the cache for text shown at many sizes, as while zooming. An
/// interface uses a few dozen font, size and direction combinations.
const MAX_FORMATS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct FormatKey {
    font_id: FontId,
    font_size_bits: u32,
    tab_interval_bits: Option<u32>,
    right_to_left: bool,
}

impl FormatKey {
    fn from_parts(
        font_id: FontId,
        font_size: Pixels,
        tab_interval: Option<Pixels>,
        right_to_left: bool,
    ) -> Self {
        Self {
            font_id,
            font_size_bits: font_size.as_f32().to_bits(),
            tab_interval_bits: tab_interval.map(|interval| interval.as_f32().to_bits()),
            right_to_left,
        }
    }
}

pub(crate) struct TextFormatCache {
    formats: FxHashMap<FormatKey, IDWriteTextFormat1>,
    #[cfg(test)]
    pub(crate) formats_created: usize,
    #[cfg(test)]
    read_path_hits: AtomicUsize,
}

impl TextFormatCache {
    pub(crate) fn new() -> Self {
        Self {
            formats: FxHashMap::default(),
            #[cfg(test)]
            formats_created: 0,
            #[cfg(test)]
            read_path_hits: AtomicUsize::new(0),
        }
    }
}

/// Drops cached text formats after a font collection change.
pub(crate) fn clear(cache: &mut TextFormatCache) {
    cache.formats.clear();
}

/// Shared access suffices for shaping. On a miss the reader gives up the
/// whole line. The writer rechecks each lookup and fills misses in place,
/// so even a line with more than MAX_FORMATS distinct segments finishes.
pub(crate) enum Shaper<'a> {
    Read(&'a DirectWriteState),
    Write(&'a mut DirectWriteState),
}

impl Deref for Shaper<'_> {
    type Target = DirectWriteState;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Read(state) => state,
            Self::Write(state) => state,
        }
    }
}

pub(crate) enum ShapeError {
    NeedsWrite,
    Failed(anyhow::Error),
}

impl From<anyhow::Error> for ShapeError {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed(error)
    }
}

impl From<windows::core::Error> for ShapeError {
    fn from(error: windows::core::Error) -> Self {
        Self::Failed(error.into())
    }
}

#[derive(Default)]
pub(crate) struct Scratch {
    pub(crate) text: Vec<u16>,
    pub(crate) glyph_utf16_starts: Vec<usize>,
    pub(crate) run_order: Vec<(f32, usize)>,
    pub(crate) index_converter: StringIndexConverter,
}

impl Scratch {
    pub(crate) fn reset(&mut self, text: &str) {
        self.index_converter.reset(text);
        self.run_order.clear();
    }
}

thread_local! {
    // Take the buffers out while shaping so a reentrant call gets its own.
    static SCRATCH: Cell<Scratch> = Cell::default();
}

pub(crate) fn format<'a>(
    shaper: &'a mut Shaper<'_>,
    components: &DirectWriteComponents,
    font_id: FontId,
    font_size: Pixels,
    tab_interval: Option<Pixels>,
    right_to_left: bool,
) -> Result<&'a IDWriteTextFormat1, ShapeError> {
    let key = FormatKey::from_parts(font_id, font_size, tab_interval, right_to_left);
    let state = match shaper {
        Shaper::Read(state) => {
            return state
                .fast_format_cache
                .formats
                .get(&key)
                .ok_or(ShapeError::NeedsWrite);
        }
        Shaper::Write(state) => &mut **state,
    };
    let cache = &mut state.fast_format_cache;
    if !cache.formats.contains_key(&key) {
        let font_info = &state.fonts[font_id.0];
        let format = unsafe {
            let format: IDWriteTextFormat1 = components
                .factory
                .CreateTextFormat(
                    &font_info.font_family_h,
                    &font_info.font_collection,
                    font_info.font_face.GetWeight(),
                    font_info.font_face.GetStyle(),
                    DWRITE_FONT_STRETCH_NORMAL,
                    font_size.as_f32(),
                    &components.locale,
                )?
                .cast()?;
            if let Some(ref fallbacks) = font_info.fallbacks {
                format.SetFontFallback(fallbacks)?;
            }
            if let Some(tab_interval) = tab_interval {
                format.SetIncrementalTabStop(tab_interval.as_f32())?;
            }
            if right_to_left {
                format.SetReadingDirection(DWRITE_READING_DIRECTION_RIGHT_TO_LEFT)?;
                format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            }
            format
        };
        #[cfg(test)]
        {
            cache.formats_created += 1;
        }
        if cache.formats.len() >= MAX_FORMATS {
            cache.formats.clear();
        }
        cache.formats.insert(key, format);
    }
    Ok(&cache.formats[&key])
}

pub(crate) fn layout_line(
    system: &DirectWriteTextSystem,
    text: &str,
    font_size: Pixels,
    runs: &[FontRun],
) -> LineLayout {
    let mut scratch = SCRATCH.take();
    let state = system.state.read();
    let result = DirectWriteState::shape_line(
        &mut Shaper::Read(&state),
        &system.components,
        text,
        font_size,
        runs,
        &mut scratch,
    );
    SCRATCH.set(scratch);
    let result = match result {
        Ok(layout) => {
            #[cfg(test)]
            state
                .fast_format_cache
                .read_path_hits
                .fetch_add(1, AtomicOrdering::Relaxed);
            state.report_missing_glyphs(text, runs, &layout);
            return layout;
        }
        Err(ShapeError::NeedsWrite) => {
            drop(state);
            let mut state = system.state.write();
            let layout = state.layout_line(&system.components, text, font_size, runs);
            if let Ok(layout) = &layout {
                state.report_missing_glyphs(text, runs, layout);
            }
            layout
        }
        Err(ShapeError::Failed(error)) => Err(error),
    };
    result.log_err().unwrap_or(LineLayout {
        font_size,
        ..Default::default()
    })
}

impl DirectWriteState {
    fn layout_line(
        &mut self,
        components: &DirectWriteComponents,
        text: &str,
        font_size: Pixels,
        runs: &[FontRun],
    ) -> Result<LineLayout> {
        let mut scratch = SCRATCH.take();
        let result = Self::shape_line(
            &mut Shaper::Write(self),
            components,
            text,
            font_size,
            runs,
            &mut scratch,
        );
        SCRATCH.set(scratch);
        match result {
            Ok(layout) => Ok(layout),
            Err(ShapeError::Failed(error)) => Err(error),
            Err(ShapeError::NeedsWrite) => unreachable!("already holding the write lock"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::sync::atomic::Ordering as AtomicOrdering;
    use std::sync::{Arc, Barrier, Mutex, mpsc};
    use std::time::Duration;

    use anyhow::Result;
    use gpui::{
        Bounds, DevicePixels, FallbackFontClass, Font, FontId, FontRun, FontWeight, GlyphId,
        LineLayout, MissingGlyph, MissingGlyphSink, PlatformTextSystem, RenderGlyphParams, Size,
        px,
    };
    use windows::{
        Win32::Graphics::DirectWrite::{
            DWRITE_FONT_SIMULATIONS, DWRITE_FONT_STYLE, DWRITE_FONT_WEIGHT,
        },
        core::HSTRING,
    };

    use super::MAX_FORMATS;
    use crate::direct_write::DirectWriteTextSystem;

    const FALLBACK_REGULAR: &[u8] =
        include_bytes!("../../../gpui/test_fonts/GpuiTestFallback-Regular.ttf");

    #[derive(Default)]
    struct RecordingSink {
        calls: Mutex<Vec<Vec<MissingGlyph>>>,
    }

    impl RecordingSink {
        fn take(&self) -> Vec<Vec<MissingGlyph>> {
            std::mem::take(&mut *self.calls.lock().unwrap_or_else(|error| error.into_inner()))
        }
    }

    impl MissingGlyphSink for RecordingSink {
        fn report(&self, missing_glyphs: Vec<MissingGlyph>) {
            self.calls
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(missing_glyphs);
        }
    }

    fn run_face_descriptor(
        system: &DirectWriteTextSystem,
        font_id: FontId,
    ) -> (
        HSTRING,
        DWRITE_FONT_WEIGHT,
        DWRITE_FONT_STYLE,
        DWRITE_FONT_SIMULATIONS,
    ) {
        let state = system.state.read();
        let font = &state.fonts[font_id.0];
        unsafe {
            (
                font.font_family_h.clone(),
                font.font_face.GetWeight(),
                font.font_face.GetStyle(),
                font.font_face.GetSimulations(),
            )
        }
    }

    fn assert_layouts_match(
        label: &str,
        cached_system: &DirectWriteTextSystem,
        cached: &LineLayout,
        fresh_system: &DirectWriteTextSystem,
        fresh: &LineLayout,
        compare_font_id: bool,
    ) {
        assert_eq!(cached.font_size, fresh.font_size, "{label}: font_size");
        assert_eq!(cached.width, fresh.width, "{label}: width");
        assert_eq!(cached.ascent, fresh.ascent, "{label}: ascent");
        assert_eq!(cached.descent, fresh.descent, "{label}: descent");
        assert_eq!(cached.len, fresh.len, "{label}: len");
        assert_eq!(cached.runs.len(), fresh.runs.len(), "{label}: runs.len()");

        for (run_ix, (cached_run, fresh_run)) in
            cached.runs.iter().zip(fresh.runs.iter()).enumerate()
        {
            if compare_font_id {
                assert_eq!(
                    cached_run.font_id, fresh_run.font_id,
                    "{label}: run {run_ix} font_id"
                );
            } else {
                assert_eq!(
                    run_face_descriptor(cached_system, cached_run.font_id),
                    run_face_descriptor(fresh_system, fresh_run.font_id),
                    "{label}: run {run_ix} font face"
                );
            }
            assert_eq!(
                cached_run.glyphs.len(),
                fresh_run.glyphs.len(),
                "{label}: run {run_ix} glyphs.len()"
            );
            for (glyph_ix, (cached_glyph, fresh_glyph)) in cached_run
                .glyphs
                .iter()
                .zip(fresh_run.glyphs.iter())
                .enumerate()
            {
                assert_eq!(
                    cached_glyph.id, fresh_glyph.id,
                    "{label}: run {run_ix} glyph {glyph_ix} id"
                );
                assert_eq!(
                    cached_glyph.position, fresh_glyph.position,
                    "{label}: run {run_ix} glyph {glyph_ix} position"
                );
                assert_eq!(
                    cached_glyph.index, fresh_glyph.index,
                    "{label}: run {run_ix} glyph {glyph_ix} index"
                );
                assert_eq!(
                    cached_glyph.is_emoji, fresh_glyph.is_emoji,
                    "{label}: run {run_ix} glyph {glyph_ix} is_emoji"
                );
                let x = cached_glyph.position.x + px(0.25);
                assert_eq!(
                    cached.index_for_x(x),
                    fresh.index_for_x(x),
                    "{label}: index_for_x({x:?})"
                );
            }
        }
    }

    fn cache_stats(system: &DirectWriteTextSystem) -> (usize, usize, usize) {
        let state = system.state.read();
        (
            state.fast_format_cache.formats.len(),
            state.fast_format_cache.formats_created,
            state
                .fast_format_cache
                .read_path_hits
                .load(AtomicOrdering::Relaxed),
        )
    }

    #[test]
    fn cached_read_path_matches_uncached_layout_and_missing_glyphs() -> Result<()> {
        let cached = DirectWriteTextSystem::new()?;
        let cached_sink = Arc::new(RecordingSink::default());
        cached.set_missing_glyph_sink(Some(cached_sink.clone()));

        let segoe = cached.font_id(&Font {
            family: "Segoe UI".into(),
            ..Default::default()
        })?;
        let segoe_bold = cached.font_id(&Font {
            family: "Segoe UI".into(),
            weight: FontWeight::BOLD,
            ..Default::default()
        })?;
        let consolas = cached.font_id(&Font {
            family: "Consolas".into(),
            ..Default::default()
        })?;
        let font_size = px(16.0);

        let multi_text = "Regular Bold Tail";
        let multi_runs = [
            FontRun {
                font_id: segoe,
                len: "Regular ".len(),
            },
            FontRun {
                font_id: segoe_bold,
                len: 0,
            },
            FontRun {
                font_id: segoe_bold,
                len: "Bold ".len(),
            },
            FontRun {
                font_id: segoe,
                len: "Tail".len(),
            },
        ];

        let missing_text = "a\u{10FFFF}\u{0301}b";
        let emoji_text = "Hi \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466} \u{2764}\u{FE0F} \u{1F600}";
        let cjk_text = "Hello 你好世界 Rust";
        let rtl_hebrew = "שלום world 123";
        let rtl_arabic = "سمك abc";
        let sep_mixed = "abc\u{2028}שלום";
        let tab_text = "a\tb\t\tc";

        let cases: Vec<(&str, &str, Vec<FontRun>, &str, FontWeight)> = vec![
            (
                "plain_latin",
                "Hello, DirectWrite!",
                vec![FontRun {
                    font_id: segoe,
                    len: "Hello, DirectWrite!".len(),
                }],
                "Segoe UI",
                FontWeight::NORMAL,
            ),
            (
                "multi_run_latin",
                multi_text,
                multi_runs.to_vec(),
                "Segoe UI",
                FontWeight::NORMAL,
            ),
            (
                "mixed_latin_cjk_fallback",
                cjk_text,
                vec![FontRun {
                    font_id: segoe,
                    len: cjk_text.len(),
                }],
                "Segoe UI",
                FontWeight::NORMAL,
            ),
            // Warmed after LTR at the same (Segoe UI, 16px) so a missing RTL key fails.
            (
                "rtl_hebrew",
                rtl_hebrew,
                vec![FontRun {
                    font_id: segoe,
                    len: rtl_hebrew.len(),
                }],
                "Segoe UI",
                FontWeight::NORMAL,
            ),
            (
                "rtl_arabic",
                rtl_arabic,
                vec![FontRun {
                    font_id: segoe,
                    len: rtl_arabic.len(),
                }],
                "Segoe UI",
                FontWeight::NORMAL,
            ),
            (
                "line_separator_mixed_ltr_rtl",
                sep_mixed,
                vec![FontRun {
                    font_id: segoe,
                    len: sep_mixed.len(),
                }],
                "Segoe UI",
                FontWeight::NORMAL,
            ),
            (
                "emoji_cluster",
                emoji_text,
                vec![FontRun {
                    font_id: segoe,
                    len: emoji_text.len(),
                }],
                "Segoe UI",
                FontWeight::NORMAL,
            ),
            (
                "tabs",
                tab_text,
                vec![FontRun {
                    font_id: segoe,
                    len: tab_text.len(),
                }],
                "Segoe UI",
                FontWeight::NORMAL,
            ),
            (
                "missing_glyph_proportional",
                missing_text,
                vec![FontRun {
                    font_id: segoe,
                    len: missing_text.len(),
                }],
                "Segoe UI",
                FontWeight::NORMAL,
            ),
            (
                "missing_glyph_monospace",
                missing_text,
                vec![FontRun {
                    font_id: consolas,
                    len: missing_text.len(),
                }],
                "Consolas",
                FontWeight::NORMAL,
            ),
        ];

        for (label, text, runs, fresh_family, fresh_weight) in cases {
            // First call populates any missing format / fallback face on the write path.
            let _ = cached.layout_line(text, font_size, &runs);
            let first_reports = cached_sink.take();

            // Second call must hit the cached read path without creating a new format.
            let (_, created_before, hits_before) = cache_stats(&cached);
            let cached_layout = cached.layout_line(text, font_size, &runs);
            let cached_reports = cached_sink.take();
            assert_eq!(first_reports, cached_reports, "{label}: retry reports differ");
            let (_, created_after, hits_after) = cache_stats(&cached);
            assert_eq!(
                created_after, created_before,
                "{label}: cached call created a new text format"
            );
            assert_eq!(
                hits_after,
                hits_before + 1,
                "{label}: cached call did not hit the read lock path"
            );

            // Compare against the write path on the same system for exact font_id equality.
            let write_layout =
                cached
                    .state
                    .write()
                    .layout_line(&cached.components, text, font_size, &runs)?;
            assert_layouts_match(label, &cached, &cached_layout, &cached, &write_layout, true);

            // Compare against a completely fresh uncached system for every observable field
            // and missing-glyph sink report.
            let fresh = DirectWriteTextSystem::new()?;
            let fresh_sink = Arc::new(RecordingSink::default());
            fresh.set_missing_glyph_sink(Some(fresh_sink.clone()));
            let fresh_runs = if label == "multi_run_latin" {
                let fresh_regular = fresh.font_id(&Font {
                    family: "Segoe UI".into(),
                    ..Default::default()
                })?;
                let fresh_bold = fresh.font_id(&Font {
                    family: "Segoe UI".into(),
                    weight: FontWeight::BOLD,
                    ..Default::default()
                })?;
                vec![
                    FontRun {
                        font_id: fresh_regular,
                        len: "Regular ".len(),
                    },
                    FontRun {
                        font_id: fresh_bold,
                        len: 0,
                    },
                    FontRun {
                        font_id: fresh_bold,
                        len: "Bold ".len(),
                    },
                    FontRun {
                        font_id: fresh_regular,
                        len: "Tail".len(),
                    },
                ]
            } else {
                let fresh_font = fresh.font_id(&Font {
                    family: fresh_family.into(),
                    weight: fresh_weight,
                    ..Default::default()
                })?;
                vec![FontRun {
                    font_id: fresh_font,
                    len: text.len(),
                }]
            };
            let fresh_layout =
                fresh
                    .state
                    .write()
                    .layout_line(&fresh.components, text, font_size, &fresh_runs)?;
            fresh
                .state
                .read()
                .report_missing_glyphs(text, &fresh_runs, &fresh_layout);
            let fresh_reports = fresh_sink.take();

            assert_layouts_match(label, &cached, &cached_layout, &fresh, &fresh_layout, false);
            assert_eq!(
                cached_reports, fresh_reports,
                "{label}: missing-glyph reports differ"
            );

            // Non-vacuous positive checks so each case exercises its intended branch.
            match label {
                "mixed_latin_cjk_fallback" => {
                    assert!(
                        cached_layout.runs.iter().any(|run| run.font_id != segoe),
                        "expected CJK fallback font run"
                    );
                }
                "emoji_cluster" => {
                    assert!(
                        cached_layout
                            .runs
                            .iter()
                            .flat_map(|run| run.glyphs.iter())
                            .any(|glyph| glyph.is_emoji),
                        "expected at least one color emoji glyph"
                    );
                }
                "missing_glyph_proportional" => {
                    assert_eq!(
                        cached_reports,
                        vec![vec![MissingGlyph::new(
                            "\u{10FFFF}\u{0301}".into(),
                            FallbackFontClass::Proportional,
                        )]]
                    );
                }
                "missing_glyph_monospace" => {
                    assert_eq!(
                        cached_reports,
                        vec![vec![MissingGlyph::new(
                            "\u{10FFFF}\u{0301}".into(),
                            FallbackFontClass::Monospace,
                        )]]
                    );
                }
                _ => {}
            }
        }
        Ok(())
    }

    #[test]
    fn format_cache_is_cleared_when_fonts_are_added() -> Result<()> {
        let system = DirectWriteTextSystem::new()?;
        let segoe = system.font_id(&Font {
            family: "Segoe UI".into(),
            ..Default::default()
        })?;
        let runs = [FontRun {
            font_id: segoe,
            len: 5,
        }];

        let _ = system.layout_line("hello", px(16.0), &runs);
        let (len, created_after_first, hits_after_first) = cache_stats(&system);
        assert_eq!(len, 1);
        assert_eq!(created_after_first, 1);
        assert_eq!(hits_after_first, 0);

        let _ = system.layout_line("world", px(16.0), &runs);
        let (len, created_after_second, hits_after_second) = cache_stats(&system);
        assert_eq!(len, 1);
        assert_eq!(created_after_second, 1);
        assert_eq!(hits_after_second, 1);

        // Adding custom fonts replaces custom_font_collection and must clear cached formats.
        system.add_fonts(vec![Cow::Borrowed(FALLBACK_REGULAR)])?;
        let (len, _, _) = cache_stats(&system);
        assert_eq!(len, 0, "add_fonts must clear the text format cache");

        let _ = system.layout_line("hello", px(16.0), &runs);
        let (len, created_after_reload, hits_after_reload) = cache_stats(&system);
        assert_eq!(len, 1);
        assert_eq!(created_after_reload, created_after_second + 1);
        assert_eq!(hits_after_reload, hits_after_second);

        let _ = system.layout_line("again", px(16.0), &runs);
        let (len, created_after_rehit, hits_after_rehit) = cache_stats(&system);
        assert_eq!(len, 1);
        assert_eq!(created_after_rehit, created_after_reload);
        assert_eq!(hits_after_rehit, hits_after_reload + 1);

        // Missing family triggers system_font_collection refresh in select_and_cache_font.
        let missing_family = system.font_id(&Font {
            family: "DefinitelyNoSuchFontFamily_Pr02Test".into(),
            ..Default::default()
        });
        assert!(missing_family.is_err());
        let (len, _, _) = cache_stats(&system);
        assert_eq!(
            len, 0,
            "system font collection refresh must clear the text format cache"
        );
        Ok(())
    }

    #[test]
    fn format_cache_is_bounded_across_font_sizes() -> Result<()> {
        let system = DirectWriteTextSystem::new()?;
        let segoe = system.font_id(&Font {
            family: "Segoe UI".into(),
            ..Default::default()
        })?;
        let runs = [FontRun {
            font_id: segoe,
            len: 5,
        }];
        for step in 0..MAX_FORMATS {
            system.layout_line("hello", px(8.0 + step as f32 * 0.25), &runs);
        }
        assert_eq!(cache_stats(&system).0, MAX_FORMATS);

        let next_size = px(8.0 + MAX_FORMATS as f32 * 0.25);
        system.layout_line("hello", next_size, &runs);
        let (len, _, hits) = cache_stats(&system);
        assert_eq!(len, 1);
        system.layout_line("world", next_size, &runs);
        assert_eq!(cache_stats(&system).2, hits + 1);
        Ok(())
    }

    #[test]
    fn concurrent_layout_and_rasterize_match_serial_and_share_read_lock() -> Result<()> {
        let system = DirectWriteTextSystem::new()?;
        let segoe = system.font_id(&Font {
            family: "Segoe UI".into(),
            ..Default::default()
        })?;
        let font_size = px(16.0);

        // Part A: layout_line must complete while another thread holds state.read().
        let probe_text = "Shared read lock probe";
        let probe_runs = [FontRun {
            font_id: segoe,
            len: probe_text.len(),
        }];
        let probe_serial = system.layout_line(probe_text, font_size, &probe_runs);
        let (tx, rx) = mpsc::channel();
        let read_guard = system.state.read();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let layout = system.layout_line(probe_text, font_size, &probe_runs);
                let _ = tx.send(layout);
            });
            let concurrent_probe = rx
                .recv_timeout(Duration::from_secs(5))
                .expect("layout_line blocked while another thread held the state read lock");
            drop(read_guard);
            assert_layouts_match(
                "read_lock_probe",
                &system,
                &concurrent_probe,
                &system,
                &probe_serial,
                true,
            );
        });

        // Part B: two shaping threads + one rasterizing thread must match serial outputs.
        let corpus: Vec<&str> = vec![
            "Plain Latin text line",
            "Hello 你好世界 Rust",
            "שלום world 123",
            "Hi \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466} \u{2764}\u{FE0F} \u{1F600}",
            "a\tb\t\tc",
        ];
        let mut serial_layouts = Vec::with_capacity(corpus.len());
        let mut glyph_samples: Vec<RenderGlyphParams> = Vec::new();
        for &text in &corpus {
            let runs = [FontRun {
                font_id: segoe,
                len: text.len(),
            }];
            // Warm formats and any fallback faces.
            let _ = system.layout_line(text, font_size, &runs);
            let layout = system.layout_line(text, font_size, &runs);
            for run in &layout.runs {
                for glyph in run.glyphs.iter().take(2) {
                    if glyph.id == GlyphId(0) {
                        continue;
                    }
                    glyph_samples.push(RenderGlyphParams {
                        font_id: run.font_id,
                        glyph_id: glyph.id,
                        font_size,
                        subpixel_variant: Default::default(),
                        scale_factor: 1.0,
                        is_emoji: glyph.is_emoji,
                        subpixel_rendering: !glyph.is_emoji,
                        dilation: 0,
                    });
                }
            }
            serial_layouts.push(layout);
        }
        assert!(
            !glyph_samples.is_empty(),
            "expected at least one glyph to rasterize"
        );
        let serial_rasters: Vec<(Bounds<DevicePixels>, Option<(Size<DevicePixels>, Vec<u8>)>)> =
            glyph_samples
                .iter()
                .map(|params| {
                    let bounds = system
                        .glyph_raster_bounds(params)
                        .expect("serial glyph_raster_bounds");
                    let bitmap = if bounds.size.width.0 > 0 && bounds.size.height.0 > 0 {
                        Some(
                            system
                                .rasterize_glyph(params, bounds)
                                .expect("serial rasterize_glyph"),
                        )
                    } else {
                        None
                    };
                    (bounds, bitmap)
                })
                .collect();

        let (_, created_before, hits_before) = cache_stats(&system);
        let rounds = 50usize;
        let barrier = Barrier::new(3);
        std::thread::scope(|scope| {
            let shaper_fwd = scope.spawn(|| {
                barrier.wait();
                for _ in 0..rounds {
                    for (ix, &text) in corpus.iter().enumerate() {
                        let runs = [FontRun {
                            font_id: segoe,
                            len: text.len(),
                        }];
                        let layout = system.layout_line(text, font_size, &runs);
                        assert_layouts_match(
                            "concurrent_fwd",
                            &system,
                            &layout,
                            &system,
                            &serial_layouts[ix],
                            true,
                        );
                    }
                }
            });
            let shaper_rev = scope.spawn(|| {
                barrier.wait();
                for _ in 0..rounds {
                    for (ix, &text) in corpus.iter().enumerate().rev() {
                        let runs = [FontRun {
                            font_id: segoe,
                            len: text.len(),
                        }];
                        let layout = system.layout_line(text, font_size, &runs);
                        assert_layouts_match(
                            "concurrent_rev",
                            &system,
                            &layout,
                            &system,
                            &serial_layouts[ix],
                            true,
                        );
                    }
                }
            });
            let rasterizer = scope.spawn(|| {
                barrier.wait();
                for _ in 0..rounds {
                    for (params, (expected_bounds, expected_bitmap)) in
                        glyph_samples.iter().zip(serial_rasters.iter())
                    {
                        let bounds = system
                            .glyph_raster_bounds(params)
                            .expect("concurrent glyph_raster_bounds");
                        assert_eq!(bounds, *expected_bounds, "raster bounds mismatch");
                        if let Some(expected_bitmap) = expected_bitmap {
                            let bitmap = system
                                .rasterize_glyph(params, bounds)
                                .expect("concurrent rasterize_glyph");
                            assert_eq!(bitmap, *expected_bitmap, "raster bitmap mismatch");
                        }
                    }
                }
            });
            shaper_fwd.join().expect("shaper_fwd panicked");
            shaper_rev.join().expect("shaper_rev panicked");
            rasterizer.join().expect("rasterizer panicked");
        });

        let (_, created_after, hits_after) = cache_stats(&system);
        assert_eq!(
            created_after, created_before,
            "concurrent shaping must not recreate cached formats"
        );
        assert_eq!(
            hits_after - hits_before,
            2 * rounds * corpus.len(),
            "expected every concurrent layout_line call to hit the read path"
        );
        Ok(())
    }
}
