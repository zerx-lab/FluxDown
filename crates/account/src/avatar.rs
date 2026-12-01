//! 账户头像：远程图片的缓存槽位、上传前的纯逻辑（体积预检 / 魔数识别）与错误文案映射。
//!
//! GPUI 的 `img(url)` 依赖应用级 HTTP 客户端，而本应用不配置它（默认空实现，永远加载失败），
//! 所以头像字节由 [`crate::AccountPort::fetch_avatar`] 取回，再以内存图片交给 `img`。

use std::io::Read as _;
use std::path::Path;
use std::sync::Arc;

use fluxdown_protocol::{
    AVATAR_SOURCE_MAX_BYTES, AgentSessionDto, ApplicationErrorCode, ErrorReason, RpcErrorData,
};
use fluxdown_ui_i18n::Translator;
use gpui::{Image, ImageFormat, SharedString};

use crate::errors::{ErrorContext, error_text};
use crate::{t, t_with};

/// 当前头像地址对应的加载状态。
pub(crate) enum AvatarState {
    Loading,
    Ready(Arc<Image>),
    Failed,
}

/// 头像缓存槽位：只保留当前会话头像地址这一份（地址按内容寻址，换头像即换地址）。
pub(crate) struct AvatarSlot {
    pub url: String,
    pub state: AvatarState,
}

/// 会话里已设置的头像地址；空串视为未设置。
pub(crate) fn avatar_url(session: &AgentSessionDto) -> Option<&str> {
    session
        .user
        .avatar_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
}

/// 是否显示「移除头像」入口。
pub(crate) fn can_remove(session: &AgentSessionDto) -> bool {
    avatar_url(session).is_some()
}

/// 按魔数识别云端头像的图片格式（云端只存 PNG / JPEG / WebP）。
pub(crate) fn sniff_format(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(ImageFormat::Png)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(ImageFormat::Jpeg)
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP".as_slice()) {
        Some(ImageFormat::Webp)
    } else {
        None
    }
}

/// 源图片是否超过 agent 接受的上限。
pub(crate) fn exceeds_source_limit(len: u64) -> bool {
    len > AVATAR_SOURCE_MAX_BYTES as u64
}

/// 读取用户选的图片；超过上限 / 空文件按「图片无效」处理，读盘失败按内部错误。
/// 阻塞 IO，须在后台线程调用。
pub(crate) fn read_source(path: &Path) -> Result<Vec<u8>, RpcErrorData> {
    let io_error = |error: std::io::Error| {
        log::warn!("read avatar source failed: {error:#}");
        RpcErrorData::new(ApplicationErrorCode::Internal, false)
    };
    let file = std::fs::File::open(path).map_err(io_error)?;
    let mut bytes = Vec::new();
    // 多读 1 字节即可判定超限，不必把超大文件整个读进内存。
    file.take(AVATAR_SOURCE_MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    if bytes.is_empty() || exceeds_source_limit(bytes.len() as u64) {
        return Err(invalid_error());
    }
    Ok(bytes)
}

/// 本地预检不通过时的错误（与 agent 的 `field = "data"` InvalidParams 同一类）。
pub(crate) fn invalid_error() -> RpcErrorData {
    RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)
}

/// 头像操作失败的分类。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Failure {
    /// 图片无法解码 / 过大 / base64 非法。
    Invalid,
    /// 云端对象存储未开启。
    Unavailable,
    Other,
}

pub(crate) fn classify(error: &RpcErrorData) -> Failure {
    if error.reason == Some(ErrorReason::StorageUnavailable) {
        Failure::Unavailable
    } else if error.reason.is_none() && error.code == ApplicationErrorCode::InvalidArgument {
        Failure::Invalid
    } else {
        Failure::Other
    }
}

pub(crate) fn failure_key(failure: Failure) -> &'static str {
    match failure {
        Failure::Invalid => "accountAvatarInvalid",
        Failure::Unavailable => "accountAvatarUnavailable",
        Failure::Other => "accountAvatarFailed",
    }
}

