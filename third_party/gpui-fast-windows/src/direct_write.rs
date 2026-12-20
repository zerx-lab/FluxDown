// Modified by Longbridge for gpui-fast.
use std::{
    borrow::Cow,
    ffi::{c_uint, c_void},
    mem::ManuallyDrop,
    sync::{Arc, OnceLock},
};

use anyhow::{Context, Result};
use gpui_util::{ResultExt, collections::FxHashMap, maybe};
use parking_lot::{RwLock, RwLockUpgradableReadGuard};
use smallvec::SmallVec;
use windows::{
    Win32::{
        Foundation::*,
        Globalization::GetUserDefaultLocaleName,
        Graphics::{DirectWrite::*, Gdi::LOGFONTW},
        System::SystemServices::LOCALE_NAME_MAX_LENGTH,
        UI::WindowsAndMessaging::*,
    },
    core::*,
};
use windows_numerics::Vector2;

use gpui::*;

pub(crate) struct FontRenderingParams {
    gamma_ratios: [f32; 4],
    grayscale_enhanced_contrast: f32,
    #[cfg(feature = "d3d11")]
    subpixel_enhanced_contrast: f32,
    #[cfg(feature = "d3d11")]
    is_bgr: bool,
}

#[cfg(feature = "d3d11")]
impl From<&FontRenderingParams> for gpui_renderer_d3d11::FontRenderingParams {
    fn from(params: &FontRenderingParams) -> Self {
        let FontRenderingParams {
            gamma_ratios,
            grayscale_enhanced_contrast,
            subpixel_enhanced_contrast,
            is_bgr,
        } = *params;
        Self {
            gamma_ratios,
            grayscale_enhanced_contrast,
            subpixel_enhanced_contrast,
            is_bgr,
        }
    }
}

/// Returns the process-wide snapshot of DirectWrite's default rendering parameters.
pub(crate) fn system_font_rendering_params() -> &'static FontRenderingParams {
    static PARAMS: OnceLock<FontRenderingParams> = OnceLock::new();
    PARAMS.get_or_init(|| unsafe {
        let factory: IDWriteFactory5 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap();
        let params: IDWriteRenderingParams1 =
            factory.CreateRenderingParams().unwrap().cast().unwrap();
        FontRenderingParams {
            gamma_ratios: gpui::get_gamma_correction_ratios(params.GetGamma()),
            grayscale_enhanced_contrast: params.GetGrayscaleEnhancedContrast(),
            #[cfg(feature = "d3d11")]
            subpixel_enhanced_contrast: params.GetEnhancedContrast(),
            #[cfg(feature = "d3d11")]
            is_bgr: params.GetPixelGeometry() == DWRITE_PIXEL_GEOMETRY_BGR,
        }
    })
}

#[derive(Debug)]
pub(crate) struct FontInfo {
    pub(crate) font_family_h: HSTRING,
    pub(crate) font_face: IDWriteFontFace3,
    pub(crate) face_info: FontFaceInfo,
    pub(crate) features: IDWriteTypography,
    pub(crate) fallbacks: Option<IDWriteFontFallback>,
    pub(crate) font_collection: IDWriteFontCollection1,
}

pub(crate) struct DirectWriteTextSystem {
    components: DirectWriteComponents,
    state: RwLock<DirectWriteState>,
}

pub(crate) struct DirectWriteComponents {
    locale: HSTRING,
    pub(crate) factory: IDWriteFactory5,
    in_memory_loader: IDWriteInMemoryFontFileLoader,
    builder: IDWriteFontSetBuilder1,
    text_renderer: TextRendererWrapper,
    pub(crate) system_ui_font_name: SharedString,
    system_subpixel_rendering: bool,
}

impl Drop for DirectWriteComponents {
    fn drop(&mut self) {
        unsafe {
            let _ = self
                .factory
                .UnregisterFontFileLoader(&self.in_memory_loader);
        }
    }
}

pub(crate) struct DirectWriteState {
    pub(crate) system_font_collection: IDWriteFontCollection1,
    pub(crate) custom_font_collection: IDWriteFontCollection1,
    fonts: Vec<FontInfo>,
    font_to_font_id: FxHashMap<Font, FontId>,
    font_info_cache: FxHashMap<usize, FontId>,
    tab_intervals: FxHashMap<(FontId, Pixels), Pixels>,
    layout_line_scratch: Vec<u16>,
    glyph_utf16_starts_scratch: Vec<usize>,
    run_order_scratch: Vec<(f32, usize)>,
    index_converter: StringIndexConverter,
    missing_glyph_sink: Option<Arc<dyn MissingGlyphSink>>,
}

impl DirectWriteTextSystem {
    pub(crate) fn new() -> Result<Self> {
        let factory: IDWriteFactory5 = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        // The `IDWriteInMemoryFontFileLoader` here is supported starting from
        // Windows 10 Creators Update, which consequently requires the entire
        // `DirectWriteTextSystem` to run on `win10 1703`+.
        let in_memory_loader = unsafe { factory.CreateInMemoryFontFileLoader()? };
        unsafe { factory.RegisterFontFileLoader(&in_memory_loader)? };
        let builder = unsafe { factory.CreateFontSetBuilder()? };
        let mut locale = [0u16; LOCALE_NAME_MAX_LENGTH as usize];
        unsafe { GetUserDefaultLocaleName(&mut locale) };
        let locale = HSTRING::from_wide(&locale);
        let text_renderer = TextRendererWrapper::new(locale.clone());

        let system_subpixel_rendering = get_system_subpixel_rendering();
        let system_ui_font_name = get_system_ui_font_name();
        let components = DirectWriteComponents {
            locale,
            factory,
            in_memory_loader,
            builder,
            text_renderer,
            system_ui_font_name,
            system_subpixel_rendering,
        };

        let system_font_collection = unsafe {
            let mut result = None;
            components
                .factory
                .GetSystemFontCollection(false, &mut result, false)?;
            result.context("Failed to get system font collection")?
        };
        let custom_font_set = unsafe { components.builder.CreateFontSet()? };
        let custom_font_collection = unsafe {
            components
                .factory
                .CreateFontCollectionFromFontSet(&custom_font_set)?
        };

        Ok(Self {
            components,
            state: RwLock::new(DirectWriteState {
                system_font_collection,
                custom_font_collection,
                fonts: Vec::new(),
                font_to_font_id: FxHashMap::default(),
                font_info_cache: FxHashMap::default(),
                tab_intervals: FxHashMap::default(),
                layout_line_scratch: Vec::new(),
                glyph_utf16_starts_scratch: Vec::new(),
                run_order_scratch: Vec::new(),
                index_converter: StringIndexConverter::default(),
                missing_glyph_sink: None,
            }),
        })
    }
}

impl PlatformTextSystem for DirectWriteTextSystem {
    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        self.state.write().add_fonts(&self.components, fonts)
    }

    fn all_font_names(&self) -> Vec<String> {
        self.state.read().all_font_names(&self.components)
    }

    fn font_id(&self, font: &Font) -> Result<FontId> {
        let lock = self.state.upgradable_read();
        if let Some(font_id) = lock.font_to_font_id.get(font) {
            Ok(*font_id)
        } else {
            RwLockUpgradableReadGuard::upgrade(lock)
                .select_and_cache_font(&self.components, font)
                .with_context(|| format!("Failed to select font: {:?}", font))
        }
    }

    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        self.state.read().font_metrics(font_id)
    }

    fn typographic_bounds(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Bounds<f32>> {
        self.state.read().get_typographic_bounds(font_id, glyph_id)
    }

    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> anyhow::Result<Size<f32>> {
        self.state.read().get_advance(font_id, glyph_id)
    }

    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        self.state.read().glyph_for_char(font_id, ch)
    }

    fn glyph_raster_bounds(
        &self,
        params: &RenderGlyphParams,
    ) -> anyhow::Result<Bounds<DevicePixels>> {
        self.state.read().raster_bounds(&self.components, params)
    }

    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        raster_bounds: Bounds<DevicePixels>,
    ) -> anyhow::Result<(Size<DevicePixels>, Vec<u8>)> {
        self.state
            .read()
            .rasterize_glyph(&self.components, params, raster_bounds)
    }

    fn set_missing_glyph_sink(&self, sink: Option<Arc<dyn MissingGlyphSink>>) {
        self.state.write().missing_glyph_sink = sink;
    }

    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        let mut state = self.state.write();
        let layout = state
            .layout_line(&self.components, text, font_size, runs)
            .log_err()
            .unwrap_or(LineLayout {
                font_size,
                ..Default::default()
            });
        state.report_missing_glyphs(text, runs, &layout);
        layout
    }

    fn recommended_rendering_mode(
        &self,
        _font_id: FontId,
        _font_size: Pixels,
    ) -> TextRenderingMode {
        if self.components.system_subpixel_rendering {
            TextRenderingMode::Subpixel
        } else {
            TextRenderingMode::Grayscale
        }
    }
}

impl DirectWriteState {
    /// Reports the graphemes of `layout` that fell back to the `.notdef` glyph, which DirectWrite
    /// shapes once no font in the fallback chain covers a character.
    fn report_missing_glyphs(&self, text: &str, font_runs: &[FontRun], layout: &LineLayout) {
        let Some(sink) = &self.missing_glyph_sink else {
            return;
        };
        let missing_text_indices = layout
            .runs
            .iter()
            .flat_map(|run| run.glyphs.iter())
            .filter(|glyph| glyph.id == GlyphId(0))
            .map(|glyph| glyph.index);
        let missing_glyphs =
            MissingGlyph::for_text_indices(text, font_runs, missing_text_indices, |font_id| {
                self.fallback_font_class(font_id)
            });
        if !missing_glyphs.is_empty() {
            sink.report(missing_glyphs);
        }
    }

    fn fallback_font_class(&self, font_id: FontId) -> FallbackFontClass {
        self.fonts[font_id.0].face_info.fallback_class()
    }

    fn select_and_cache_font(
        &mut self,
        components: &DirectWriteComponents,
        font: &Font,
    ) -> Option<FontId> {
        let select_font = |this: &mut DirectWriteState, font: &Font| -> Option<FontId> {
            let info = [&this.custom_font_collection, &this.system_font_collection]
                .into_iter()
                .find_map(|font_collection| {
                    DirectWriteState::make_font_from_font_collection(
                        font,
                        font_collection,
                        &components.factory,
                        &this.system_font_collection,
                        &this.custom_font_collection,
                        &components.system_ui_font_name,
                    )
                })
                .or_else(|| crate::fast::font_fallback::font_info(this, components, font))?;

            let font_id = FontId(this.fonts.len());
            let font_face_key = info.font_face.cast::<IUnknown>().unwrap().as_raw().addr();
            this.fonts.push(info);
            this.font_info_cache.insert(font_face_key, font_id);
            Some(font_id)
        };

        let mut font_id = select_font(self, font);
        if font_id.is_none() {
            // Reselect from the current system collection, which picks up fonts
            // installed since it was fetched. Don't force a check for updates
            // (`checkForUpdates`): that blocks the UI thread for milliseconds on
            // every missing font, while the font cache service reports
            // installations without it.
            let mut collection = None;
            // SAFETY: `collection` is a valid out pointer for the duration of the call.
            let font_collection_updated = unsafe {
                components
                    .factory
                    .GetSystemFontCollection(false, &mut collection, false)
            }
            .log_err()
            .is_some();
            if font_collection_updated && let Some(collection) = collection {
                self.system_font_collection = collection;
            }
            font_id = select_font(self, font);
        };
        let font_id = font_id?;
        self.font_to_font_id.insert(font.clone(), font_id);
        Some(font_id)
    }

