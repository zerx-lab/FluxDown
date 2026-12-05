//! 插件提供的 ffmpeg 参数校验：插件 `flux.ffmpeg` / `flux.ffprobe` 与 `remux` 阶段声明式
//! `ffmpegArgs`（引擎代为执行）共用同一套规则。
//!
//! 封堵网络协议、越牢路径引用，以及能绕过路径检查的二级语法（tee 复用器、带引号 / 转义
//! 的滤镜值、从文件读取选项 / 列表的开关）；其余（滤镜 / 编码器 / 元数据…）近乎全量放行。
//! 文件引用一律相对工作目录（牢笼根）。

/// 参数条数上限。
pub(crate) const MAX_ARGS: usize = 512;
/// 单参数字节上限。
const MAX_ARG_LEN: usize = 8 * 1024;

/// 校验整组参数；失败返回给插件作者看的原因。
pub(crate) fn validate(args: &[String]) -> Result<(), String> {
    for a in args {
        if a.len() > MAX_ARG_LEN {
            return Err("ffmpeg 参数过长".to_string());
        }
        if a.contains('\0') {
            return Err("ffmpeg 参数含 NUL".to_string());
        }
        if let Some(reason) = arg_reject_reason(a) {
            return Err(format!("ffmpeg 参数 '{a}' 被拒: {reason}"));
        }
    }
    Ok(())
}

/// 单参数拒绝原因（`None` = 放行）。判定：绝对路径 / 盘符 / `..` / URL scheme /
/// 协议前缀 / 内嵌绝对路径 / tee 与读文件类开关。除法（`30000/1001`）、流选择器
/// （`0:a`/`-c:v`）、滤镜分隔（`scale=1280:720`）等合法语法均放行。
fn arg_reject_reason(a: &str) -> Option<&'static str> {
    if let Some(r) = option_reject_reason(a) {
        return Some(r);
    }
    if let Some(r) = path_reject_reason(a) {
        return Some(r);
    }
    // 滤镜语法允许用 `'`/`"`/`\` 转义包裹值（如 `movie='/abs'`、`C\:/x`），去掉
    // 转义后再判一次，避免引号挡住 `=/` 之类的字面模式。
    if a.contains(['\'', '"', '\\']) {
        let plain: String = a
            .chars()
            .filter(|c| !matches!(c, '\'' | '"' | '\\'))
            .collect();
        if let Some(r) = path_reject_reason(&plain) {
            return Some(r);
        }
    }
    None
}

/// tee 复用器（`|` 分隔的多输出可写任意路径）、协议白/黑名单覆盖、从文件读取
/// 选项值或 concat 的 `-safe`：这些开关本身即越牢手段，整体拒绝。
fn option_reject_reason(a: &str) -> Option<&'static str> {
    if a.eq_ignore_ascii_case("tee") {
        return Some("tee 复用器");
    }
    if a.starts_with("-/") {
        return Some("从文件读取选项值");
    }
    let name = a.strip_prefix('-')?;
    let name = name.split(':').next().unwrap_or(name);
    match name {
        "safe" => Some("-safe"),
        "protocol_whitelist" | "protocol_blacklist" => Some("协议白/黑名单覆盖"),
        "filter_script" | "filter_complex_script" => Some("从文件读取滤镜图"),
        _ => None,
    }
}

