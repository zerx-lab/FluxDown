//! 头像裁剪：视口几何（纯函数，可单测）与裁剪源图的后台预处理。
//!
//! 坐标系与协议 [`AvatarCrop`] 一致：按 EXIF 方向摆正后的源图，宽 W、高 H、短边 S。
//! 视口是边长 V 的正方形；缩放 z ∈ [1, 4]，显示比例 `s = V / S × z`；
//! 图片左上角相对视口的偏移 `(ox, oy)` 恒 ≤ 0，使图片任何时刻都覆盖整个视口。
//! 裁剪框像素 `left = -ox / s`、`top = -oy / s`、`side = V / s`，
//! 换算为 `x = left / W`、`y = top / H`、`size = 1 / z`。

use std::io::Cursor;
use std::num::NonZeroU32;
use std::path::Path;
use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use fluxdown_protocol::{AvatarCrop, RpcErrorData};
use gpui::{Image, ImageFormat};
use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use image::imageops::FilterType;
use image::{
    DynamicImage, ExtendedColorType, ImageDecoder as _, ImageEncoder as _, ImageError, ImageReader,
    Limits,
};

use crate::avatar;

/// 缩放下限：短边恰好填满视口（cover）。
pub(crate) const ZOOM_MIN: f32 = 1.;
/// 缩放上限。
pub(crate) const ZOOM_MAX: f32 = 4.;
/// 预览图长边上限（像素）；更小的源图保持原尺寸。
const PREVIEW_MAX_SIDE: u32 = 1024;
/// 与 agent 一致的源图边长上限：超出的图 agent 也会拒收，不必先让用户裁。
const MAX_SOURCE_DIMENSION: u32 = 8192;
/// 与 agent 一致的解码内存上限。
const MAX_DECODE_ALLOC: u64 = 512 * 1024 * 1024;
/// `x`、`y` 的开区间上界（协议要求 `[0, 1)`）。
const CROP_ORIGIN_MAX: f64 = 1. - f64::EPSILON;

/// 视口内的平移 / 缩放状态。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CropFrame {
    width: f32,
    height: f32,
    viewport: f32,
    zoom: f32,
    /// 图片左上角相对视口左上角的偏移，两个分量恒 ≤ 0。
    offset: (f32, f32),
}

impl CropFrame {
    /// 初始 1×、居中。`viewport` 非有限数或小于 1 时按 1 处理。
    pub(crate) fn new(width: NonZeroU32, height: NonZeroU32, viewport: f32) -> Self {
        let viewport = if viewport.is_finite() {
            viewport.max(1.)
        } else {
            1.
        };
        let mut frame = Self {
            width: width.get() as f32,
            height: height.get() as f32,
            viewport,
            zoom: ZOOM_MIN,
            offset: (0., 0.),
        };
        let (shown_width, shown_height) = frame.display_size();
        frame.offset = (
            (viewport - shown_width) / 2.,
            (viewport - shown_height) / 2.,
        );
        frame.clamp_offset();
        frame
    }

    pub(crate) fn viewport(&self) -> f32 {
        self.viewport
    }

    pub(crate) fn zoom(&self) -> f32 {
        self.zoom
    }

    pub(crate) fn offset(&self) -> (f32, f32) {
        self.offset
    }

    /// 摆正后的源图在视口坐标里的显示尺寸。
    pub(crate) fn display_size(&self) -> (f32, f32) {
        let scale = self.scale();
        (self.width * scale, self.height * scale)
    }

    fn scale(&self) -> f32 {
        self.viewport / self.width.min(self.height) * self.zoom
    }

    /// 把偏移夹回「图片覆盖整个视口」的范围。先取下界再取上界：
    /// 浮点舍入可能让 `viewport - shown` 略大于 0，此时 `clamp` 会 panic。
    fn clamp_offset(&mut self) {
        let (shown_width, shown_height) = self.display_size();
        self.offset = (
            self.offset.0.max(self.viewport - shown_width).min(0.),
            self.offset.1.max(self.viewport - shown_height).min(0.),
        );
    }

    /// 把图片左上角移到 `(x, y)`（视口坐标），夹回覆盖范围。
    pub(crate) fn pan_to(&mut self, x: f32, y: f32) {
        self.offset = (x, y);
        self.clamp_offset();
    }