    fn add_fonts(
        &mut self,
        components: &DirectWriteComponents,
        fonts: Vec<Cow<'static, [u8]>>,
    ) -> Result<()> {
        for font_data in fonts {
            match font_data {
                Cow::Borrowed(data) => unsafe {
                    let font_file = components
                        .in_memory_loader
                        .CreateInMemoryFontFileReference(
                            &components.factory,
                            data.as_ptr().cast(),
                            data.len() as _,
                            None,
                        )?;
                    components.builder.AddFontFile(&font_file)?;
                },
                Cow::Owned(data) => unsafe {
                    let font_file = components
                        .in_memory_loader
                        .CreateInMemoryFontFileReference(
                            &components.factory,
                            data.as_ptr().cast(),
                            data.len() as _,
                            None,
                        )?;
                    components.builder.AddFontFile(&font_file)?;
                },
            }
        }
        let set = unsafe { components.builder.CreateFontSet()? };
        let collection = unsafe { components.factory.CreateFontCollectionFromFontSet(&set)? };
        self.custom_font_collection = collection;

        Ok(())
    }

    /// Builds the fallback for a font's fallback families, each looked up
    /// among the fonts added with `add_fonts` first, then the system's.
    pub(crate) fn generate_font_fallbacks(
        fallbacks: &FontFallbacks,
        factory: &IDWriteFactory5,
        system_font_collection: &IDWriteFontCollection1,
        custom_font_collection: &IDWriteFontCollection1,
    ) -> Result<Option<IDWriteFontFallback>> {
        let fallback_list = fallbacks.fallback_list();
        if fallback_list.is_empty() {
            return Ok(None);
        }
        unsafe {
            let builder = factory.CreateFontFallbackBuilder()?;
            let font_sets = [
                (custom_font_collection, custom_font_collection.GetFontSet()?),
                (system_font_collection, system_font_collection.GetFontSet()?),
            ];
            let mut unicode_ranges = Vec::new();
            for family_name in fallback_list {
                let family_name = HSTRING::from(family_name);
                let Some((collection, fonts)) =
                    font_sets.iter().find_map(|(collection, font_set)| {
                        let fonts = font_set
                            .GetMatchingFonts(
                                &family_name,
                                DWRITE_FONT_WEIGHT_NORMAL,
                                DWRITE_FONT_STRETCH_NORMAL,
                                DWRITE_FONT_STYLE_NORMAL,
                            )
                            .log_err()?;
                        (fonts.GetFontCount() > 0).then_some((*collection, fonts))
                    })
                else {
                    continue;
                };
                // DirectWrite picks the face for a run's weight and style among
                // the family's fonts, so map every character any face covers.
                unicode_ranges.clear();
                for index in 0..fonts.GetFontCount() {
                    let Some(font) = fonts
                        .GetFontFaceReference(index)
                        .and_then(|font_face| font_face.CreateFontFace())
                        .log_err()
                    else {
                        continue;
                    };
                    let mut count = 0;
                    font.GetUnicodeRanges(None, &mut count).ok();
                    let start = unicode_ranges.len();
                    unicode_ranges.resize_with(start + count as usize, Default::default);
                    if font
                        .GetUnicodeRanges(Some(&mut unicode_ranges[start..]), &mut count)
                        .log_err()
                        .is_none()
                    {
                        unicode_ranges.truncate(start);
                    }
                }
                merge_unicode_ranges(&mut unicode_ranges);
                if unicode_ranges.is_empty() {
                    continue;
                }
                // Without a collection, DirectWrite looks the family up
                // among the system's fonts only.
                let collection: IDWriteFontCollection = collection.cast()?;
                builder.AddMapping(
                    &unicode_ranges,
                    &[family_name.as_ptr()],
                    &collection,
                    None,
                    None,
                    1.0,
                )?;
            }
            let system_fallbacks = factory.GetSystemFontFallback()?;
            builder.AddMappings(&system_fallbacks)?;
            Ok(Some(builder.CreateFontFallback()?))
        }
    }

    fn generate_font_features(
        factory: &IDWriteFactory5,
        font_features: &FontFeatures,
    ) -> Result<IDWriteTypography> {
        let direct_write_features = unsafe { factory.CreateTypography()? };
        apply_font_features(&direct_write_features, font_features)?;
        Ok(direct_write_features)
    }

    fn make_font_from_font_collection(
        &Font {
            ref family,
            ref features,
            ref fallbacks,
            weight,
            style,
        }: &Font,
        collection: &IDWriteFontCollection1,
        factory: &IDWriteFactory5,
        system_font_collection: &IDWriteFontCollection1,
        custom_font_collection: &IDWriteFontCollection1,
        system_ui_font_name: &SharedString,
    ) -> Option<FontInfo> {
        let family = gpui::font_name_with_fallbacks_shared(family, system_ui_font_name);
        let fontset = unsafe { collection.GetFontSet().log_err()? };
        let font_family_h = HSTRING::from(family.as_str());
        let matching_fonts = |family: &HSTRING| unsafe {
            fontset
                .GetMatchingFonts(
                    family,
                    font_weight_to_dwrite(weight),
                    DWRITE_FONT_STRETCH_NORMAL,
                    font_style_to_dwrite(style),
                )
                .log_err()
        };
        let mut font = matching_fonts(&font_family_h)?;
        let mut font_family_h = font_family_h;
        if unsafe { font.GetFontCount() } == 0
            && let Some(wws_family) = wws_family_for_typographic_family(&fontset, &font_family_h)
        {
            font = matching_fonts(&wws_family)?;
            font_family_h = wws_family;
        }
        let total_number = unsafe { font.GetFontCount() };
        for index in 0..total_number {
            let res = maybe!({
                let font_face_ref = unsafe { font.GetFontFaceReference(index).log_err()? };
                let font_face = unsafe { font_face_ref.CreateFontFace().log_err()? };
                let font_face =
                    crate::fast::synthetic_italic::face(&font_face_ref, font_face, style);
                let direct_write_features =
                    Self::generate_font_features(factory, features).log_err()?;
                let fallbacks = fallbacks.as_ref().and_then(|fallbacks| {
                    Self::generate_font_fallbacks(
                        fallbacks,
                        factory,
                        system_font_collection,
                        custom_font_collection,
                    )
                    .log_err()
                    .flatten()
                });
                let font_info = FontInfo {
                    font_family_h: font_family_h.clone(),
                    face_info: font_face_info(&font_face),
                    font_face,
                    features: direct_write_features,
                    fallbacks,
                    font_collection: collection.clone(),
                };
                Some(font_info)
            });
            if res.is_some() {
                return res;
            }
        }
        None
    }

    fn layout_line(
        &mut self,
        components: &DirectWriteComponents,
        text: &str,
        font_size: Pixels,
        font_runs: &[FontRun],
    ) -> Result<LineLayout> {
        let tab_interval = if let Some(first_run) = font_runs.first() {
            let key = (first_run.font_id, font_size);
            let interval = match self.tab_intervals.get(&key).copied() {
                Some(interval) => interval,
                None => {
                    let space = self
                        .glyph_for_char(first_run.font_id, ' ')
                        .context("failed to find the initial font's space glyph")?;
                    let advance = self.get_advance(first_run.font_id, space)?.width;
                    let units_per_em = self.font_metrics(first_run.font_id).units_per_em;
                    let interval = font_size * (4.0 * advance / units_per_em as f32);
                    self.tab_intervals.insert(key, interval);
                    interval
                }
            };
            Some(interval)
        } else {
            None
        };
        if !text.contains(is_line_separator) {
            return self.layout_line_without_separators(
                components,
                text,
                font_size,
                font_runs,
                tab_interval,
            );
        }

        // DirectWrite honors mandatory breaks even without wrapping. Keep each
        // separator at a segment's end so no subsequent text moves to a new baseline.
        let mut layout = LineLayout {
            font_size,
            len: text.len(),
            ..Default::default()
        };
        let mut remaining_runs = font_runs;
        let mut run_offset = 0;
        let mut text_offset = 0;
        let mut segment_runs = SmallVec::<[FontRun; 4]>::new();
        for segment in text.split_inclusive(is_line_separator) {
            segment_runs.clear();
            let mut remaining_bytes = segment.len();
            while remaining_bytes > 0 {
                let Some(run) = remaining_runs.first() else {
                    break;
                };
                let len = remaining_bytes.min(run.len - run_offset);
                if len > 0 {
                    segment_runs.push(FontRun {
                        len,
                        font_id: run.font_id,
                    });
                }
                remaining_bytes -= len;
                run_offset += len;
                if run_offset == run.len {
                    remaining_runs = &remaining_runs[1..];
                    run_offset = 0;
                }
            }

            let segment_layout = self.layout_line_without_separators(
                components,
                segment,
                font_size,
                &segment_runs,
                tab_interval,
            )?;
            for mut run in segment_layout.runs {
                run.glyphs.translate(text_offset, layout.width);
                if let Some(last) = layout.runs.last_mut()
                    && last.font_id == run.font_id
                {
                    last.glyphs.append(&mut run.glyphs);
                } else {
                    layout.runs.push(run);
                }
            }
            layout.width += segment_layout.width;
            layout.ascent = layout.ascent.max(segment_layout.ascent);
            layout.descent = layout.descent.max(segment_layout.descent);
            text_offset += segment.len();
        }
        Ok(layout)
    }