fn path_reject_reason(a: &str) -> Option<&'static str> {
    // 绝对路径 / 分隔符开头。
    if a.starts_with('/') || a.starts_with('\\') {
        return Some("绝对路径");
    }
    // Windows 盘符（X: 开头，含 UNC 前缀由上面的 `\` 覆盖）。
    let b = a.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        return Some("盘符路径");
    }
    // `..` 路径段（含内嵌 `foo/../bar`）。
    if a.split(['/', '\\']).any(|seg| seg == "..") {
        return Some(".. 越级");
    }
    // 显式 URL（http:// / file:// / rtmp:// …）。
    if a.contains("://") {
        return Some("URL scheme");
    }
    // 无 `//` 的协议前缀（file:/concat:/crypto:/data:/pipe:/subfile: …）：首个 `:`
    // 前缀是 ≥2 位、字母起头的合法 scheme 字符集时判为协议。`-c:v`（`-` 起头）、
    // `0:a`（数字/单字符）、`scale=…:…`（含 `=`）均不满足，放行。
    if let Some((scheme, _)) = a.split_once(':')
        && scheme.len() >= 2
        && scheme.as_bytes()[0].is_ascii_alphabetic()
        && scheme
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'.' || c == b'-')
    {
        return Some("协议前缀");
    }
    // 选项值内嵌的绝对路径（如 `subtitles=/etc/passwd`、`movie=C\:/x`）。
    if a.contains("=/") || a.contains("=\\") || a.contains(":/") || a.contains(":\\") {
        return Some("内嵌绝对路径");
    }
    // 滤镜/多输出语法的分段：任一段以绝对路径或盘符起头（`a.mkv|/abs`、`[v]/abs`）。
    for tok in a.split(['|', ',', ';', '[', ']']) {
        let tb = tok.as_bytes();
        if tok.starts_with('/') || tok.starts_with('\\') {
            return Some("内嵌绝对路径");
        }
        if tb.len() >= 2 && tb[1] == b':' && tb[0].is_ascii_alphabetic() {
            return Some("盘符路径");
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{arg_reject_reason, validate};

    #[test]
    fn accept_legit_syntax() {
        // 常见合法参数：滤镜/编码器/流选择器/除法/时间戳/相对文件名，均须放行。
        for a in [
            "-i",
            "video.ts",
            "-c",
            "copy",
            "out.mp4",
            "-vf",
            "scale=1280:720",
            "-r",
            "30000/1001",
            "-map",
            "0:a",
            "-c:v",
            "libx264",
            "-b:v",
            "2M",
            "-ss",
            "00:01:02",
            "-metadata:s:a:0",
            "title=x",
            "-vf",
            "setpts=0.5*PTS",
            "-filter_complex",
            "overlay=W-w:H-h",
            "sub.srt",
            "clip.audio.m4a",
            "-y",
        ] {
            assert!(
                arg_reject_reason(a).is_none(),
                "'{a}' should be accepted, got {:?}",
                arg_reject_reason(a)
            );
        }
    }

    #[test]
    fn reject_network_and_escape() {
        // 越牢路径 + 网络协议，须逐一拒绝。
        for a in [
            "/etc/passwd",
            "\\\\server\\share",
            "C:\\Windows\\system32",
            "../secret",
            "a/../../b",
            "http://evil.example/x",
            "https://evil/x",
            "file:/etc/passwd",
            "concat:a.ts|b.ts",
            "crypto:key",
            "subfile:,start,0,end,10,:in",
            "subtitles=/etc/passwd",
            "movie=C\\:/secret",
        ] {
            assert!(arg_reject_reason(a).is_some(), "'{a}' should be rejected");
        }
    }

    #[test]
    fn validate_rejects_nul_and_reports() {
        assert!(validate(&["ok.mp4".into()]).is_ok());
        assert!(validate(&["bad\0name".into()]).is_err());
        assert!(validate(&["/abs".into()]).is_err());
    }

    #[test]
    fn reject_tee_and_quoted_filter_paths() {
        for a in [
            "tee",
            "out.mkv|/abs/x",
            "[f=mp4]/abs/x",
            "movie='/abs/x'",
            "movie=C\\:/x",
            "subtitles=\"/abs/x\"",
            "-safe",
            "-protocol_whitelist",
            "-filter_script:v",
            "-filter_complex_script",
            "-/vf",
        ] {
            assert!(arg_reject_reason(a).is_some(), "'{a}' should be rejected");
        }
        // 相对路径的合法滤镜（含引号转义）不误伤。
        assert!(arg_reject_reason("subtitles='sub.srt'").is_none());
        assert!(arg_reject_reason("drawtext=text='hi there':x=10").is_none());
        assert!(arg_reject_reason("join=map=0.0-FL|1.0-FR").is_none());
    }
}
