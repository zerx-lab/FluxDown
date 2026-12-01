//! 账户头像：把用户选的图片规范化成小图再上传（FluxCloud 只收 PNG / JPEG 且 ≤ 1 MiB），
//! 并把 FluxCloud 下发的相对头像地址解析成客户端可直接加载的绝对 URL。
//!
//! 规范化统一放在 agent：GPUI、Web、Android、iOS 只交原图字节与可选裁剪区域，
//! 摆正 / 裁切 / 缩放 / 编码只有这一份实现。输出由像素重新编码，源文件里的元数据、
//! 附加数据（拼接在图片后的压缩包等）一律不会带出去；按内容而非扩展名识别格式。

use std::io::Cursor;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxdown_protocol::{AVATAR_SOURCE_MAX_BYTES, AvatarCrop, CloudUser};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::imageops::{self, FilterType};
use image::{ColorType, DynamicImage, ImageDecoder as _, ImageEncoder, ImageReader, Limits};

/// 规范化后的边长上限（像素）；更小的源图保持原尺寸，不放大。
pub(crate) const AVATAR_SIZE: u32 = 256;
/// 源图边长上限（像素）。
const MAX_SOURCE_DIMENSION: u32 = 8192;
/// 解码时允许的最大内存分配（8192² RGBA = 256 MiB，留出解码器的中间缓冲）。
const MAX_DECODE_ALLOC: u64 = 512 * 1024 * 1024;
/// 不透明头像的 JPEG 质量：256² 约 20–40 KB，比 PNG 小一个量级。
const JPEG_QUALITY: u8 = 85;

