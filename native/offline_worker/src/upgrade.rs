//! 自升级：下载新版本、校验 sha256 与 ed25519 签名（签名对象是文件原始字节）、原子替换自身。
//!
//! 替换成功后由调用方退出进程，systemd（`Restart=always`）拉起新版本。

use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signature, VerifyingKey};
use futures_util::StreamExt as _;
use sha2::{Digest, Sha256};

use crate::ssrf::Policy;
use crate::wire::UpgradeOffer;

/// worker 可执行文件的体积上限，防止下载被无限放大。
const MAX_BINARY_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum UpgradeError {
    #[error("发布公钥无效: {0}")]
    PublicKey(String),
    #[error("下载失败: {0}")]
    Download(String),
    #[error("文件超过 {MAX_BINARY_BYTES} 字节上限")]
    TooLarge,
    #[error("sha256 不一致: 期望 {expected}，实际 {actual}")]
    DigestMismatch { expected: String, actual: String },
    #[error("签名无效: {0}")]
    Signature(String),
    #[error("安装失败: {0}")]
    Install(String),
}

/// 解析标准 base64 的 32 字节 ed25519 公钥。
///
/// # Errors
/// base64 无效、长度不是 32 字节或不是合法曲线点。
pub fn parse_release_pubkey(text: &str) -> Result<VerifyingKey, UpgradeError> {
    let raw = STANDARD
        .decode(text.trim())
        .map_err(|error| UpgradeError::PublicKey(error.to_string()))?;
    let bytes: [u8; 32] = raw
        .try_into()
        .map_err(|_| UpgradeError::PublicKey("公钥不是 32 字节".to_owned()))?;
    VerifyingKey::from_bytes(&bytes).map_err(|error| UpgradeError::PublicKey(error.to_string()))
}

/// 校验文件原始字节的 sha256（小写十六进制，忽略大小写比较）与 ed25519 签名（标准 base64）。
///
/// # Errors
/// 摘要不一致、签名不是 64 字节 / 验签失败。
pub fn verify_release(
    key: &VerifyingKey,
    bytes: &[u8],
    sha256_hex: &str,
    signature_b64: &str,
) -> Result<(), UpgradeError> {
    let actual = hex::encode(Sha256::digest(bytes));
    if !actual.eq_ignore_ascii_case(sha256_hex.trim()) {
        return Err(UpgradeError::DigestMismatch {
            expected: sha256_hex.trim().to_owned(),
            actual,
        });
    }
    let raw = STANDARD
        .decode(signature_b64.trim())
        .map_err(|error| UpgradeError::Signature(error.to_string()))?;
    let raw: [u8; 64] = raw
        .try_into()
        .map_err(|_| UpgradeError::Signature("签名不是 64 字节".to_owned()))?;
    key.verify_strict(bytes, &Signature::from_bytes(&raw))
        .map_err(|error| UpgradeError::Signature(error.to_string()))
}

/// 流式计算文件的 sha256（小写十六进制）。阻塞 IO：异步调用方放进 `spawn_blocking`。
///
/// # Errors
/// 文件打不开或读取失败。
pub fn file_sha256_hex(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)?;
    Ok(hex::encode(hasher.finalize()))
}

/// 把已校验的字节原子替换到 `target`（暂存文件与目标同目录，保证 rename 不跨文件系统）。
///
/// # Errors
/// 写入、设权限或改名失败。
pub fn install_verified(bytes: &[u8], target: &Path) -> Result<(), UpgradeError> {
    use std::io::Write as _;

    let staged = staged_path(target);
    let install =
        |source: std::io::Error| UpgradeError::Install(format!("{}: {source}", staged.display()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o755);
    }
    let mut file = options.open(&staged).map_err(install)?;
    file.write_all(bytes).map_err(install)?;
    file.sync_all().map_err(install)?;
    drop(file);
    if let Err(error) = std::fs::rename(&staged, target) {
        if let Err(cleanup) = std::fs::remove_file(&staged) {
            tracing::warn!(%cleanup, "remove staged upgrade file failed");
        }
        return Err(UpgradeError::Install(format!(
            "rename {} -> {}: {error}",
            staged.display(),
            target.display()
        )));
    }
    Ok(())
}

fn staged_path(target: &Path) -> PathBuf {
    let mut name = target
        .file_name()
        .map(std::ffi::OsStr::to_os_string)
        .unwrap_or_default();
    name.push(".upgrade");
    target.with_file_name(name)
}