    fn layout_line_without_separators(
        &mut self,
        components: &DirectWriteComponents,
        text: &str,
        font_size: Pixels,
        font_runs: &[FontRun],
        tab_interval: Option<Pixels>,
    ) -> Result<LineLayout> {
        if font_runs.is_empty() {
            return Ok(LineLayout {
                font_size,
                ..Default::default()
            });
        }
        // A paragraph's base direction is that of its first strong character (UAX #9, rules P2
        // and P3). Callers pass one paragraph at a time.
        let right_to_left = unicode_bidi::get_base_direction(text) == unicode_bidi::Direction::Rtl;
        unsafe {
            self.layout_line_scratch.clear();
            self.layout_line_scratch.extend(text.encode_utf16());
            let text_wide = &*self.layout_line_scratch;

            let mut utf8_offset = 0usize;
            let mut utf16_offset = 0u32;
            let text_layout = {
                let first_run = &font_runs[0];
                let font_info = &self.fonts[first_run.font_id.0];
                let collection = &font_info.font_collection;
                let format: IDWriteTextFormat1 = components
                    .factory
                    .CreateTextFormat(
                        &font_info.font_family_h,
                        collection,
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
                // DirectWrite lays every paragraph out left to right unless told otherwise.
                if right_to_left {
                    format.SetReadingDirection(DWRITE_READING_DIRECTION_RIGHT_TO_LEFT)?;
                    format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                }

                // A right-to-left paragraph starts at the layout's right edge, so an infinite
                // width would put it at infinity. It doesn't wrap, so start with no width and set
                // the text's width once its fonts are set.
                let max_width = if right_to_left { 0.0 } else { f32::INFINITY };
                let layout = components.factory.CreateTextLayout(
                    text_wide,
                    &format,
                    max_width,
                    f32::INFINITY,
                )?;
                let current_text = &text[utf8_offset..(utf8_offset + first_run.len)];
                utf8_offset += first_run.len;
                let current_text_utf16_length = current_text.encode_utf16().count() as u32;
                let text_range = DWRITE_TEXT_RANGE {
                    startPosition: utf16_offset,
                    length: current_text_utf16_length,
                };
                layout.SetTypography(&font_info.features, text_range)?;
                utf16_offset += current_text_utf16_length;

                layout
            };

            // Take the line's ascent and descent from the requested fonts only. DirectWrite's line
            // metrics also cover fallback fonts, so typing a character drawn with a taller
            // fallback font would move the whole line's baseline. DirectWrite puts a font's line
            // gap above the baseline, so the ascent includes it here too.
            let (ascent, descent) =
                font_runs
                    .iter()
                    .fold((Pixels::ZERO, Pixels::ZERO), |(ascent, descent), run| {
                        let metrics = self.font_metrics(run.font_id);
                        let scale = font_size / metrics.units_per_em as f32;
                        (
                            ascent.max(scale * (metrics.ascent + metrics.line_gap)),
                            descent.max(scale * -metrics.descent),
                        )
                    });
            let mut break_ligatures = true;
            for run in &font_runs[1..] {
                if run.len == 0 {
                    continue;
                }
                let font_info = &self.fonts[run.font_id.0];
                let current_text = &text[utf8_offset..(utf8_offset + run.len)];
                utf8_offset += run.len;
                let current_text_utf16_length = current_text.encode_utf16().count() as u32;

                let collection = &font_info.font_collection;
                let text_range = DWRITE_TEXT_RANGE {
                    startPosition: utf16_offset,
                    length: current_text_utf16_length,
                };
                utf16_offset += current_text_utf16_length;
                text_layout.SetFontCollection(collection, text_range)?;
                text_layout.SetFontFamilyName(&font_info.font_family_h, text_range)?;
                let font_size = if break_ligatures {
                    font_size.as_f32().next_up()
                } else {
                    font_size.as_f32()
                };
                text_layout.SetFontSize(font_size, text_range)?;
                text_layout.SetFontStyle(font_info.font_face.GetStyle(), text_range)?;
                text_layout.SetFontWeight(font_info.font_face.GetWeight(), text_range)?;
                text_layout.SetTypography(&font_info.features, text_range)?;

                break_ligatures = !break_ligatures;
            }

            if right_to_left {
                let mut metrics = DWRITE_TEXT_METRICS::default();
                text_layout.GetMetrics(&mut metrics)?;
                text_layout.SetMaxWidth(metrics.widthIncludingTrailingWhitespace)?;
            }

            self.index_converter.reset(text);
            self.run_order_scratch.clear();
            let mut renderer_context = RendererContext {
                text_system: self,
                components,
                runs: Vec::new(),
                runs_in_visual_order: true,
                layout: &text_layout,
                width: 0.0,
            };
            text_layout.Draw(
                Some((&raw mut renderer_context).cast::<c_void>().cast_const()),
                &components.text_renderer.0,
                0.0,
                0.0,
            )?;
            let width = px(renderer_context.width);
            let runs = renderer_context.finish_runs();

            Ok(LineLayout {
                font_size,
                width,
                ascent,
                descent,
                runs,
                len: text.len(),
            })
        }
    }

    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        unsafe {
            let font_info = &self.fonts[font_id.0];
            let mut metrics = std::mem::zeroed();
            font_info.font_face.GetMetrics(&mut metrics);

            FontMetrics {
                units_per_em: metrics.Base.designUnitsPerEm as _,
                ascent: metrics.Base.ascent as _,
                descent: -(metrics.Base.descent as f32),
                line_gap: metrics.Base.lineGap as _,
                underline_position: metrics.Base.underlinePosition as _,
                underline_thickness: metrics.Base.underlineThickness as _,
                cap_height: metrics.Base.capHeight as _,
                x_height: metrics.Base.xHeight as _,
                bounding_box: Bounds {
                    origin: Point {
                        x: metrics.glyphBoxLeft as _,
                        y: metrics.glyphBoxBottom as _,
                    },
                    size: Size {
                        width: (metrics.glyphBoxRight - metrics.glyphBoxLeft) as _,
                        height: (metrics.glyphBoxTop - metrics.glyphBoxBottom) as _,
                    },
                },
            }
        }
    }

    fn with_glyph_run<R>(
        &self,
        params: &RenderGlyphParams,
        f: impl FnOnce(&DWRITE_GLYPH_RUN, Vector2) -> R,
    ) -> R {
        let font = &self.fonts[params.font_id.0];
        let glyph_id = [params.glyph_id.0 as u16];
        let advance = [0.0];
        let offset = [DWRITE_GLYPH_OFFSET::default()];
        let glyph_run = DWRITE_GLYPH_RUN {
            fontFace: ManuallyDrop::new(Some(unsafe { std::ptr::read(&***font.font_face) })),
            fontEmSize: params.font_size.as_f32() * params.scale_factor,
            glyphCount: 1,
            glyphIndices: glyph_id.as_ptr(),
            glyphAdvances: advance.as_ptr(),
            glyphOffsets: offset.as_ptr(),
            isSideways: BOOL(0),
            bidiLevel: 0,
        };
        let baseline_origin = Vector2::new(
            params.subpixel_variant.x as f32 / SUBPIXEL_VARIANTS_X as f32,
            params.subpixel_variant.y as f32 / gpui::SUBPIXEL_VARIANTS_Y as f32,
        );
        f(&glyph_run, baseline_origin)
    }

    fn rendering_mode(
        &self,
        params: &RenderGlyphParams,
    ) -> Result<(DWRITE_RENDERING_MODE1, DWRITE_GRID_FIT_MODE)> {
        let font = &self.fonts[params.font_id.0];
        let mut rendering_mode = DWRITE_RENDERING_MODE1::default();
        let mut grid_fit_mode = DWRITE_GRID_FIT_MODE::default();
        unsafe {
            font.font_face.GetRecommendedRenderingMode(
                params.font_size.as_f32() * params.scale_factor,
                96.0,
                96.0,
                None,
                false,
                DWRITE_OUTLINE_THRESHOLD_ANTIALIASED,
                DWRITE_MEASURING_MODE_NATURAL,
                None,
                &mut rendering_mode,
                &mut grid_fit_mode,
            )?;
        }
        // We rasterize into bitmaps, which outline rendering can't produce.
        let rendering_mode = match rendering_mode {
            DWRITE_RENDERING_MODE1_OUTLINE => DWRITE_RENDERING_MODE1_NATURAL_SYMMETRIC,
            mode => mode,
        };
        Ok((rendering_mode, grid_fit_mode))
    }

    fn glyph_analysis(
        &self,
        components: &DirectWriteComponents,
        params: &RenderGlyphParams,
    ) -> Result<IDWriteGlyphRunAnalysis> {
        let (rendering_mode, grid_fit_mode) = self.rendering_mode(params)?;
        let antialias_mode = if params.subpixel_rendering {
            DWRITE_TEXT_ANTIALIAS_MODE_CLEARTYPE
        } else {
            DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE
        };
        self.with_glyph_run(params, |glyph_run, origin| unsafe {
            Ok(components.factory.CreateGlyphRunAnalysis(
                glyph_run,
                None,
                rendering_mode,
                DWRITE_MEASURING_MODE_NATURAL,
                grid_fit_mode,
                antialias_mode,
                origin.X,
                origin.Y,
            )?)
        })
    }

    fn color_layers(
        &self,
        components: &DirectWriteComponents,
        params: &RenderGlyphParams,
    ) -> Result<Vec<ColorLayer>> {
        let (rendering_mode, grid_fit_mode) = self.rendering_mode(params)?;
        self.with_glyph_run(params, |glyph_run, origin| {
            // todo: support formats other than COLR
            let color_runs = match unsafe {
                components.factory.TranslateColorGlyphRun(
                    origin,
                    glyph_run,
                    None,
                    DWRITE_GLYPH_IMAGE_FORMATS_COLR,
                    DWRITE_MEASURING_MODE_NATURAL,
                    None,
                    0,
                )
            } {
                Ok(color_runs) => color_runs,
                Err(error) if error.code() == DWRITE_E_NOCOLOR => return Ok(Vec::new()),
                Err(error) => return Err(error.into()),
            };
            let mut layers = Vec::new();
            while unsafe { color_runs.MoveNext() }?.as_bool() {
                let color_run = unsafe { &*color_runs.GetCurrentRun()? };
                let image_format =
                    color_run.glyphImageFormat & !DWRITE_GLYPH_IMAGE_FORMATS_TRUETYPE;
                if image_format != DWRITE_GLYPH_IMAGE_FORMATS_COLR {
                    continue;
                }
                let analysis = unsafe {
                    components.factory.CreateGlyphRunAnalysis(
                        &color_run.Base.glyphRun,
                        None,
                        rendering_mode,
                        DWRITE_MEASURING_MODE_NATURAL,
                        grid_fit_mode,
                        DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE,
                        color_run.Base.baselineOriginX,
                        color_run.Base.baselineOriginY,
                    )?
                };
                let color = color_run.Base.runColor;
                layers.push(ColorLayer {
                    color: Rgba {
                        r: color.r,
                        g: color.g,
                        b: color.b,
                        a: color.a,
                    },
                    analysis,
                });
            }
            Ok(layers)
        })
    }

    fn raster_bounds(
        &self,
        components: &DirectWriteComponents,
        params: &RenderGlyphParams,
    ) -> Result<Bounds<DevicePixels>> {
        let color_layers = if params.is_emoji {
            self.color_layers(components, params)
                .context("Failed to measure color glyph layers")
                .log_err()
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let analyses: SmallVec<[IDWriteGlyphRunAnalysis; 1]> = if color_layers.is_empty() {
            smallvec::smallvec![self.glyph_analysis(components, params)?]
        } else {
            color_layers
                .into_iter()
                .map(|layer| layer.analysis)
                .collect()
        };
        let texture_type = if params.subpixel_rendering {
            DWRITE_TEXTURE_CLEARTYPE_3x1
        } else {
            DWRITE_TEXTURE_ALIASED_1x1
        };

        let mut union: Option<Bounds<DevicePixels>> = None;
        for analysis in analyses {
            let rect = unsafe { analysis.GetAlphaTextureBounds(texture_type)? };
            let bounds = Bounds::from_corners(
                point(rect.left.into(), rect.top.into()),
                point(rect.right.into(), rect.bottom.into()),
            );
            if !bounds.is_empty() {
                union = Some(union.map_or(bounds, |union| union.union(&bounds)));
            }
        }
        Ok(union.unwrap_or_default())
    }

    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        let font_info = &self.fonts[font_id.0];
        let codepoints = ch as u32;
        let mut glyph_indices = 0u16;
        unsafe {
            font_info
                .font_face
                .GetGlyphIndices(&raw const codepoints, 1, &raw mut glyph_indices)
                .log_err()
        }
        .map(|_| GlyphId(glyph_indices as u32))
    }