/// 失败提示文案；「其他」带上现有通用错误文案。
pub(crate) fn failure_text(translator: &Translator, error: &RpcErrorData) -> SharedString {
    let failure = classify(error);
    let key = failure_key(failure);
    match failure {
        Failure::Other => {
            let detail = error_text(translator, error, ErrorContext::General);
            t_with(translator, key, &[("error", detail.as_ref())])
        }
        Failure::Invalid | Failure::Unavailable => t(translator, key),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn session(avatar: serde_json::Value) -> AgentSessionDto {
        serde_json::from_value(json!({
            "user": {"id": "user", "email": "mail@example.test", "avatarUrl": avatar},
            "device": {"id": "device", "deviceId": "device", "name": "PC", "createdAt": "", "lastSeenAt": ""}
        }))
        .expect("valid session fixture")
    }

    #[test]
    fn remove_is_offered_only_with_a_non_blank_avatar() {
        assert!(can_remove(&session(json!("https://cloud.test/a.png"))));
        assert!(!can_remove(&session(json!(null))));
        assert!(!can_remove(&session(json!("  "))));
        assert_eq!(
            avatar_url(&session(json!(" https://cloud.test/a.png "))),
            Some("https://cloud.test/a.png")
        );
    }

    #[test]
    fn source_limit_is_inclusive() {
        let limit = AVATAR_SOURCE_MAX_BYTES as u64;
        assert!(!exceeds_source_limit(limit));
        assert!(exceeds_source_limit(limit + 1));
    }

    #[test]
    fn sniffs_cloud_avatar_formats_by_magic() {
        assert_eq!(
            sniff_format(b"\x89PNG\r\n\x1a\nrest"),
            Some(ImageFormat::Png)
        );
        assert_eq!(
            sniff_format(&[0xFF, 0xD8, 0xFF, 0xE0]),
            Some(ImageFormat::Jpeg)
        );
        assert_eq!(
            sniff_format(b"RIFF\x00\x00\x00\x00WEBPVP8 "),
            Some(ImageFormat::Webp)
        );
        assert_eq!(sniff_format(b"RIFF\x00\x00\x00\x00WAVEfmt "), None);
        assert_eq!(sniff_format(b"<html>"), None);
        assert_eq!(sniff_format(b""), None);
    }

    #[test]
    fn failures_map_to_contract_keys() {
        let invalid = RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false);
        assert_eq!(failure_key(classify(&invalid)), "accountAvatarInvalid");
        assert_eq!(classify(&invalid_error()), Failure::Invalid);
        let storage = RpcErrorData::new(ApplicationErrorCode::Unavailable, false)
            .with_reason(ErrorReason::StorageUnavailable);
        assert_eq!(failure_key(classify(&storage)), "accountAvatarUnavailable");
        // 带别的 reason 的 InvalidArgument 不是图片问题（如限频）。
        let limited = RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)
            .with_reason(ErrorReason::RateLimited);
        assert_eq!(failure_key(classify(&limited)), "accountAvatarFailed");
        let offline = RpcErrorData::new(ApplicationErrorCode::Unavailable, true);
        assert_eq!(failure_key(classify(&offline)), "accountAvatarFailed");
    }

    #[test]
    fn oversized_and_empty_files_are_invalid_before_upload() {
        let dir = std::env::temp_dir().join(format!("fluxdown-avatar-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let empty = dir.join("empty.png");
        std::fs::write(&empty, []).expect("write empty");
        assert_eq!(
            read_source(&empty).map_err(|e| classify(&e)),
            Err(Failure::Invalid)
        );
        let big = dir.join("big.png");
        std::fs::write(&big, vec![0u8; AVATAR_SOURCE_MAX_BYTES + 1]).expect("write big");
        assert_eq!(
            read_source(&big).map_err(|e| classify(&e)),
            Err(Failure::Invalid)
        );
        let ok = dir.join("ok.png");
        std::fs::write(&ok, b"foobar").expect("write ok");
        assert_eq!(read_source(&ok).as_deref(), Ok(b"foobar".as_slice()));
        assert_eq!(
            read_source(&dir.join("missing.png")).map_err(|e| classify(&e)),
            Err(Failure::Other)
        );
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }
}
