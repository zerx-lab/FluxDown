//! 主窗口背景图片的宿主侧加载：解码、缩放、预模糊，再交给主题层绘制。
//!
//! 偏好（设备本地，见 `fluxdown_ui_theme::BACKDROP_*_KEY`）变化时只在「期望图片」
//! （路径 + 模糊半径）变化时重新加载；加载在后台线程完成，前台只做一次替换。
//! 期间又换了图片，旧结果按代数丢弃。

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fluxdown_ui_theme::{BackdropPreferences, set_backdrop_image};
use gpui::{App, AppContext as _, Global, RenderImage};
use image::imageops::{self, FilterType};
use image::{Frame, ImageDecoder as _, ImageReader, RgbaImage};
use serde_json::Value;

/// 背景图片文件大小上限；更大的文件不读入内存。
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// 解码后的最长边界（超出按比例缩小，从不放大）。
const MAX_WIDTH: u32 = 2560;
const MAX_HEIGHT: u32 = 1600;
/// 模糊半径的基准宽度：偏好里的 px 按 1920px 宽计。
const BLUR_REFERENCE_WIDTH: f32 = 1920.;

/// 背景图片加载失败。
#[derive(Debug, thiserror::Error)]
pub(crate) enum BackdropError {
    #[error("cannot read image file: {0}")]
    Read(#[from] io::Error),
    #[error("image file is {size} bytes, larger than the {limit} byte limit")]
    TooLarge { size: u64, limit: u64 },
    #[error("cannot decode image: {0}")]
    Decode(#[from] image::ImageError),
}

/// 最近一次请求的背景图片与代数（应用私有全局）。
#[derive(Default)]
struct BackdropLoader {
    requested: Option<(String, u8)>,
    generation: u64,
}

impl Global for BackdropLoader {}

/// 把偏好投影到背景图片：期望图片不变则什么都不做。
pub(crate) fn apply_preference(values: &BTreeMap<String, Value>, cx: &mut App) {
    let preferences = BackdropPreferences::from_values(values);
    let wanted = preferences
        .wanted_image()
        .map(|path| (path.to_owned(), preferences.image_blur));
    let loader = cx.default_global::<BackdropLoader>();
    if loader.requested == wanted {
        return;
    }
    loader.requested.clone_from(&wanted);
    loader.generation += 1;
    let generation = loader.generation;
    let Some((path, blur)) = wanted else {
        set_backdrop_image(None, cx);
        return;
    };

    let path = PathBuf::from(path);
    let task = {
        let path = path.clone();
        cx.background_spawn(async move { load_backdrop(&path, blur) })
    };
    cx.spawn(async move |cx| {
        let result = task.await;
        cx.update(|cx| {
            if cx.default_global::<BackdropLoader>().generation != generation {
                return;
            }
            match result {
                Ok(image) => set_backdrop_image(Some(Arc::new(image)), cx),
                Err(error) => {
                    log::warn!("[backdrop] cannot load {}: {error}", path.display());
                    set_backdrop_image(None, cx);
                }
            }
        });
    })
    .detach();
}

/// 读取、解码并预处理背景图片（BGRA，已按需缩小与模糊）。
pub(crate) fn load_backdrop(path: &Path, blur: u8) -> Result<RenderImage, BackdropError> {
    load_limited(path, blur, MAX_FILE_BYTES)
}

fn load_limited(path: &Path, blur: u8, max_bytes: u64) -> Result<RenderImage, BackdropError> {
    let size = std::fs::metadata(path)?.len();
    if size > max_bytes {
        return Err(BackdropError::TooLarge {
            size,
            limit: max_bytes,
        });
    }
    let mut decoder = ImageReader::open(path)?
        .with_guessed_format()?
        .into_decoder()?;
    let orientation = decoder.orientation()?;
    let mut decoded = image::DynamicImage::from_decoder(decoder)?;
    decoded.apply_orientation(orientation);
    let mut pixels = prepare(decoded.into_rgba8(), blur);
    swap_red_blue(&mut pixels);
    Ok(RenderImage::new(vec![Frame::new(pixels)]))
}

/// 缩小到界限内；有模糊时再缩小一半（模糊后细节本就丢失）并模糊。
fn prepare(image: RgbaImage, blur: u8) -> RgbaImage {
    let (width, height) = fit_within(image.width(), image.height(), MAX_WIDTH, MAX_HEIGHT);
    let mut image = resize_to(image, width, height);
    if blur == 0 {
        return image;
    }
    image = resize_to(image, (width / 2).max(1), (height / 2).max(1));
    let sigma = (f32::from(blur) * image.width() as f32 / BLUR_REFERENCE_WIDTH).max(0.5);
    imageops::fast_blur(&image, sigma)
}

fn resize_to(image: RgbaImage, width: u32, height: u32) -> RgbaImage {
    if image.dimensions() == (width, height) {
        image
    } else {
        imageops::resize(&image, width, height, FilterType::Triangle)
    }
}

/// 等比缩小到 `max_width × max_height` 内；已在界限内则原样返回（从不放大）。
fn fit_within(width: u32, height: u32, max_width: u32, max_height: u32) -> (u32, u32) {
    if width <= max_width && height <= max_height {
        return (width, height);
    }
    let scale = (max_width as f32 / width as f32).min(max_height as f32 / height as f32);
    let scaled = |side: u32| ((side as f32 * scale).round() as u32).clamp(1, u32::MAX);
    (scaled(width).min(max_width), scaled(height).min(max_height))
}

/// RGBA → BGRA（与 gpui 自带解码路径一致）。
fn swap_red_blue(image: &mut RgbaImage) {
    for pixel in image.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::sync::atomic::{AtomicU32, Ordering};

    use image::Rgba;

    use super::*;

    type TestResult = Result<(), Box<dyn Error>>;

    /// 退出作用域时删除的临时文件。
    struct TempFile(PathBuf);

    impl TempFile {
        fn new(extension: &str) -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            Self(std::env::temp_dir().join(format!(
                "fluxdown-backdrop-test-{}-{}.{extension}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            )))
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            if let Err(error) = std::fs::remove_file(&self.0) {
                log::debug!("temp file cleanup failed: {error}");
            }
        }
    }

    fn write_png(width: u32, height: u32, pixel: Rgba<u8>) -> Result<TempFile, Box<dyn Error>> {
        let file = TempFile::new("png");
        RgbaImage::from_pixel(width, height, pixel)
            .save_with_format(&file.0, image::ImageFormat::Png)?;
        Ok(file)
    }

    #[test]
    fn swap_red_blue_exchanges_channels_only() {
        let mut image = RgbaImage::from_pixel(2, 1, Rgba([10, 20, 30, 40]));
        swap_red_blue(&mut image);
        assert_eq!(image.get_pixel(0, 0), &Rgba([30, 20, 10, 40]));
        assert_eq!(image.get_pixel(1, 0), &Rgba([30, 20, 10, 40]));
    }

    #[test]
    fn fit_within_shrinks_proportionally_and_never_upscales() {
        assert_eq!(fit_within(100, 50, 2560, 1600), (100, 50));
        assert_eq!(fit_within(2560, 1600, 2560, 1600), (2560, 1600));
        assert_eq!(fit_within(5120, 3200, 2560, 1600), (2560, 1600));
        // 受宽度限制。
        assert_eq!(fit_within(5120, 1000, 2560, 1600), (2560, 500));
        // 受高度限制。
        assert_eq!(fit_within(1000, 3200, 2560, 1600), (500, 1600));
        // 极端长条图至少保留 1px。
        assert_eq!(fit_within(100_000, 10, 2560, 1600), (2560, 1));
    }

    #[test]
    fn oversized_file_is_rejected_before_decoding() -> TestResult {
        let file = write_png(4, 4, Rgba([1, 2, 3, 255]))?;
        let size = std::fs::metadata(&file.0)?.len();
        match load_limited(&file.0, 0, size - 1) {
            Err(BackdropError::TooLarge { size: found, limit }) => {
                assert_eq!(found, size);
                assert_eq!(limit, size - 1);
            }
            other => return Err(format!("expected TooLarge, got {other:?}").into()),
        }
        assert!(load_limited(&file.0, 0, size).is_ok());
        Ok(())
    }

    #[test]
    fn missing_file_is_a_read_error() {
        let file = TempFile::new("png");
        assert!(matches!(
            load_backdrop(&file.0, 0),
            Err(BackdropError::Read(_))
        ));
    }

    #[test]
    fn undecodable_file_is_a_decode_error() -> TestResult {
        let file = TempFile::new("png");
        std::fs::write(&file.0, b"not an image")?;
        assert!(matches!(
            load_backdrop(&file.0, 0),
            Err(BackdropError::Decode(_))
        ));
        Ok(())
    }

    #[test]
    fn png_decodes_to_bgra_at_original_size() -> TestResult {
        let file = write_png(3, 2, Rgba([200, 100, 50, 255]))?;
        let image = load_backdrop(&file.0, 0)?;
        let size = image.size(0);
        assert_eq!((size.width.0, size.height.0), (3, 2));
        let bytes = image.as_bytes(0).ok_or("missing frame bytes")?;
        assert_eq!(&bytes[..4], &[50, 100, 200, 255]);
        Ok(())
    }

    #[test]
    fn blur_halves_working_size_and_keeps_flat_color() -> TestResult {
        let file = write_png(40, 20, Rgba([90, 90, 90, 255]))?;
        let sharp = load_backdrop(&file.0, 0)?;
        let blurred = load_backdrop(&file.0, 8)?;
        assert_eq!((sharp.size(0).width.0, sharp.size(0).height.0), (40, 20));
        assert_eq!(
            (blurred.size(0).width.0, blurred.size(0).height.0),
            (20, 10)
        );
        let bytes = blurred.as_bytes(0).ok_or("missing frame bytes")?;
        assert!(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| px[..3].iter().all(|c| c.abs_diff(90) <= 1))
        );
        Ok(())
    }

    #[test]
    fn large_image_is_downscaled_within_bounds() {
        let prepared = prepare(RgbaImage::new(5120, 1600), 0);
        assert_eq!(prepared.dimensions(), (2560, 800));
    }
}