    fn rasterize_glyph(
        &self,
        components: &DirectWriteComponents,
        params: &RenderGlyphParams,
        glyph_bounds: Bounds<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
        if glyph_bounds.size.width.0 == 0 || glyph_bounds.size.height.0 == 0 {
            anyhow::bail!("glyph bounds are empty");
        }

        let bitmap_data = if params.is_emoji {
            if let Ok(color) = self.rasterize_color(components, params, glyph_bounds) {
                color
            } else {
                let monochrome = self.rasterize_monochrome(components, params, glyph_bounds)?;
                monochrome
                    .into_iter()
                    .flat_map(|pixel| [0, 0, 0, pixel])
                    .collect::<Vec<_>>()
            }
        } else {
            self.rasterize_monochrome(components, params, glyph_bounds)?
        };

        Ok((glyph_bounds.size, bitmap_data))
    }

    fn rasterize_monochrome(
        &self,
        components: &DirectWriteComponents,
        params: &RenderGlyphParams,
        glyph_bounds: Bounds<DevicePixels>,
    ) -> Result<Vec<u8>> {
        let glyph_analysis = self.glyph_analysis(components, params)?;
        if !params.subpixel_rendering {
            let mut bitmap_data =
                vec![0u8; glyph_bounds.size.width.0 as usize * glyph_bounds.size.height.0 as usize];
            unsafe {
                glyph_analysis.CreateAlphaTexture(
                    DWRITE_TEXTURE_ALIASED_1x1,
                    &RECT {
                        left: glyph_bounds.origin.x.0,
                        top: glyph_bounds.origin.y.0,
                        right: glyph_bounds.size.width.0 + glyph_bounds.origin.x.0,
                        bottom: glyph_bounds.size.height.0 + glyph_bounds.origin.y.0,
                    },
                    &mut bitmap_data,
                )?;
            }

            return Ok(bitmap_data);
        }

        let width = glyph_bounds.size.width.0 as usize;
        let height = glyph_bounds.size.height.0 as usize;
        let pixel_count = width * height;

        let mut bitmap_data = vec![0u8; pixel_count * 4];

        unsafe {
            glyph_analysis.CreateAlphaTexture(
                DWRITE_TEXTURE_CLEARTYPE_3x1,
                &RECT {
                    left: glyph_bounds.origin.x.0,
                    top: glyph_bounds.origin.y.0,
                    right: glyph_bounds.size.width.0 + glyph_bounds.origin.x.0,
                    bottom: glyph_bounds.size.height.0 + glyph_bounds.origin.y.0,
                },
                &mut bitmap_data[..pixel_count * 3],
            )?;
        }

        // The output buffer expects RGBA data, so pad the alpha channel with zeros.
        for pixel_ix in (0..pixel_count).rev() {
            let src = pixel_ix * 3;
            let dst = pixel_ix * 4;
            (
                bitmap_data[dst],
                bitmap_data[dst + 1],
                bitmap_data[dst + 2],
                bitmap_data[dst + 3],
            ) = (
                bitmap_data[src],
                bitmap_data[src + 1],
                bitmap_data[src + 2],
                0,
            );
        }

        Ok(bitmap_data)
    }

    fn rasterize_color(
        &self,
        components: &DirectWriteComponents,
        params: &RenderGlyphParams,
        glyph_bounds: Bounds<DevicePixels>,
    ) -> Result<Vec<u8>> {
        let layers = self.color_layers(components, params)?;
        anyhow::ensure!(!layers.is_empty(), "the glyph has no color layers");
        let mut bitmap = ColorGlyphBitmap::new(glyph_bounds.size);
        let rendering_params = system_font_rendering_params();
        let mut coverage = Vec::new();
        for layer in layers {
            let layer_bounds = unsafe {
                layer
                    .analysis
                    .GetAlphaTextureBounds(DWRITE_TEXTURE_ALIASED_1x1)?
            };
            let layer_size = size(
                layer_bounds.right - layer_bounds.left,
                layer_bounds.bottom - layer_bounds.top,
            );
            if layer_size.width <= 0 || layer_size.height <= 0 {
                continue;
            }
            coverage.clear();
            coverage.resize((layer_size.width * layer_size.height) as usize, 0);
            unsafe {
                layer.analysis.CreateAlphaTexture(
                    DWRITE_TEXTURE_ALIASED_1x1,
                    &layer_bounds,
                    &mut coverage,
                )?
            };
            bitmap.composite(
                layer.color,
                bounds(
                    point(
                        layer_bounds.left - glyph_bounds.origin.x.0,
                        layer_bounds.top - glyph_bounds.origin.y.0,
                    ),
                    layer_size,
                ),
                &coverage,
                rendering_params,
            );
        }
        Ok(bitmap.into_straight_bgra())
    }

