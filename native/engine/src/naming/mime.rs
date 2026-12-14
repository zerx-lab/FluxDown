//! MIME ↔ 扩展名：`Content-Type` 到扩展名的映射，以及「名字是否已有像样的扩展名」
//! 「是否脚本端点名」两个判定。

/// MIME type → common extension mapping for when there is no filename.
pub fn mime_to_ext(content_type: &str) -> Option<&'static str> {
    let ct = content_type.split(';').next().unwrap_or("").trim();
    match ct {
        "application/pdf" => Some("pdf"),
        "application/zip" => Some("zip"),
        "application/x-gzip" | "application/gzip" => Some("gz"),
        "application/x-tar" => Some("tar"),
        "application/x-bzip2" => Some("bz2"),
        "application/x-xz" => Some("xz"),
        "application/x-7z-compressed" => Some("7z"),
        "application/x-rar-compressed" | "application/vnd.rar" => Some("rar"),
        "application/json" => Some("json"),
        "application/xml" | "text/xml" => Some("xml"),
        "application/javascript" | "text/javascript" => Some("js"),
        "application/wasm" => Some("wasm"),
        "application/octet-stream" => None, // generic binary
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => Some("xlsx"),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => Some("docx"),
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => Some("pptx"),
        "application/msword" => Some("doc"),
        "application/vnd.ms-excel" => Some("xls"),
        "application/vnd.ms-powerpoint" => Some("ppt"),
        "application/x-iso9660-image" => Some("iso"),
        "application/x-msdownload" | "application/x-dosexec" => Some("exe"),
        "application/vnd.android.package-archive" => Some("apk"),
        "application/java-archive" => Some("jar"),
        "application/x-shockwave-flash" => Some("swf"),
        "application/x-debian-package" => Some("deb"),
        "application/x-rpm" => Some("rpm"),
        "application/x-msi" => Some("msi"),
        "application/vnd.apple.installer+xml" => Some("pkg"),
        "text/html" => Some("html"),
        "text/css" => Some("css"),
        "text/csv" => Some("csv"),
        "text/plain" => Some("txt"),
        "image/jpeg" => Some("jpg"),
        "image/png" => Some("png"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        "image/svg+xml" => Some("svg"),
        "image/bmp" => Some("bmp"),
        "image/x-icon" | "image/vnd.microsoft.icon" => Some("ico"),
        "image/tiff" => Some("tiff"),
        "image/avif" => Some("avif"),
        "audio/mpeg" => Some("mp3"),
        "audio/ogg" => Some("ogg"),
        "audio/wav" | "audio/x-wav" => Some("wav"),
        "audio/flac" => Some("flac"),
        "audio/aac" => Some("aac"),
        "audio/mp4" | "audio/x-m4a" => Some("m4a"),
        "audio/webm" => Some("weba"),
        "video/mp4" => Some("mp4"),
        "video/webm" => Some("webm"),
        "video/x-matroska" => Some("mkv"),
        "video/x-msvideo" => Some("avi"),
        "video/quicktime" => Some("mov"),
        "video/x-flv" => Some("flv"),
        "video/mp2t" => Some("ts"),
        "video/3gpp" => Some("3gp"),
        "font/woff" => Some("woff"),
        "font/woff2" => Some("woff2"),
        "font/ttf" | "application/x-font-ttf" => Some("ttf"),
        "font/otf" => Some("otf"),
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::mime_to_ext;
    use crate::naming::{has_plausible_extension, is_script_endpoint_name};

    #[test]
    fn mime_to_ext_common_types() {
        assert_eq!(mime_to_ext("application/pdf"), Some("pdf"));
        assert_eq!(mime_to_ext("application/zip"), Some("zip"));
        assert_eq!(mime_to_ext("video/mp4"), Some("mp4"));
        assert_eq!(mime_to_ext("image/jpeg"), Some("jpg"));
    }

    #[test]
    fn mime_to_ext_with_charset_parameter() {
        // MIME type often comes with ";charset=utf-8"
        assert_eq!(mime_to_ext("text/html; charset=utf-8"), Some("html"));
    }

    #[test]
    fn mime_to_ext_unknown_and_generic_types() {
        assert_eq!(mime_to_ext("application/x-unknown-format"), None);
        assert_eq!(mime_to_ext("application/octet-stream"), None);
        assert_eq!(mime_to_ext("application/xhtml+xml"), None);
    }

    #[test]
    fn plausible_extension_rules() {
        assert!(has_plausible_extension("a.zip"));
        assert!(has_plausible_extension("a.tar.gz"));
        assert!(has_plausible_extension("v1.2"));
        assert!(!has_plausible_extension("abc"));
        assert!(!has_plausible_extension("abc."));
        assert!(!has_plausible_extension("a.中文"));
        assert!(!has_plausible_extension("a.verylongextension"));
    }

    #[test]
    fn script_endpoint_names() {
        for name in [
            "download.php",
            "get.ASP",
            "x.aspx",
            "a.jsp",
            "a.jspx",
            "a.cgi",
            "a.pl",
            "a.do",
            "a.action",
            "a.html",
            "a.HTM",
            "a.shtml",
        ] {
            assert!(is_script_endpoint_name(name), "{name}");
        }
        for name in ["a.zip", "a.php.zip", "download", "php", ""] {
            assert!(!is_script_endpoint_name(name), "{name}");
        }
    }
}