    /// 设置缩放（夹在 `[ZOOM_MIN, ZOOM_MAX]`），视口中心所指的源图点保持不动；非有限数忽略。
    pub(crate) fn set_zoom(&mut self, zoom: f32) {
        if !zoom.is_finite() {
            return;
        }
        let center = self.viewport / 2.;
        let before = self.scale();
        let anchor = (
            (center - self.offset.0) / before,
            (center - self.offset.1) / before,
        );
        self.zoom = zoom.clamp(ZOOM_MIN, ZOOM_MAX);
        let after = self.scale();
        self.offset = (center - anchor.0 * after, center - anchor.1 * after);
        self.clamp_offset();
    }

    /// 按倍率缩放（滚轮 / 捏合）。
    pub(crate) fn zoom_by(&mut self, factor: f32) {
        self.set_zoom(self.zoom * factor);
    }

    /// 当前取景换算成协议裁剪区域。
    pub(crate) fn crop(&self) -> AvatarCrop {
        let scale = f64::from(self.scale());
        let origin = |offset: f32, extent: f32| {
            ((0. - f64::from(offset)) / scale / f64::from(extent)).clamp(0., CROP_ORIGIN_MAX)
        };
        AvatarCrop {
            x: origin(self.offset.0, self.width),
            y: origin(self.offset.1, self.height),
            size: 1. / f64::from(self.zoom),
        }
    }
}

/// 预览图尺寸：长边不超过 `max_side`，保持宽高比，每边至少 1 像素。
pub(crate) fn preview_size(width: u32, height: u32, max_side: u32) -> (u32, u32) {
    let long = width.max(height);
    if long <= max_side {
        return (width, height);
    }
    let ratio = f64::from(max_side) / f64::from(long);
    let fit = |side: u32| ((f64::from(side) * ratio).round() as u32).clamp(1, max_side);
    (fit(width), fit(height))
}

/// 进入裁剪对话框前备好的源图。
pub(crate) struct CropSource {
    /// 原图字节的 base64，原样随 `agent.profile.setAvatar` 上传。
    pub data: String,
    /// 按 EXIF 方向摆正后的宽高。
    pub width: NonZeroU32,
    pub height: NonZeroU32,
    /// 摆正后缩到长边 ≤ 1024 的 PNG 预览。
    pub preview: Arc<Image>,
}

/// 读取用户选的图片并备好裁剪源图；体积超限 / 空文件 / 无法解码都按「图片无效」处理。
/// 阻塞 IO 与解码，须在后台线程调用。
pub(crate) fn load(path: &Path) -> Result<CropSource, RpcErrorData> {
    prepare(&avatar::read_source(path)?)
}