    fn get_typographic_bounds(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Bounds<f32>> {
        unsafe {
            let font = &self.fonts[font_id.0].font_face;
            let glyph_indices = [glyph_id.0 as u16];
            let mut metrics = [DWRITE_GLYPH_METRICS::default()];
            font.GetDesignGlyphMetrics(glyph_indices.as_ptr(), 1, metrics.as_mut_ptr(), false)?;

            let metrics = &metrics[0];
            let advance_width = metrics.advanceWidth as i32;
            let advance_height = metrics.advanceHeight as i32;
            let left_side_bearing = metrics.leftSideBearing;
            let right_side_bearing = metrics.rightSideBearing;
            let top_side_bearing = metrics.topSideBearing;
            let bottom_side_bearing = metrics.bottomSideBearing;
            let vertical_origin_y = metrics.verticalOriginY;

            let y_offset = vertical_origin_y + bottom_side_bearing - advance_height;
            let width = advance_width - (left_side_bearing + right_side_bearing);
            let height = advance_height - (top_side_bearing + bottom_side_bearing);

            Ok(Bounds {
                origin: Point {
                    x: left_side_bearing as f32,
                    y: y_offset as f32,
                },
                size: Size {
                    width: width as f32,
                    height: height as f32,
                },
            })
        }
    }

    fn get_advance(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>> {
        unsafe {
            let font = &self.fonts[font_id.0].font_face;
            let glyph_indices = [glyph_id.0 as u16];
            let mut metrics = [DWRITE_GLYPH_METRICS::default()];
            font.GetDesignGlyphMetrics(glyph_indices.as_ptr(), 1, metrics.as_mut_ptr(), false)?;

            let metrics = &metrics[0];

            Ok(Size {
                width: metrics.advanceWidth as f32,
                height: 0.0,
            })
        }
    }

    fn all_font_names(&self, components: &DirectWriteComponents) -> Vec<String> {
        let mut result =
            get_font_names_from_collection(&self.system_font_collection, &components.locale);
        result.extend(get_font_names_from_collection(
            &self.custom_font_collection,
            &components.locale,
        ));
        // Fonts are found by their typographic family names too.
        for collection in [&self.system_font_collection, &self.custom_font_collection] {
            result.extend(get_typographic_names_from_collection(
                collection,
                &components.locale,
            ));
        }
        result.sort_unstable();
        result.dedup();
        result
    }
}

struct ColorLayer {
    color: Rgba,
    analysis: IDWriteGlyphRunAnalysis,
}

struct ColorGlyphBitmap {
    width: usize,
    height: usize,
    blue: Vec<f32>,
    green: Vec<f32>,
    red: Vec<f32>,
    alpha: Vec<f32>,
}

impl ColorGlyphBitmap {
    fn new(size: Size<DevicePixels>) -> Self {
        let width = size.width.0.max(0) as usize;
        let height = size.height.0.max(0) as usize;
        let len = width * height;
        Self {
            width,
            height,
            blue: vec![0.0; len],
            green: vec![0.0; len],
            red: vec![0.0; len],
            alpha: vec![0.0; len],
        }
    }

    fn composite(
        &mut self,
        color: Rgba,
        bounds: Bounds<i32>,
        coverage: &[u8],
        rendering_params: &FontRenderingParams,
    ) {
        let FontRenderingParams {
            gamma_ratios,
            grayscale_enhanced_contrast,
            ..
        } = *rendering_params;
        let Rgba {
            r: red,
            g: green,
            b: blue,
            a: color_alpha,
        } = color;
        let brightness = color_brightness([red, green, blue]);
        let contrast = light_on_dark_contrast(grayscale_enhanced_contrast, brightness);

        let width = self.width as i32;
        let height = self.height as i32;
        let left = bounds.origin.x.clamp(0, width);
        let right = (bounds.origin.x + bounds.size.width).clamp(left, width);
        let top = bounds.origin.y.clamp(0, height);
        let bottom = (bounds.origin.y + bounds.size.height).clamp(top, height);
        let len = (right - left) as usize;
        let skipped_columns = (left - bounds.origin.x) as usize;
        for y in top..bottom {
            let coverage_start =
                (y - bounds.origin.y) as usize * bounds.size.width as usize + skipped_columns;
            let pixel_start = y as usize * self.width + left as usize;
            let pixels = pixel_start..pixel_start + len;
            // Equal-length slices let the compiler drop the bounds checks in the loop below.
            let (
                Some(coverage_row),
                Some(blue_row),
                Some(green_row),
                Some(red_row),
                Some(alpha_row),
            ) = (
                coverage.get(coverage_start..coverage_start + len),
                self.blue.get_mut(pixels.clone()),
                self.green.get_mut(pixels.clone()),
                self.red.get_mut(pixels.clone()),
                self.alpha.get_mut(pixels),
            )
            else {
                log::error!("color glyph layer coverage is smaller than its bounds");
                return;
            };
            for index in 0..len {
                let corrected = apply_alpha_correction(
                    enhance_contrast(coverage_row[index] as f32 / 255.0, contrast),
                    brightness,
                    gamma_ratios,
                );
                let alpha = (corrected * color_alpha).clamp(0.0, 1.0);
                let remaining = 1.0 - alpha;
                blue_row[index] = blue * alpha + blue_row[index] * remaining;
                green_row[index] = green * alpha + green_row[index] * remaining;
                red_row[index] = red * alpha + red_row[index] * remaining;
                alpha_row[index] = alpha + alpha_row[index] * remaining;
            }
        }
    }

    fn into_straight_bgra(self) -> Vec<u8> {
        let len = self.alpha.len();
        let mut bytes = vec![0u8; len * 4];
        let (blue, green, red, alpha) = (
            &self.blue[..len],
            &self.green[..len],
            &self.red[..len],
            &self.alpha[..len],
        );
        for (index, pixel) in bytes.chunks_exact_mut(4).enumerate() {
            let pixel_alpha = alpha[index].clamp(0.0, 1.0);
            let unpremultiply = if pixel_alpha > 0.0 {
                1.0 / pixel_alpha
            } else {
                0.0
            };
            pixel[0] = to_unorm8(blue[index] * unpremultiply);
            pixel[1] = to_unorm8(green[index] * unpremultiply);
            pixel[2] = to_unorm8(red[index] * unpremultiply);
            pixel[3] = to_unorm8(pixel_alpha);
        }
        bytes
    }
}

fn to_unorm8(value: f32) -> u8 {
    // Not `round()`, since SSE2 has no rounding instruction.
    (value.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

// These mirror the functions of the same names in `gpui_renderer_d3d11`'s `shaders.hlsl`.

fn color_brightness([red, green, blue]: [f32; 3]) -> f32 {
    red * 0.30 + green * 0.59 + blue * 0.11
}

fn light_on_dark_contrast(enhanced_contrast: f32, brightness: f32) -> f32 {
    enhanced_contrast * (4.0 * (0.75 - brightness)).clamp(0.0, 1.0)
}

fn enhance_contrast(alpha: f32, contrast: f32) -> f32 {
    alpha * (contrast + 1.0) / (alpha * contrast + 1.0)
}

fn apply_alpha_correction(alpha: f32, brightness: f32, gamma_ratios: [f32; 4]) -> f32 {
    let brightness_adjustment = gamma_ratios[0] * brightness + gamma_ratios[1];
    let correction =
        brightness_adjustment * alpha + (gamma_ratios[2] * brightness + gamma_ratios[3]);
    alpha + alpha * (1.0 - alpha) * correction
}

struct TextRendererWrapper(IDWriteTextRenderer);

impl TextRendererWrapper {
    fn new(locale_str: HSTRING) -> Self {
        let inner = TextRenderer::new(locale_str);
        TextRendererWrapper(inner.into())
    }
}

#[implement(IDWriteTextRenderer)]
struct TextRenderer {
    locale: HSTRING,
}

impl TextRenderer {
    fn new(locale: HSTRING) -> Self {
        TextRenderer { locale }
    }
}

struct RendererContext<'t, 'a, 'b> {
    text_system: &'t mut DirectWriteState,
    components: &'a DirectWriteComponents,
    runs: Vec<ShapedRun>,
    runs_in_visual_order: bool,
    layout: &'b IDWriteTextLayout,
    width: f32,
}

impl RendererContext<'_, '_, '_> {
    fn push_run(&mut self, left: f32, run: ShapedRun) {
        let order = &mut self.text_system.run_order_scratch;
        if order
            .last()
            .is_some_and(|(previous_left, _)| previous_left.total_cmp(&left).is_gt())
        {
            self.runs_in_visual_order = false;
        }
        order.push((left, self.runs.len()));
        self.runs.push(run);
    }

    fn finish_runs(mut self) -> Vec<ShapedRun> {
        if self.runs_in_visual_order {
            return self.runs;
        }

        // A style boundary can split an RTL span into callbacks delivered rightmost first.
        let order = &mut self.text_system.run_order_scratch;
        order.sort_unstable_by(|(left_a, source_a), (left_b, source_b)| {
            left_a
                .total_cmp(left_b)
                .then_with(|| source_a.cmp(source_b))
        });
        // Each entry names the source for that destination. Follow each cycle in place,
        // marking destinations as fixed so later iterations skip them.
        for start in 0..order.len() {
            let mut destination = start;
            loop {
                let source = std::mem::replace(&mut order[destination].1, destination);
                if source == start {
                    break;
                }
                self.runs.swap(destination, source);
                destination = source;
            }
        }
        self.runs
    }
}

#[allow(non_snake_case)]
impl IDWritePixelSnapping_Impl for TextRenderer_Impl {
    fn IsPixelSnappingDisabled(
        &self,
        _clientdrawingcontext: *const ::core::ffi::c_void,
    ) -> windows::core::Result<BOOL> {
        Ok(BOOL(0))
    }

    fn GetCurrentTransform(
        &self,
        _clientdrawingcontext: *const ::core::ffi::c_void,
        transform: *mut DWRITE_MATRIX,
    ) -> windows::core::Result<()> {
        unsafe {
            *transform = DWRITE_MATRIX {
                m11: 1.0,
                m12: 0.0,
                m21: 0.0,
                m22: 1.0,
                dx: 0.0,
                dy: 0.0,
            };
        }
        Ok(())
    }

    fn GetPixelsPerDip(
        &self,
        _clientdrawingcontext: *const ::core::ffi::c_void,
    ) -> windows::core::Result<f32> {
        Ok(1.0)
    }
}

#[allow(non_snake_case)]
impl IDWriteTextRenderer_Impl for TextRenderer_Impl {
    fn DrawGlyphRun(
        &self,
        clientdrawingcontext: *const ::core::ffi::c_void,
        baselineoriginx: f32,
        _baselineoriginy: f32,
        _measuringmode: DWRITE_MEASURING_MODE,
        glyphrun: *const DWRITE_GLYPH_RUN,
        glyphrundescription: *const DWRITE_GLYPH_RUN_DESCRIPTION,
        _clientdrawingeffect: windows::core::Ref<windows::core::IUnknown>,
    ) -> windows::core::Result<()> {
        let glyphrun = unsafe { &*glyphrun };
        let glyph_count = glyphrun.glyphCount as usize;
        let desc = unsafe { &*glyphrundescription };
        let text = match glyph_count {
            0 => Some(unsafe {
                slice_from_nullable(
                    desc.string.as_ptr(),
                    desc.stringLength as usize,
                    "DirectWrite returned a null run string",
                )?
            }),
            _ => None,
        };
        let context = unsafe { &mut *(clientdrawingcontext.cast::<RendererContext>().cast_mut()) };
        let Some(font_face) = glyphrun.fontFace.as_ref() else {
            return Ok(());
        };
        // This `cast()` action here should never fail since we are running on Win10+, and
        // `IDWriteFontFace3` requires Win10
        let Ok(font_face) = &font_face.cast::<IDWriteFontFace3>() else {
            return Err(Error::new(
                DWRITE_E_UNSUPPORTEDOPERATION,
                "Failed to cast font face",
            ));
        };

        let font_face_key = font_face.cast::<IUnknown>().unwrap().as_raw().addr();
        let font_id = context
            .text_system
            .font_info_cache
            .get(&font_face_key)
            .copied()
            // in some circumstances, we might be getting served a FontFace that we did not create ourselves
            // so create a new font from it and cache it accordingly. The usual culprit here seems to be Segoe UI Symbol
            .map_or_else(
                || {
                    let font = font_face_to_font(font_face, &self.locale)
                        .ok_or_else(|| Error::new(DWRITE_E_NOFONT, "Failed to create font"))?;
                    let font_id = match context.text_system.font_to_font_id.get(&font) {
                        Some(&font_id) => font_id,
                        None => context
                            .text_system
                            .select_and_cache_font(context.components, &font)
                            .ok_or_else(|| Error::new(DWRITE_E_NOFONT, "Failed to create font"))?,
                    };
                    context
                        .text_system
                        .font_info_cache
                        .insert(font_face_key, font_id);
                    windows::core::Result::Ok(font_id)
                },
                Ok,
            )?;

        if let Some(text) = text {
            // Tabs have layout advances but no glyph advances. Keep invisible
            // glyphs so LineLayout can map their byte indices to caret positions.
            let mut glyphs = ShapedGlyphs::default();
            let mut run_left = f32::INFINITY;
            for (offset, &character) in text.iter().enumerate() {
                if character != u16::from(b'\t') {
                    continue;
                }
                let position = desc.textPosition + offset as u32;
                let mut x = 0.0;
                let mut y = 0.0;
                let mut metrics = DWRITE_HIT_TEST_METRICS::default();
                let mut space = 0;
                unsafe {
                    context.layout.HitTestTextPosition(
                        position,
                        false,
                        &mut x,
                        &mut y,
                        &mut metrics,
                    )?;
                    font_face.GetGlyphIndices(&u32::from(b' '), 1, &mut space)?;
                }
                glyphs.push(ShapedGlyph {
                    id: GlyphId(u32::from(space)),
                    position: point(px(metrics.left), px(0.0)),
                    index: context
                        .text_system
                        .index_converter
                        .utf8_ix_for_utf16_ix(position as usize),
                    is_emoji: false,
                });
                context.width = context.width.max(metrics.left + metrics.width);
                run_left = run_left.min(metrics.left);
            }
            if !glyphs.is_empty() {
                context.push_run(run_left, ShapedRun { font_id, glyphs });
            }
        } else {
            let face_info = &context.text_system.fonts[font_id.0].face_info;
            let glyph_ids = unsafe {
                slice_from_nullable(
                    glyphrun.glyphIndices,
                    glyph_count,
                    "DirectWrite returned a null glyph indices array",
                )?
            };
            let glyph_advances = unsafe {
                slice_from_nullable(
                    glyphrun.glyphAdvances,
                    glyph_count,
                    "DirectWrite returned a null glyph advances array",
                )?
            };
            let glyph_offsets = unsafe {
                slice_from_nullable(
                    glyphrun.glyphOffsets,
                    glyph_count,
                    "DirectWrite returned a null glyph offsets array",
                )?
            };
            let cluster_map = unsafe {
                slice_from_nullable(
                    desc.clusterMap,
                    desc.stringLength as usize,
                    "DirectWrite returned a null cluster map",
                )?
            };

            let glyph_utf16_starts = glyph_utf16_start_indices(
                cluster_map,
                glyph_count,
                &mut context.text_system.glyph_utf16_starts_scratch,
            );
            // At odd bidi levels the glyphs extend leftwards from the baseline origin.
            let is_rtl = glyphrun.bidiLevel % 2 == 1;
            let mut advance = 0.0;
            let glyphs = glyph_ids.iter().enumerate().map(|(glyph_idx, glyph_id)| {
                let id = GlyphId(*glyph_id as u32);
                let is_emoji = face_info.is_color_glyph(id);
                let glyph_advance = glyph_advances[glyph_idx];
                let offset = glyph_offsets[glyph_idx];
                let x = if is_rtl {
                    baselineoriginx - advance - glyph_advance - offset.advanceOffset
                } else {
                    baselineoriginx + advance + offset.advanceOffset
                };
                let utf16_idx = desc.textPosition as usize + glyph_utf16_starts[glyph_idx];
                advance += glyph_advance;
                ShapedGlyph {
                    id,
                    position: point(px(x), px(-offset.ascenderOffset)),
                    index: context
                        .text_system
                        .index_converter
                        .utf8_ix_for_utf16_ix(utf16_idx),
                    is_emoji,
                }
            });
            let glyphs = if is_rtl {
                let mut glyphs: Vec<_> = glyphs.collect();
                glyphs.sort_by(|a, b| {
                    a.position
                        .x
                        .partial_cmp(&b.position.x)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                ShapedGlyphs::from_vec(glyphs)
            } else {
                glyphs.collect()
            };
            let (left, right) = if is_rtl {
                (baselineoriginx - advance, baselineoriginx)
            } else {
                (baselineoriginx, baselineoriginx + advance)
            };
            context.width = context.width.max(right);
            context.push_run(left, ShapedRun { font_id, glyphs });
        }
        Ok(())
    }

    fn DrawUnderline(
        &self,
        _clientdrawingcontext: *const ::core::ffi::c_void,
        _baselineoriginx: f32,
        _baselineoriginy: f32,
        _underline: *const DWRITE_UNDERLINE,
        _clientdrawingeffect: windows::core::Ref<windows::core::IUnknown>,
    ) -> windows::core::Result<()> {
        Err(windows::core::Error::new(
            E_NOTIMPL,
            "DrawUnderline unimplemented",
        ))
    }

    fn DrawStrikethrough(
        &self,
        _clientdrawingcontext: *const ::core::ffi::c_void,
        _baselineoriginx: f32,
        _baselineoriginy: f32,
        _strikethrough: *const DWRITE_STRIKETHROUGH,
        _clientdrawingeffect: windows::core::Ref<windows::core::IUnknown>,
    ) -> windows::core::Result<()> {
        Err(windows::core::Error::new(
            E_NOTIMPL,
            "DrawStrikethrough unimplemented",
        ))
    }

    fn DrawInlineObject(
        &self,
        _clientdrawingcontext: *const ::core::ffi::c_void,
        _originx: f32,
        _originy: f32,
        _inlineobject: windows::core::Ref<IDWriteInlineObject>,
        _issideways: BOOL,
        _isrighttoleft: BOOL,
        _clientdrawingeffect: windows::core::Ref<windows::core::IUnknown>,
    ) -> windows::core::Result<()> {
        Err(windows::core::Error::new(
            E_NOTIMPL,
            "DrawInlineObject unimplemented",
        ))
    }
}

/// Interprets an optional DirectWrite array pointer as a slice, treating a
/// null pointer with a zero length as an empty slice. A null pointer with a
/// nonzero length fails with `null_error_message`.
///
/// # Safety
///
/// When `ptr` is non-null, the caller must guarantee that it points to a valid
/// array of at least `len` elements that outlives the returned slice.
unsafe fn slice_from_nullable<'a, T>(
    ptr: *const T,
    len: usize,
    null_error_message: &str,
) -> windows::core::Result<&'a [T]> {
    if ptr.is_null() {
        if len != 0 {
            return Err(Error::new(E_INVALIDARG, null_error_message));
        }
        Ok(&[])
    } else {
        Ok(unsafe { std::slice::from_raw_parts(ptr, len) })
    }
}

/// Maps UTF-16 offsets to UTF-8 byte offsets in any order, since right-to-left
/// glyph runs visit their clusters in descending text order.
#[derive(Default)]
struct StringIndexConverter {
    /// Empty for ASCII text, where UTF-16 and UTF-8 offsets are equal.
    utf16_to_utf8: Vec<usize>,
    len: usize,
}

impl StringIndexConverter {
    fn reset(&mut self, text: &str) {
        self.len = text.len();
        self.utf16_to_utf8.clear();
        if text.is_ascii() {
            return;
        }
        self.utf16_to_utf8.push(0);
        for (utf8_ix, c) in text.char_indices() {
            self.utf16_to_utf8
                .extend(std::iter::repeat_n(utf8_ix + c.len_utf8(), c.len_utf16()));
        }
    }

    fn utf8_ix_for_utf16_ix(&self, utf16_ix: usize) -> usize {
        if self.utf16_to_utf8.is_empty() {
            return utf16_ix.min(self.len);
        }
        self.utf16_to_utf8
            .get(utf16_ix)
            .copied()
            .unwrap_or(self.len)
    }
}

/// Returns the UTF-16 offset, relative to the run, of the cluster each glyph
/// belongs to. Unlike walking the cluster map forwards, this also handles
/// right-to-left runs, where cluster glyph indices descend.
fn glyph_utf16_start_indices<'a>(
    cluster_map: &[u16],
    glyph_count: usize,
    glyph_utf16_starts: &'a mut Vec<usize>,
) -> &'a [usize] {
    glyph_utf16_starts.clear();
    glyph_utf16_starts.resize(glyph_count, usize::MAX);
    for (utf16_ix, &glyph_ix) in cluster_map.iter().enumerate() {
        if let Some(start) = glyph_utf16_starts.get_mut(glyph_ix as usize) {
            *start = (*start).min(utf16_ix);
        }
    }