#[derive(Debug, thiserror::Error)]
pub(crate) enum AvatarError {
    #[error("avatar data is not valid base64: {0}")]
    Base64(#[from] base64::DecodeError),
    #[error("avatar image exceeds {AVATAR_SOURCE_MAX_BYTES} bytes")]
    TooLarge,
    #[error("avatar crop is out of range")]
    Crop,
    #[error("avatar image is empty or has zero dimensions")]
    Empty,
    #[error("could not process avatar image: {0}")]
    Image(#[from] image::ImageError),
}

/// 待上传的规范化头像。
#[derive(Debug)]
pub(crate) struct Avatar {
    pub bytes: Vec<u8>,
    pub content_type: &'static str,
}

/// 解出 `agent.profile.setAvatar` 的 base64 原图；按编码长度先挡住超大输入，不为它分配内存。
pub(crate) fn decode_param(data: &str) -> Result<Vec<u8>, AvatarError> {
    let data = data.trim();
    if data.len() > AVATAR_SOURCE_MAX_BYTES.div_ceil(3) * 4 {
        return Err(AvatarError::TooLarge);
    }
    let bytes = STANDARD.decode(data)?;
    if bytes.is_empty() {
        return Err(AvatarError::Empty);
    }
    if bytes.len() > AVATAR_SOURCE_MAX_BYTES {
        return Err(AvatarError::TooLarge);
    }
    Ok(bytes)
}

/// 按内容识别格式解码（png / jpeg / webp / gif 首帧 / bmp），按 EXIF 方向摆正，裁出 `crop`
/// （缺省居中最大正方形），缩到不超过 [`AVATAR_SIZE`]；有透明像素编码为 PNG，否则 JPEG。
pub(crate) fn normalize(source: &[u8], crop: Option<AvatarCrop>) -> Result<Avatar, AvatarError> {
    if crop.is_some_and(|crop| !crop_in_range(crop)) {
        return Err(AvatarError::Crop);
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SOURCE_DIMENSION);
    limits.max_image_height = Some(MAX_SOURCE_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    let mut reader = ImageReader::new(Cursor::new(source))
        .with_guessed_format()
        .map_err(image::ImageError::IoError)?;
    reader.limits(limits);
    let mut decoder = reader.into_decoder()?;
    let orientation = decoder.orientation()?;
    let mut decoded = DynamicImage::from_decoder(decoder)?;
    decoded.apply_orientation(orientation);
    let decoded = decoded.into_rgba8();
    let (width, height) = decoded.dimensions();
    if width == 0 || height == 0 {
        return Err(AvatarError::Empty);
    }
    let (left, top, side) = crop_rect(width, height, crop);
    let square = if side == width && side == height {
        decoded
    } else {
        imageops::crop_imm(&decoded, left, top, side, side).to_image()
    };
    let target = side.min(AVATAR_SIZE);
    let sized = if side == target {
        square
    } else {
        imageops::resize(&square, target, target, FilterType::Lanczos3)
    };
    if sized.pixels().any(|pixel| pixel.0[3] != u8::MAX) {
        let mut bytes = Vec::new();
        PngEncoder::new(&mut bytes).write_image(
            sized.as_raw(),
            target,
            target,
            ColorType::Rgba8.into(),
        )?;
        return Ok(Avatar {
            bytes,
            content_type: "image/png",
        });
    }
    let rgb = DynamicImage::ImageRgba8(sized).into_rgb8();
    let mut bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut bytes, JPEG_QUALITY).write_image(
        rgb.as_raw(),
        target,
        target,
        ColorType::Rgb8.into(),
    )?;
    Ok(Avatar {
        bytes,
        content_type: "image/jpeg",
    })
}

/// 裁剪区域的取值范围（见 [`AvatarCrop`]）。
fn crop_in_range(crop: AvatarCrop) -> bool {
    (0.0..1.0).contains(&crop.x)
        && (0.0..1.0).contains(&crop.y)
        && crop.size > 0.0
        && crop.size <= 1.0
}

/// 把裁剪区域换算成像素 `(left, top, side)` 并夹回图内；`None` 居中裁出最大正方形（cover）。
/// 调用方保证 `width`、`height` 非零，`crop` 已过 [`crop_in_range`]。
fn crop_rect(width: u32, height: u32, crop: Option<AvatarCrop>) -> (u32, u32, u32) {
    let short = width.min(height);
    let Some(crop) = crop else {
        return ((width - short) / 2, (height - short) / 2, short);
    };
    // 取值已限定在 [0, 1] 内，乘以 u32 边长后仍在 u32 范围，`as` 不会截断或丢符号。
    let side = ((crop.size * f64::from(short)).round() as u32).clamp(1, short);
    let left = ((crop.x * f64::from(width)).round() as u32).min(width - side);
    let top = ((crop.y * f64::from(height)).round() as u32).min(height - side);
    (left, top, side)
}

/// 把用户资料里的头像地址解析成绝对 URL（就地修改）。
pub(crate) fn resolve_user(base_url: &str, user: &mut CloudUser) {
    user.avatar_url = user
        .avatar_url
        .take()
        .and_then(|url| resolve_url(base_url, &url));
}

/// 原样透传给客户端的 FluxCloud 用户 JSON（顶层平铺的 `avatarUrl`）同样解析成绝对 URL。
pub(crate) fn resolve_value(base_url: &str, value: &mut serde_json::Value) {
    let Some(slot) = value.get_mut("avatarUrl") else {
        return;
    };
    *slot = slot
        .as_str()
        .and_then(|url| resolve_url(base_url, url))
        .map_or(serde_json::Value::Null, serde_json::Value::String);
}

/// FluxCloud 下发相对路径（`/api/v1/avatars/...`），按服务地址补全；已是 http(s) 绝对地址原样保留；
/// 其它形态（空串、协议相对 `//host`、其它 scheme）视为无头像，不把不可信地址交给客户端加载。
fn resolve_url(base_url: &str, url: &str) -> Option<String> {
    let url = url.trim();
    if url.starts_with("https://") || url.starts_with("http://") {
        return Some(url.to_owned());
    }
    if url.starts_with('/') && !url.starts_with("//") {
        return Some(format!("{}{url}", base_url.trim_end_matches('/')));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    fn encode_png(image: &RgbaImage) -> Vec<u8> {
        let mut out = Vec::new();
        PngEncoder::new(&mut out)
            .write_image(
                image.as_raw(),
                image.width(),
                image.height(),
                ColorType::Rgba8.into(),
            )
            .expect("encode");
        out
    }

    fn decode(avatar: &Avatar) -> RgbaImage {
        image::load_from_memory(&avatar.bytes)
            .expect("decode")
            .into_rgba8()
    }

    #[test]
    fn wide_opaque_image_is_center_cropped_and_downscaled_to_jpeg() {
        // 左右各 100 px 红边，中间 400 px 蓝：居中裁出的正方形应全蓝。
        let mut source = RgbaImage::from_pixel(600, 400, Rgba([0, 0, 255, 255]));
        for (x, _, pixel) in source.enumerate_pixels_mut() {
            if !(100..500).contains(&x) {
                *pixel = Rgba([255, 0, 0, 255]);
            }
        }
        let avatar = normalize(&encode_png(&source), None).expect("normalize");
        assert_eq!(avatar.content_type, "image/jpeg");
        assert!(avatar.bytes.starts_with(&[0xFF, 0xD8, 0xFF]));
        let out = decode(&avatar);
        assert_eq!(out.dimensions(), (AVATAR_SIZE, AVATAR_SIZE));
        for pixel in [out.get_pixel(0, 128), out.get_pixel(255, 128)] {
            assert!(pixel.0[2] > 200 && pixel.0[0] < 60, "edge pixel {pixel:?}");
        }
    }

    #[test]
    fn transparent_image_stays_png_and_small_images_are_not_upscaled() {
        let source = RgbaImage::from_pixel(40, 64, Rgba([10, 20, 30, 0]));
        let avatar = normalize(&encode_png(&source), None).expect("normalize");
        assert_eq!(avatar.content_type, "image/png");
        assert_eq!(decode(&avatar).dimensions(), (40, 40));
    }

    #[test]
    fn garbage_and_oversized_inputs_are_rejected() {
        assert!(matches!(
            normalize(b"<svg xmlns='http://www.w3.org/2000/svg'/>", None),
            Err(AvatarError::Image(_))
        ));
        // 改了后缀的压缩包：按内容识别，扩展名不参与判断。
        assert!(matches!(
            normalize(b"PK\x03\x04\x14\x00\x00\x00\x08\x00fake.zip", None),
            Err(AvatarError::Image(_))
        ));
        assert!(matches!(decode_param(""), Err(AvatarError::Empty)));
        assert!(matches!(
            decode_param("not base64!"),
            Err(AvatarError::Base64(_))
        ));
        let oversized = STANDARD.encode(vec![0_u8; AVATAR_SOURCE_MAX_BYTES + 1]);
        assert!(matches!(
            decode_param(&oversized),
            Err(AvatarError::TooLarge)
        ));
        let at_limit = STANDARD.encode(vec![0_u8; AVATAR_SOURCE_MAX_BYTES]);
        assert_eq!(
            decode_param(&at_limit).expect("at limit").len(),
            AVATAR_SOURCE_MAX_BYTES
        );
    }

    #[test]
    fn chosen_crop_region_is_used_and_out_of_range_crops_are_rejected() {
        // 400×200：左半红、右半蓝。裁右侧 100 px 见方的区域应全蓝。
        let mut source = RgbaImage::from_pixel(400, 200, Rgba([0, 0, 255, 255]));
        for (x, _, pixel) in source.enumerate_pixels_mut() {
            if x < 200 {
                *pixel = Rgba([255, 0, 0, 255]);
            }
        }
        let png = encode_png(&source);
        let crop = AvatarCrop {
            x: 0.7,
            y: 0.25,
            size: 0.5,
        };
        let out = decode(&normalize(&png, Some(crop)).expect("crop"));
        assert_eq!(out.dimensions(), (100, 100));
        for pixel in [out.get_pixel(0, 0), out.get_pixel(99, 99)] {
            assert!(pixel.0[2] > 200 && pixel.0[0] < 60, "pixel {pixel:?}");
        }
        // 越过右下边界的区域被夹回图内，而不是报错或越界读。
        let edge = AvatarCrop {
            x: 0.99,
            y: 0.99,
            size: 1.0,
        };
        assert_eq!(crop_rect(400, 200, Some(edge)), (200, 0, 200));
        for bad in [
            AvatarCrop {
                x: -0.1,
                y: 0.0,
                size: 0.5,
            },
            AvatarCrop {
                x: 0.0,
                y: 1.0,
                size: 0.5,
            },
            AvatarCrop {
                x: 0.0,
                y: 0.0,
                size: 0.0,
            },
            AvatarCrop {
                x: 0.0,
                y: 0.0,
                size: 1.01,
            },
            AvatarCrop {
                x: f64::NAN,
                y: 0.0,
                size: 0.5,
            },
            AvatarCrop {
                x: 0.0,
                y: 0.0,
                size: f64::INFINITY,
            },
        ] {
            assert!(
                matches!(normalize(&png, Some(bad)), Err(AvatarError::Crop)),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn exif_orientation_is_applied_before_cropping() {
        // 存储为 200×100 的 JPEG，EXIF Orientation = 6（顺时针转 90°）→ 摆正后 100×200。
        // 存储时左半红、右半蓝；摆正后上半红、下半蓝，裁顶部正方形应为红。
        let mut stored = image::RgbImage::from_pixel(200, 100, image::Rgb([0, 0, 255]));
        for (x, _, pixel) in stored.enumerate_pixels_mut() {
            if x < 100 {
                *pixel = image::Rgb([255, 0, 0]);
            }
        }
        let tiff: Vec<u8> = [
            b"II*\0".as_slice(),
            &8_u32.to_le_bytes(),
            &1_u16.to_le_bytes(),
            &0x0112_u16.to_le_bytes(),
            &3_u16.to_le_bytes(),
            &1_u32.to_le_bytes(),
            &6_u16.to_le_bytes(),
            &[0, 0],
            &0_u32.to_le_bytes(),
        ]
        .concat();
        let mut jpeg = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut jpeg, 95);
        encoder.set_exif_metadata(tiff).expect("exif");
        encoder
            .write_image(stored.as_raw(), 200, 100, ColorType::Rgb8.into())
            .expect("encode");
        let top = AvatarCrop {
            x: 0.0,
            y: 0.0,
            size: 1.0,
        };
        let out = decode(&normalize(&jpeg, Some(top)).expect("normalize"));
        assert_eq!(out.dimensions(), (100, 100));
        let pixel = out.get_pixel(50, 50);
        assert!(pixel.0[0] > 200 && pixel.0[2] < 60, "pixel {pixel:?}");
    }

    #[test]
    fn data_appended_after_the_image_never_reaches_the_upload() {
        // 图片 + 拼接的压缩包（polyglot）：输出由像素重新编码，载荷与 EXIF 都不会带出去。
        let source = RgbaImage::from_pixel(64, 64, Rgba([10, 200, 30, 255]));
        let payload = b"PK\x03\x04SECRET-PAYLOAD-0123456789";
        let mut polyglot = encode_png(&source);
        polyglot.extend_from_slice(payload);
        let avatar = normalize(&polyglot, None).expect("normalize");
        assert!(
            !avatar
                .bytes
                .windows(payload.len())
                .any(|window| window == payload)
        );
        assert!(!avatar.bytes.windows(4).any(|window| window == b"Exif"));
    }

    #[test]
    fn avatar_urls_resolve_against_the_cloud_base() {
        let base = "https://cloud.fluxdown.com";
        assert_eq!(
            resolve_url(base, "/api/v1/avatars/u1/0123456789abcdef.png").as_deref(),
            Some("https://cloud.fluxdown.com/api/v1/avatars/u1/0123456789abcdef.png")
        );
        assert_eq!(
            resolve_url("http://127.0.0.1:8080/", "/a.png").as_deref(),
            Some("http://127.0.0.1:8080/a.png")
        );
        assert_eq!(
            resolve_url(base, "https://cdn.example.com/a.png").as_deref(),
            Some("https://cdn.example.com/a.png")
        );
        for rejected in [
            "",
            "  ",
            "//evil.example/a.png",
            "javascript:alert(1)",
            "a.png",
        ] {
            assert_eq!(resolve_url(base, rejected), None, "{rejected:?}");
        }

        let mut value = serde_json::json!({ "id": "u1", "avatarUrl": "/x.png" });
        resolve_value(base, &mut value);
        assert_eq!(value["avatarUrl"], "https://cloud.fluxdown.com/x.png");
        let mut bad = serde_json::json!({ "avatarUrl": 7 });
        resolve_value(base, &mut bad);
        assert!(bad["avatarUrl"].is_null());
        let mut absent = serde_json::json!({ "id": "u1" });
        resolve_value(base, &mut absent);
        assert!(absent.get("avatarUrl").is_none());
    }
}