/// 按内容识别格式解码、按 EXIF 方向摆正并生成预览（解码规则与 agent 的 `normalize` 一致）。
fn prepare(bytes: &[u8]) -> Result<CropSource, RpcErrorData> {
    let invalid = |error: ImageError| {
        log::warn!("decode avatar source failed: {error}");
        avatar::invalid_error()
    };
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SOURCE_DIMENSION);
    limits.max_image_height = Some(MAX_SOURCE_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| invalid(ImageError::IoError(error)))?;
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(invalid)?;
    let orientation = decoder.orientation().map_err(invalid)?;
    let mut decoded = DynamicImage::from_decoder(decoder).map_err(invalid)?;
    decoded.apply_orientation(orientation);
    let (width, height) = (decoded.width(), decoded.height());
    let (Some(source_width), Some(source_height)) =
        (NonZeroU32::new(width), NonZeroU32::new(height))
    else {
        return Err(avatar::invalid_error());
    };
    let (preview_width, preview_height) = preview_size(width, height, PREVIEW_MAX_SIDE);
    let preview = if (preview_width, preview_height) == (width, height) {
        decoded
    } else {
        decoded.resize_exact(preview_width, preview_height, FilterType::Triangle)
    };
    let preview = preview.into_rgba8();
    let mut png = Vec::new();
    PngEncoder::new_with_quality(&mut png, CompressionType::Fast, PngFilter::Adaptive)
        .write_image(
            preview.as_raw(),
            preview_width,
            preview_height,
            ExtendedColorType::Rgba8,
        )
        .map_err(invalid)?;
    Ok(CropSource {
        data: STANDARD.encode(bytes),
        width: source_width,
        height: source_height,
        preview: Arc::new(Image::from_bytes(ImageFormat::Png, png)),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use image::RgbaImage;
    use image::codecs::jpeg::JpegEncoder;

    use super::*;
    use crate::avatar::{Failure, classify};

    const VIEWPORT: f32 = 300.;
    const EPS: f64 = 1e-6;

    fn dimension(value: u32) -> NonZeroU32 {
        NonZeroU32::new(value).expect("non-zero dimension")
    }

    fn frame(width: u32, height: u32) -> CropFrame {
        CropFrame::new(dimension(width), dimension(height), VIEWPORT)
    }

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < EPS,
            "expected {expected}, got {actual}"
        );
    }

    fn assert_crop(crop: AvatarCrop, x: f64, y: f64, size: f64) {
        assert_close(crop.x, x);
        assert_close(crop.y, y);
        assert_close(crop.size, size);
    }

    fn assert_covers_viewport(frame: &CropFrame) {
        let (shown_width, shown_height) = frame.display_size();
        let (ox, oy) = frame.offset();
        assert!(ox <= 0. && oy <= 0., "offset must not expose the viewport");
        assert!(ox + shown_width >= frame.viewport() - 0.05);
        assert!(oy + shown_height >= frame.viewport() - 0.05);
    }

    #[test]
    fn initial_landscape_covers_and_centers() {
        let frame = frame(400, 200);
        assert_eq!(frame.zoom(), 1.);
        assert_eq!(frame.display_size(), (600., 300.));
        assert_eq!(frame.offset(), (-150., 0.));
        assert_crop(frame.crop(), 0.25, 0., 1.);
    }

    #[test]
    fn initial_portrait_covers_and_centers() {
        let frame = frame(200, 400);
        assert_eq!(frame.display_size(), (300., 600.));
        assert_eq!(frame.offset(), (0., -150.));
        assert_crop(frame.crop(), 0., 0.25, 1.);
    }

    #[test]
    fn initial_square_is_the_whole_image() {
        let frame = frame(512, 512);
        assert_eq!(frame.offset(), (0., 0.));
        assert_crop(frame.crop(), 0., 0., 1.);
    }

    #[test]
    fn dragging_past_the_edges_is_clamped() {
        let mut landscape = frame(400, 200);
        landscape.pan_to(500., 500.);
        assert_eq!(landscape.offset(), (0., 0.));
        assert_crop(landscape.crop(), 0., 0., 1.);
        landscape.pan_to(-9999., -9999.);
        assert_eq!(landscape.offset(), (-300., 0.));
        // 右边缘贴齐：x + size × S / W = 0.5 + 0.5 = 1。
        assert_crop(landscape.crop(), 0.5, 0., 1.);

        let mut portrait = frame(200, 400);
        portrait.pan_to(500., -9999.);
        assert_eq!(portrait.offset(), (0., -300.));
        assert_crop(portrait.crop(), 0., 0.5, 1.);
    }

    #[test]
    fn four_times_zoom_keeps_the_center_and_quarters_the_size() {
        let mut landscape = frame(400, 200);
        landscape.set_zoom(4.);
        assert_eq!(landscape.zoom(), 4.);
        // 裁剪框边长 50px，居中于 (200, 100)：left = 175、top = 75。
        assert_crop(landscape.crop(), 175. / 400., 75. / 200., 0.25);

        let mut portrait = frame(200, 400);
        portrait.set_zoom(4.);
        assert_crop(portrait.crop(), 75. / 200., 175. / 400., 0.25);
    }

    #[test]
    fn zooming_out_reclamps_a_panned_frame() {
        let mut frame = frame(400, 200);
        frame.set_zoom(4.);
        frame.pan_to(-99999., -99999.);
        assert_covers_viewport(&frame);
        // 4× 贴右下角：裁剪框 50px，左 350、上 150。
        assert_crop(frame.crop(), 350. / 400., 150. / 200., 0.25);
        frame.set_zoom(1.);
        assert_covers_viewport(&frame);
        let crop = frame.crop();
        assert_close(crop.size, 1.);
        assert!(crop.x >= 0. && crop.x + 0.5 <= 1. + EPS);
        assert_close(crop.y, 0.);
    }

    #[test]
    fn zoom_is_limited_and_ignores_non_finite_values() {
        let mut frame = frame(300, 300);
        frame.set_zoom(10.);
        assert_eq!(frame.zoom(), ZOOM_MAX);
        frame.set_zoom(0.1);
        assert_eq!(frame.zoom(), ZOOM_MIN);
        frame.set_zoom(2.);
        frame.set_zoom(f32::NAN);
        frame.set_zoom(f32::INFINITY);
        assert_eq!(frame.zoom(), 2.);
        frame.zoom_by(100.);
        assert_eq!(frame.zoom(), ZOOM_MAX);
    }

    #[test]
    fn every_reachable_frame_yields_a_valid_crop() {
        let sizes = [
            (400, 200),
            (200, 400),
            (1000, 1000),
            (8192, 100),
            (100, 8192),
            (3, 7),
            (1, 1),
        ];
        let zooms = [1., 1.01, 1.7, 2.5, 3.99, 4.];
        let pans = [-1e9, -137.3, -1., 0., 1., 42.5, 1e9];
        for (width, height) in sizes {
            let short = f64::from(width.min(height));
            for zoom in zooms {
                for pan_x in pans {
                    for pan_y in pans {
                        let mut frame = frame(width, height);
                        frame.set_zoom(zoom);
                        frame.pan_to(pan_x, pan_y);
                        assert_covers_viewport(&frame);
                        let crop = frame.crop();
                        assert!((0. ..1.).contains(&crop.x), "{width}x{height} {crop:?}");
                        assert!((0. ..1.).contains(&crop.y), "{width}x{height} {crop:?}");
                        assert!(crop.size > 0. && crop.size <= 1.);
                        assert!(
                            crop.x + crop.size * short / f64::from(width) <= 1. + EPS,
                            "{width}x{height} {crop:?}"
                        );
                        assert!(
                            crop.y + crop.size * short / f64::from(height) <= 1. + EPS,
                            "{width}x{height} {crop:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn preview_keeps_the_aspect_ratio_within_the_limit() {
        assert_eq!(preview_size(4000, 3000, 1024), (1024, 768));
        assert_eq!(preview_size(3000, 4000, 1024), (768, 1024));
        assert_eq!(preview_size(1024, 512, 1024), (1024, 512));
        assert_eq!(preview_size(90, 40, 1024), (90, 40));
        assert_eq!(preview_size(8192, 1, 1024), (1024, 1));
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        PngEncoder::new(&mut bytes)
            .write_image(
                RgbaImage::new(width, height).as_raw(),
                width,
                height,
                ExtendedColorType::Rgba8,
            )
            .expect("encode png");
        bytes
    }

    /// 带 EXIF `Orientation` 的 JPEG：APP1 紧跟在 SOI 之后。
    fn jpeg_with_orientation(width: u32, height: u32, orientation: u16) -> Vec<u8> {
        let mut jpeg = Vec::new();
        JpegEncoder::new(&mut jpeg)
            .write_image(
                &vec![128; (width * height * 3) as usize],
                width,
                height,
                ExtendedColorType::Rgb8,
            )
            .expect("encode jpeg");
        let mut exif = b"Exif\0\0MM\0\x2a\0\0\0\x08".to_vec();
        exif.extend_from_slice(&[0, 1, 0x01, 0x12, 0, 3, 0, 0, 0, 1]);
        exif.extend_from_slice(&orientation.to_be_bytes());
        exif.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
        out.extend_from_slice(
            &u16::try_from(exif.len() + 2)
                .expect("exif fits")
                .to_be_bytes(),
        );
        out.extend_from_slice(&exif);
        out.extend_from_slice(&jpeg[2..]);
        out
    }

    #[test]
    fn prepare_reports_dimensions_and_a_bounded_png_preview() {
        let bytes = png(2048, 1024);
        let source = prepare(&bytes).expect("decodes");
        assert_eq!((source.width.get(), source.height.get()), (2048, 1024));
        assert_eq!(source.data, STANDARD.encode(&bytes));
        assert_eq!(source.preview.format, ImageFormat::Png);
        let preview = image::load_from_memory(&source.preview.bytes).expect("preview decodes");
        assert_eq!((preview.width(), preview.height()), (1024, 512));
    }

    #[test]
    fn small_sources_keep_their_original_preview_size() {
        let source = prepare(&png(90, 40)).expect("decodes");
        let preview = image::load_from_memory(&source.preview.bytes).expect("preview decodes");
        assert_eq!((preview.width(), preview.height()), (90, 40));
    }

    #[test]
    fn exif_orientation_swaps_the_reported_dimensions() {
        let upright = prepare(&jpeg_with_orientation(64, 32, 1)).expect("decodes");
        assert_eq!((upright.width.get(), upright.height.get()), (64, 32));
        let rotated = prepare(&jpeg_with_orientation(64, 32, 6)).expect("decodes");
        assert_eq!((rotated.width.get(), rotated.height.get()), (32, 64));
        let preview = image::load_from_memory(&rotated.preview.bytes).expect("preview decodes");
        assert_eq!((preview.width(), preview.height()), (32, 64));
    }

    #[test]
    fn undecodable_bytes_are_invalid_whatever_the_name() {
        for bytes in [
            &b""[..],
            b"<html>not an image</html>",
            b"\x89PNG\r\n\x1a\ntruncated",
        ] {
            let error = prepare(bytes).err().expect("rejected");
            assert_eq!(classify(&error), Failure::Invalid);
        }
    }
}