    // Glyphs that don't start a cluster belong to the preceding glyph's cluster.
    let mut previous = 0;
    for start in glyph_utf16_starts.iter_mut() {
        if *start == usize::MAX {
            *start = previous;
        } else {
            previous = *start;
        }
    }
    glyph_utf16_starts
}

pub(crate) fn font_style_to_dwrite(style: FontStyle) -> DWRITE_FONT_STYLE {
    match style {
        FontStyle::Normal => DWRITE_FONT_STYLE_NORMAL,
        FontStyle::Italic => DWRITE_FONT_STYLE_ITALIC,
        FontStyle::Oblique => DWRITE_FONT_STYLE_OBLIQUE,
    }
}

fn font_style_from_dwrite(value: DWRITE_FONT_STYLE) -> FontStyle {
    match value.0 {
        0 => FontStyle::Normal,
        1 => FontStyle::Italic,
        2 => FontStyle::Oblique,
        _ => unreachable!(),
    }
}

pub(crate) fn font_weight_to_dwrite(weight: FontWeight) -> DWRITE_FONT_WEIGHT {
    DWRITE_FONT_WEIGHT(weight.0 as i32)
}

fn font_weight_from_dwrite(value: DWRITE_FONT_WEIGHT) -> FontWeight {
    FontWeight(value.0 as f32)
}

fn get_font_names_from_collection(
    collection: &IDWriteFontCollection1,
    locale: &HSTRING,
) -> Vec<String> {
    unsafe {
        let mut result = Vec::new();
        let family_count = collection.GetFontFamilyCount();
        for index in 0..family_count {
            let Some(font_family) = collection.GetFontFamily(index).log_err() else {
                continue;
            };
            let Some(localized_family_name) = font_family.GetFamilyNames().log_err() else {
                continue;
            };
            let Some(family_name) = get_name(localized_family_name, locale).log_err() else {
                continue;
            };
            result.push(family_name);
        }

        result
    }
}

/// Sorts `ranges` and merges the ones that overlap or touch.
fn merge_unicode_ranges(ranges: &mut Vec<DWRITE_UNICODE_RANGE>) {
    ranges.sort_unstable_by_key(|range| range.first);
    let mut merged: Vec<DWRITE_UNICODE_RANGE> = Vec::with_capacity(ranges.len());
    for range in ranges.drain(..) {
        match merged.last_mut() {
            Some(last) if range.first <= last.last.saturating_add(1) => {
                last.last = last.last.max(range.last);
            }
            _ => merged.push(range),
        }
    }
    *ranges = merged;
}

/// Returns the weight-stretch-style family name of the fonts in `fontset` whose
/// typographic family name is `typographic_family`.
///
/// `IDWriteFontSet::GetMatchingFonts` and text formats only match the
/// weight-stretch-style family name. A font with axes other than weight,
/// stretch and style, such as a variable font with a `MONO` axis, puts those
/// axes' instance names in that name ("Google Sans Code Monospace"), so its
/// typographic family name ("Google Sans Code") alone matches nothing.
fn wws_family_for_typographic_family(
    fontset: &IDWriteFontSet,
    typographic_family: &HSTRING,
) -> Option<HSTRING> {
    let property = DWRITE_FONT_PROPERTY {
        propertyId: DWRITE_FONT_PROPERTY_ID_TYPOGRAPHIC_FAMILY_NAME,
        propertyValue: PCWSTR(typographic_family.as_ptr()),
        localeName: PCWSTR::null(),
    };
    // SAFETY: `property` borrows `typographic_family`, which outlives the call.
    let fonts = unsafe { fontset.GetMatchingFonts2(&[property]).log_err()? };
    // SAFETY: `fonts` is a valid font set returned by DirectWrite.
    let families = unsafe {
        fonts
            .GetPropertyValues(DWRITE_FONT_PROPERTY_ID_WEIGHT_STRETCH_STYLE_FAMILY_NAME)
            .log_err()?
    };
    // SAFETY: `families` is a valid string list, and `name` has room for the
    // string and its null terminator.
    unsafe {
        if families.GetCount() == 0 {
            return None;
        }
        let len = families.GetStringLength(0).log_err()?;
        let mut name = vec![0u16; len as usize + 1];
        families.GetString(0, &mut name).log_err()?;
        Some(HSTRING::from_wide(&name[..len as usize]))
    }
}

/// The typographic family names of a collection's fonts, in the locale's
/// language where a font has it.
fn get_typographic_names_from_collection(
    collection: &IDWriteFontCollection1,
    locale: &HSTRING,
) -> impl Iterator<Item = String> {
    // SAFETY: `collection` is a valid font collection, and `locale` outlives
    // the call.
    let names = unsafe {
        maybe!({
            collection
                .GetFontSet()
                .log_err()?
                .GetPropertyValues2(DWRITE_FONT_PROPERTY_ID_TYPOGRAPHIC_FAMILY_NAME, locale)
                .log_err()
        })
    };
    names.into_iter().flat_map(|names| {
        // SAFETY: `names` is a valid string list.
        let count = unsafe { names.GetCount() };
        (0..count).filter_map(move |index| {
            // SAFETY: `index` is below the list's count, and `name` has room
            // for the string and its null terminator.
            unsafe {
                let length = names.GetStringLength(index).log_err()? as usize;
                let mut name = vec![0u16; length + 1];
                names.GetString(index, &mut name).log_err()?;
                Some(String::from_utf16_lossy(&name[..length]))
            }
        })
    })
}

fn font_face_to_font(font_face: &IDWriteFontFace3, locale: &HSTRING) -> Option<Font> {
    let localized_family_name = unsafe { font_face.GetFamilyNames().log_err() }?;
    let family_name = get_name(localized_family_name, locale).log_err()?;
    let weight = unsafe { font_face.GetWeight() };
    let style = crate::fast::synthetic_italic::style_of(font_face);
    Some(Font {
        family: family_name.into(),
        features: FontFeatures::default(),
        weight: font_weight_from_dwrite(weight),
        style: font_style_from_dwrite(style),
        fallbacks: None,
    })
}

/// Features that apply unless a font's features turn them off.
///
/// A layout given an `IDWriteTypography` applies only the features it lists, besides the ones
/// DirectWrite always applies, so these are listed explicitly. They match the features CoreText
/// and HarfBuzz apply to every script; DirectWrite applies `curs`, `abvm` and `blwm` only to some
/// scripts on its own.
const DEFAULT_FEATURES: [FontFeatureTag; 7] = [
    FontFeatureTag::expect_valid(*b"liga"),
    FontFeatureTag::expect_valid(*b"clig"),
    FontFeatureTag::CALT,
    FontFeatureTag::expect_valid(*b"kern"),
    FontFeatureTag::expect_valid(*b"curs"),
    FontFeatureTag::expect_valid(*b"abvm"),
    FontFeatureTag::expect_valid(*b"blwm"),
];

// https://learn.microsoft.com/en-us/windows/win32/api/dwrite/ne-dwrite-dwrite_font_feature_tag
pub(crate) fn apply_font_features(
    direct_write_features: &IDWriteTypography,
    features: &FontFeatures,
) -> Result<()> {
    let tag_values = features.tag_value_list();
    let defaults = DEFAULT_FEATURES
        .into_iter()
        .filter(|default| !tag_values.iter().any(|(tag, _)| tag == default))
        .map(|default| (default, 1));
    for (tag, value) in tag_values.iter().copied().chain(defaults) {
        let feature = DWRITE_FONT_FEATURE {
            nameTag: DWRITE_FONT_FEATURE_TAG(u32::from_le_bytes(tag.to_bytes())),
            parameter: value,
        };
        // SAFETY: `feature` is a plain value DirectWrite copies.
        unsafe { direct_write_features.AddFontFeature(feature)? };
    }
    Ok(())
}