/// 下载 `offer.url`（worker 自身的控制流量，走 `allowPlatform` 例外的客户端）。
///
/// # Errors
/// 网络失败、HTTP 状态非 2xx、超过体积上限，或预检拒绝了字面量地址。
pub async fn download(
    client: &reqwest::Client,
    policy: &Policy,
    url: &str,
) -> Result<Vec<u8>, UpgradeError> {
    let parsed = url::Url::parse(url).map_err(|error| UpgradeError::Download(error.to_string()))?;
    policy
        .check_control_url(&parsed)
        .map_err(|error| UpgradeError::Download(error.to_string()))?;
    let response = client
        .get(parsed)
        .send()
        .await
        .map_err(|error| UpgradeError::Download(error.to_string()))?;
    if !response.status().is_success() {
        return Err(UpgradeError::Download(format!(
            "HTTP {}",
            response.status()
        )));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_BINARY_BYTES)
    {
        return Err(UpgradeError::TooLarge);
    }
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| UpgradeError::Download(error.to_string()))?;
        if bytes.len() as u64 + chunk.len() as u64 > MAX_BINARY_BYTES {
            return Err(UpgradeError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// 下载、验签并替换 `target`。成功后调用方应退出进程。
///
/// # Errors
/// 下载、校验或安装任一步失败（目标文件保持不变）。
pub async fn upgrade_to(
    client: &reqwest::Client,
    policy: &Policy,
    key: &VerifyingKey,
    offer: &UpgradeOffer,
    target: &Path,
) -> Result<(), UpgradeError> {
    let bytes = download(client, policy, &offer.url).await?;
    verify_release(key, &bytes, &offer.sha256, &offer.signature)?;
    install_verified(&bytes, target)
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::{Signer as _, SigningKey};

    use super::*;

    fn signed(bytes: &[u8]) -> (VerifyingKey, String, String) {
        let key = SigningKey::from_bytes(&[3u8; 32]);
        let sig = STANDARD.encode(key.sign(bytes).to_bytes());
        (key.verifying_key(), hex::encode(Sha256::digest(bytes)), sig)
    }

    #[test]
    fn file_digest_matches_in_memory_digest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bin");
        let content = vec![0x5au8; 3 * 1024 * 1024 + 17];
        std::fs::write(&path, &content).unwrap();
        assert_eq!(
            file_sha256_hex(&path).unwrap(),
            hex::encode(Sha256::digest(&content))
        );
        assert!(file_sha256_hex(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn valid_release_verifies() {
        let binary = b"\x7fELF fake worker binary";
        let (key, digest, sig) = signed(binary);
        verify_release(&key, binary, &digest, &sig).unwrap();
        verify_release(&key, binary, &digest.to_uppercase(), &sig).unwrap();
    }

    #[test]
    fn tampered_bytes_fail_the_digest_check_first() {
        let binary = b"original";
        let (key, digest, sig) = signed(binary);
        assert!(matches!(
            verify_release(&key, b"tampered", &digest, &sig),
            Err(UpgradeError::DigestMismatch { .. })
        ));
    }

    #[test]
    fn matching_digest_with_foreign_signature_is_rejected() {
        let binary = b"payload";
        let (key, digest, _) = signed(binary);
        let attacker = SigningKey::from_bytes(&[4u8; 32]);
        let forged = STANDARD.encode(attacker.sign(binary).to_bytes());
        assert!(matches!(
            verify_release(&key, binary, &digest, &forged),
            Err(UpgradeError::Signature(_))
        ));
        assert!(matches!(
            verify_release(&key, binary, &digest, "AAAA"),
            Err(UpgradeError::Signature(_))
        ));
    }

    #[test]
    fn signature_over_digest_instead_of_file_bytes_is_rejected() {
        // 契约：签名对象是文件原始字节，不是它的 sha256。
        let binary = b"payload";
        let key = SigningKey::from_bytes(&[3u8; 32]);
        let digest = hex::encode(Sha256::digest(binary));
        let wrong = STANDARD.encode(key.sign(digest.as_bytes()).to_bytes());
        assert!(verify_release(&key.verifying_key(), binary, &digest, &wrong).is_err());
    }

    #[test]
    fn pubkey_parsing_rejects_bad_input() {
        assert!(parse_release_pubkey(&STANDARD.encode([1u8; 31])).is_err());
        assert!(parse_release_pubkey("***").is_err());
        let key = SigningKey::from_bytes(&[3u8; 32]);
        let text = STANDARD.encode(key.verifying_key().to_bytes());
        assert_eq!(parse_release_pubkey(&text).unwrap(), key.verifying_key());
    }

    #[test]
    fn install_replaces_target_atomically_and_keeps_it_executable() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("fluxdown-offline-worker");
        std::fs::write(&target, b"old").unwrap();
        install_verified(b"new binary", &target).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new binary");
        assert!(!staged_path(&target).exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o755);
        }
    }
}