#[inline]
fn get_name(string: IDWriteLocalizedStrings, locale: &HSTRING) -> Result<String> {
    let mut locale_name_index = 0u32;
    let mut exists = BOOL(0);
    unsafe { string.FindLocaleName(locale, &mut locale_name_index, &mut exists as _)? };
    if !exists.as_bool() {
        unsafe {
            string.FindLocaleName(
                DEFAULT_LOCALE_NAME,
                &mut locale_name_index as _,
                &mut exists as _,
            )?
        };
        if !exists.as_bool() {
            // Some fonts are named only in the language they were made for, such as a Chinese
            // font with just a Traditional Chinese name. Take the first name they have.
            // SAFETY: `string` is a valid `IDWriteLocalizedStrings` owned by this function.
            let count = unsafe { string.GetCount() };
            anyhow::ensure!(count > 0, "No localised string for {locale}");
            locale_name_index = 0;
        }
    }

    let name_length = unsafe { string.GetStringLength(locale_name_index) }? as usize;
    let mut name_vec = vec![0u16; name_length + 1];
    unsafe {
        string.GetString(locale_name_index, &mut name_vec)?;
    }

    Ok(String::from_utf16_lossy(&name_vec[..name_length]))
}

fn get_system_subpixel_rendering() -> bool {
    let mut value = c_uint::default();
    let result = unsafe {
        SystemParametersInfoW(
            SPI_GETFONTSMOOTHINGTYPE,
            0,
            Some((&mut value) as *mut c_uint as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS::default(),
        )
    };
    if result.log_err().is_some() {
        value == FE_FONTSMOOTHINGCLEARTYPE
    } else {
        true
    }
}

fn get_system_ui_font_name() -> SharedString {
    unsafe {
        let mut info: LOGFONTW = std::mem::zeroed();
        let font_family = if SystemParametersInfoW(
            SPI_GETICONTITLELOGFONT,
            std::mem::size_of::<LOGFONTW>() as u32,
            Some(&mut info as *mut _ as _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .log_err()
        .is_none()
        {
            // https://learn.microsoft.com/en-us/windows/win32/uxguide/vis-fonts
            // Segoe UI is the Windows font intended for user interface text strings.
            "Segoe UI".into()
        } else {
            let font_name = String::from_utf16_lossy(&info.lfFaceName);
            font_name.trim_matches(char::from(0)).to_owned().into()
        };
        log::info!("Use {} as UI font.", font_family);
        font_family
    }
}

/// The glyphs DirectWrite draws in color: `color_layers` asks it only for `COLR` version 0
/// layers.
const COLOR_GLYPH_SUPPORT: ColorGlyphSupport = ColorGlyphSupport {
    colr: ColrSupport::Layers,
    bitmaps: ColorBitmapSupport::NotDrawn,
};

pub(crate) fn font_face_info(font_face: &IDWriteFontFace3) -> FontFaceInfo {
    FontFaceInfo::from_tables(|tag| font_table(font_face, tag), COLOR_GLYPH_SUPPORT)
}

/// A copy of the font table with the given tag, if the face has it.
fn font_table(font_face: &IDWriteFontFace3, tag: [u8; 4]) -> Option<Vec<u8>> {
    let mut data = std::ptr::null_mut();
    let mut size = 0;
    let mut table_context = std::ptr::null_mut();
    let mut exists = BOOL(0);
    // SAFETY: the out pointers are valid for the duration of the call.
    unsafe {
        font_face.TryGetFontTable(
            u32::from_le_bytes(tag),
            &mut data,
            &mut size,
            &mut table_context,
            &mut exists,
        )
    }
    .log_err()?;
    if !exists.as_bool() {
        return None;
    }
    let table = if data.is_null() {
        Vec::new()
    } else {
        // SAFETY: DirectWrite keeps the `size` bytes at `data` alive until the table context is
        // released below.
        unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size as usize) }.to_vec()
    };
    // SAFETY: `table_context` came from the `TryGetFontTable` call above and is released once.
    unsafe { font_face.ReleaseFontTable(table_context) };
    Some(table)
}

const DEFAULT_LOCALE_NAME: PCWSTR = windows::core::w!("en-US");

fn is_line_separator(character: char) -> bool {
    matches!(character, '\u{2028}' | '\u{2029}')
}

#[cfg(test)]
mod tests {
    use super::{
        DirectWriteTextSystem, get_font_names_from_collection,
        get_typographic_names_from_collection,
    };
    use crate::direct_write::{StringIndexConverter, glyph_utf16_start_indices};
    use anyhow::Result;
    use gpui::{Font, FontRun, FontWeight, GlyphId, PlatformTextSystem, RenderGlyphParams, px};
    use windows::Win32::Graphics::DirectWrite::{
        DWRITE_FONT_STRETCH_NORMAL, DWRITE_TEXT_METRICS, DWRITE_UNICODE_RANGE,
    };

    #[test]
    fn tab_intervals_are_cached_by_font_and_size() -> Result<()> {
        let fonts = DirectWriteTextSystem::new()?;
        let mut entry_count = 0;
        for family in ["Consolas", "Segoe UI"] {
            let font_id = fonts.font_id(&Font {
                family: family.into(),
                ..Default::default()
            })?;
            for font_size in [px(12.0), px(24.0)] {
                fonts.layout_line("abc", font_size, &[FontRun { font_id, len: 3 }]);
                entry_count += 1;
                let interval = {
                    let state = fonts.state.read();
                    assert_eq!(state.tab_intervals.len(), entry_count);
                    state.tab_intervals.get(&(font_id, font_size)).copied()
                };
                assert!(interval.is_some());
                for text in ["def", "\t", "a\tb"] {
                    let layout = fonts.layout_line(
                        text,
                        font_size,
                        &[FontRun {
                            font_id,
                            len: text.len(),
                        }],
                    );
                    let state = fonts.state.read();
                    assert_eq!(state.tab_intervals.len(), entry_count);
                    assert_eq!(
                        state.tab_intervals.get(&(font_id, font_size)).copied(),
                        interval
                    );
                    if text == "\t" {
                        assert_eq!(Some(layout.width), interval);
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn test_merge_unicode_ranges() {
        let range = |first, last| DWRITE_UNICODE_RANGE { first, last };
        let mut ranges = vec![
            range(0x80, 0xff),
            range(0x20, 0x7e),
            range(0x7f, 0x7f),
            range(0x100, 0x120),
            range(0x200, 0x210),
            range(0x205, 0x208),
        ];
        super::merge_unicode_ranges(&mut ranges);
        let ranges: Vec<_> = ranges.iter().map(|r| (r.first, r.last)).collect();
        assert_eq!(ranges, [(0x20, 0x120), (0x200, 0x210)]);
    }

    #[test]
    fn families_are_found_by_typographic_name() -> Result<()> {
        let fonts = DirectWriteTextSystem::new()?;
        // Typographic names no weight-stretch-style family has, such as
        // Windows 11's Segoe UI Variable, whose optical size axis splits it
        // into "Segoe UI Variable Text" and others.
        let typographic_only: Vec<String> = {
            let state = fonts.state.read();
            let locale = &fonts.components.locale;
            let wws_names = get_font_names_from_collection(&state.system_font_collection, locale);
            get_typographic_names_from_collection(&state.system_font_collection, locale)
                .filter(|name| !wws_names.contains(name))
                .collect()
        };
        let all_font_names = fonts.all_font_names();
        for family in typographic_only {
            assert!(all_font_names.contains(&family), "{family} is not listed");
            for weight in [FontWeight::NORMAL, FontWeight::BOLD] {
                fonts.font_id(&Font {
                    family: family.clone().into(),
                    weight,
                    ..Default::default()
                })?;
            }
        }
        Ok(())
    }

    #[test]
    fn test_cluster_map() {
        let mut scratch = Vec::new();
        assert_eq!(glyph_utf16_start_indices(&[0], 1, &mut scratch), [0]);
        assert_eq!(
            glyph_utf16_start_indices(&[0, 1, 2], 3, &mut scratch),
            [0, 1, 2]
        );
        // 👨‍👩‍👧‍👦👩‍💻
        let cluster_map = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 4, 4, 4, 4];
        assert_eq!(
            glyph_utf16_start_indices(&cluster_map, 5, &mut scratch),
            [0, 0, 0, 0, 11]
        );
        // 👩‍💻
        let allocation = scratch.as_ptr();
        assert_eq!(
            glyph_utf16_start_indices(&[0, 0, 0, 0, 0], 1, &mut scratch),
            [0]
        );
        assert_eq!(scratch.as_ptr(), allocation);
    }

    #[test]
    fn splitting_an_rtl_run_preserves_visual_order() -> Result<()> {
        let system = DirectWriteTextSystem::new()?;
        let font_id = system.font_id(&Font {
            family: "Segoe UI".into(),
            ..Default::default()
        })?;
        let text = "aאבb";
        for lengths in [&[text.len()][..], &["aא".len(), "בb".len()]] {
            let runs: Vec<_> = lengths
                .iter()
                .map(|&len| FontRun { len, font_id })
                .collect();
            let layout = system.layout_line(text, px(16.), &runs);
            let glyphs: Vec<_> = layout.runs.iter().flat_map(|run| &run.glyphs).collect();
            assert_eq!(
                glyphs.iter().map(|glyph| glyph.index).collect::<Vec<_>>(),
                [0, 3, 1, 5],
                "font run lengths: {lengths:?}"
            );
            let x = (glyphs[2].position.x + glyphs[3].position.x) * 0.5;
            assert_eq!(layout.index_for_x(x), Some(1));
        }
        Ok(())
    }

    #[test]
    fn current_arabic_combining_mark_offset() -> Result<()> {
        let system = DirectWriteTextSystem::new()?;
        let font_id = system.font_id(&Font {
            family: "Times New Roman".into(),
            ..Default::default()
        })?;
        let shape = |text: &str| {
            system.layout_line(
                text,
                px(16.),
                &[FontRun {
                    font_id,
                    len: text.len(),
                }],
            )
        };
        let base = shape("\u{0621}");
        let base_id = base
            .runs
            .iter()
            .flat_map(|run| &run.glyphs)
            .next()
            .ok_or_else(|| anyhow::anyhow!("missing hamza glyph"))?
            .id;
        let cluster = shape("\u{0621}\u{0654}");
        let mut glyphs = cluster.runs.iter().flat_map(|run| &run.glyphs);
        let (Some(first), Some(second), None) = (glyphs.next(), glyphs.next(), glyphs.next())
        else {
            anyhow::bail!("expected a base glyph and a combining mark");
        };
        let (base, mark) = if first.id == base_id {
            (first, second)
        } else {
            (second, first)
        };
        assert_eq!(base.id, base_id);
        assert_ne!(mark.id, base_id);
        let offset = mark.position.x - base.position.x;
        // This records the current, incorrect placement. Once fixed, expect
        // 1.0625 DIPs, the offset DirectWrite's ComputeGlyphOrigins reports.
        assert!(
            (offset - px(4.375)).abs() < px(0.1),
            "mark offset: {offset:?}"
        );
        Ok(())
    }

    #[test]
    fn rtl_runs_are_laid_out_in_visual_order() -> Result<()> {
        let platform_text_system = DirectWriteTextSystem::new()?;
        let font_id = platform_text_system.font_id(&Font {
            family: "Segoe UI".into(),
            ..Default::default()
        })?;
        let font_size = px(16.0);
        let tab_interval = platform_text_system
            .layout_line("    ", font_size, &[FontRun { font_id, len: 4 }])
            .width;
        // Each case lists the logical character positions in left-to-right visual
        // order. A line's base direction is that of its first strong character.
        for (text, visual_char_order) in [
            ("abc", vec![0, 1, 2]),
            ("שלום", vec![3, 2, 1, 0]),
            ("ab שלום cd", vec![0, 1, 2, 6, 5, 4, 3, 7, 8, 9]),
            ("سمك abc", vec![4, 5, 6, 3, 2, 1, 0]),
            ("aאבb", vec![0, 2, 1, 3]),
            ("a\tאב\tb", vec![0, 1, 3, 2, 4, 5]),
        ] {
            let layout = platform_text_system.layout_line(
                text,
                font_size,
                &[FontRun {
                    len: text.len(),
                    font_id,
                }],
            );
            let glyphs = layout.runs.iter().flat_map(|run| &run.glyphs);
            let positions = glyphs.clone().map(|glyph| glyph.position.x);
            assert!(
                positions.clone().is_sorted(),
                "{text:?}: glyph x positions are not ascending: {:?}",
                positions.collect::<Vec<_>>()
            );

            let char_starts = text.char_indices().map(|(ix, _)| ix).collect::<Vec<_>>();
            let mut visual_indices = glyphs
                .map(|glyph| char_starts.binary_search(&glyph.index).unwrap())
                .collect::<Vec<_>>();
            visual_indices.dedup();
            assert_eq!(visual_indices, visual_char_order, "{text:?}");

            let mut native_metrics = DWRITE_TEXT_METRICS::default();
            unsafe {
                let state = platform_text_system.state.read();
                let font = &state.fonts[font_id.0];
                let format = platform_text_system.components.factory.CreateTextFormat(
                    &font.font_family_h,
                    &font.font_collection,
                    font.font_face.GetWeight(),
                    font.font_face.GetStyle(),
                    DWRITE_FONT_STRETCH_NORMAL,
                    font_size.as_f32(),
                    &platform_text_system.components.locale,
                )?;
                format.SetIncrementalTabStop(tab_interval.as_f32())?;
                platform_text_system
                    .components
                    .factory
                    .CreateTextLayout(
                        &text.encode_utf16().collect::<Vec<_>>(),
                        &format,
                        f32::INFINITY,
                        f32::INFINITY,
                    )?
                    .GetMetrics(&mut native_metrics)?;
            }
            assert!(
                (layout.width - px(native_metrics.widthIncludingTrailingWhitespace)).abs()
                    < px(0.001),
                "{text:?}: width {:?} != native {}",
                layout.width,
                native_metrics.widthIncludingTrailingWhitespace
            );
        }
        Ok(())
    }

    #[test]
    fn test_cluster_map_handles_rtl_clusters() {
        let mut scratch = Vec::new();
        assert_eq!(
            glyph_utf16_start_indices(&[4, 3, 2, 1, 0], 5, &mut scratch),
            [4, 3, 2, 1, 0]
        );
        assert_eq!(
            glyph_utf16_start_indices(&[2, 2, 0], 3, &mut scratch),
            [2, 2, 0]
        );
    }

    #[test]
    fn test_string_index_converter_handles_descending_utf16_indices() {
        let text = "a😀ب";
        let mut converter = StringIndexConverter::default();
        converter.reset(text);
        assert_eq!(converter.utf8_ix_for_utf16_ix(4), text.len());
        assert_eq!(converter.utf8_ix_for_utf16_ix(3), "a😀".len());
        assert_eq!(converter.utf8_ix_for_utf16_ix(2), "a😀".len());
        assert_eq!(converter.utf8_ix_for_utf16_ix(1), "a".len());
        assert_eq!(converter.utf8_ix_for_utf16_ix(99), text.len());

        let capacity = converter.utf16_to_utf8.capacity();
        converter.reset("abc");
        assert_eq!(converter.utf8_ix_for_utf16_ix(2), 2);
        assert_eq!(converter.utf8_ix_for_utf16_ix(1), 1);
        assert_eq!(converter.utf8_ix_for_utf16_ix(99), 3);
        converter.reset("é");
        assert_eq!(converter.utf8_ix_for_utf16_ix(1), 2);
        assert_eq!(converter.utf16_to_utf8.capacity(), capacity);
    }

    #[test]
    fn font_names_fall_back_to_the_first_name() -> Result<()> {
        use windows::{
            Win32::{
                Foundation::{E_INVALIDARG, ERROR_INSUFFICIENT_BUFFER},
                Graphics::DirectWrite::{IDWriteLocalizedStrings, IDWriteLocalizedStrings_Impl},
            },
            core::{BOOL, HSTRING, PCWSTR, PWSTR, implement},
        };

        /// Family names by locale, as DirectWrite hands them out.
        #[implement(IDWriteLocalizedStrings)]
        struct LocalizedNames(Vec<(&'static str, &'static str)>);

        impl LocalizedNames {
            fn entry(&self, index: u32) -> windows::core::Result<(&'static str, &'static str)> {
                self.0
                    .get(index as usize)
                    .copied()
                    .ok_or_else(|| E_INVALIDARG.into())
            }
        }

        fn write_wide(text: &str, buffer: PWSTR, size: u32) -> windows::core::Result<()> {
            let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
            if wide.len() > size as usize {
                return Err(ERROR_INSUFFICIENT_BUFFER.to_hresult().into());
            }
            // SAFETY: the caller's buffer holds `size` UTF-16 units, at least `wide.len()`.
            unsafe { std::ptr::copy_nonoverlapping(wide.as_ptr(), buffer.0, wide.len()) };
            Ok(())
        }

        impl IDWriteLocalizedStrings_Impl for LocalizedNames_Impl {
            fn GetCount(&self) -> u32 {
                self.0.len() as u32
            }

            fn FindLocaleName(
                &self,
                locale_name: &PCWSTR,
                index: *mut u32,
                exists: *mut BOOL,
            ) -> windows::core::Result<()> {
                // SAFETY: the caller passes a NUL-terminated locale name.
                let locale_name = unsafe { locale_name.to_string() }?;
                let found = self
                    .0
                    .iter()
                    .position(|(locale, _)| locale.eq_ignore_ascii_case(&locale_name));
                // SAFETY: the caller passes valid pointers for both results. Like DirectWrite,
                // a locale that isn't there answers `UINT_MAX`.
                unsafe {
                    *index = found.map_or(u32::MAX, |found| found as u32);
                    *exists = found.is_some().into();
                }
                Ok(())
            }

            fn GetLocaleNameLength(&self, index: u32) -> windows::core::Result<u32> {
                Ok(self.entry(index)?.0.encode_utf16().count() as u32)
            }

            fn GetLocaleName(
                &self,
                index: u32,
                locale_name: PWSTR,
                size: u32,
            ) -> windows::core::Result<()> {
                write_wide(self.entry(index)?.0, locale_name, size)
            }

            fn GetStringLength(&self, index: u32) -> windows::core::Result<u32> {
                Ok(self.entry(index)?.1.encode_utf16().count() as u32)
            }

            fn GetString(&self, index: u32, buffer: PWSTR, size: u32) -> windows::core::Result<()> {
                write_wide(self.entry(index)?.1, buffer, size)
            }
        }

        let simplified_chinese = HSTRING::from("zh-CN");
        let names: IDWriteLocalizedStrings =
            LocalizedNames(vec![("zh-tw", "測試字型"), ("en-us", "Test Font")]).into();
        assert_eq!(super::get_name(names, &simplified_chinese)?, "Test Font");
        // Some fonts are named only in the language they were made for.
        let names: IDWriteLocalizedStrings = LocalizedNames(vec![("zh-tw", "測試字型")]).into();
        assert_eq!(super::get_name(names, &simplified_chinese)?, "測試字型");
        let names: IDWriteLocalizedStrings = LocalizedNames(Vec::new()).into();
        assert!(super::get_name(names, &simplified_chinese).is_err());
        Ok(())
    }

    /// Glyphs are shaped as emoji exactly when `color_layers`, which draws them, finds `COLR`
    /// layers for them. Checks every glyph of the system emoji font, whose `COLR` table also
    /// has version 1 paint graphs.
    #[test]
    fn emoji_font_color_glyphs_are_the_glyphs_drawn_in_color() -> Result<()> {
        let fonts = DirectWriteTextSystem::new()?;
        let font_id = fonts.font_id(&Font {
            family: "Segoe UI Emoji".into(),
            ..Default::default()
        })?;
        let state = fonts.state.read();
        let font = &state.fonts[font_id.0];
        assert_eq!(font.font_family_h, "Segoe UI Emoji");
        // SAFETY: `font_face` is a valid font face the state owns.
        let glyph_count = unsafe { font.font_face.GetGlyphCount() };
        let mut mismatches = Vec::new();
        let mut color_glyph_count = 0;
        for glyph_id in (0..u32::from(glyph_count)).map(GlyphId) {
            let params = RenderGlyphParams {
                font_id,
                glyph_id,
                font_size: px(16.),
                subpixel_variant: Default::default(),
                scale_factor: 1.,
                is_emoji: true,
                subpixel_rendering: false,
                dilation: 0,
            };
            let drawn_in_color = !state.color_layers(&fonts.components, &params)?.is_empty();
            let is_color_glyph = font.face_info.is_color_glyph(glyph_id);
            color_glyph_count += usize::from(is_color_glyph);
            if drawn_in_color != is_color_glyph {
                mismatches.push((glyph_id, is_color_glyph));
            }
        }
        assert!(color_glyph_count > 1000, "{color_glyph_count} color glyphs");
        assert_eq!(mismatches, []);
        Ok(())
    }

    /// The old per-glyph check didn't find `❤` with `IDWriteFontFace4::GetGlyphImageFormats`,
    /// so cover it and other emoji DirectWrite picks the emoji font for, in text and emoji
    /// presentation.
    #[test]
    fn emoji_are_shaped_as_color_glyphs() -> Result<()> {
        let fonts = DirectWriteTextSystem::new()?;
        for family in ["Segoe UI", "Consolas"] {
            let font_id = fonts.font_id(&Font {
                family: family.into(),
                ..Default::default()
            })?;
            for text in [
                "\u{2764}",
                "\u{2764}\u{FE0F}",
                "\u{1F600}",
                "\u{1F44D}\u{1F3FD}",
            ] {
                let layout = fonts.layout_line(
                    text,
                    px(16.),
                    &[FontRun {
                        font_id,
                        len: text.len(),
                    }],
                );
                let glyphs = layout
                    .runs
                    .iter()
                    .flat_map(|run| &run.glyphs)
                    .collect::<Vec<_>>();
                let [glyph] = glyphs[..] else {
                    panic!("expected one glyph for {text:?} in {family}, got {glyphs:?}");
                };
                assert!(glyph.is_emoji, "{text:?} in {family} isn't an emoji");
            }
        }
        Ok(())
    }
}
