//! 校验和解析、核对与不符时的丢弃恢复。

use crate::db::Db;
use crate::error::DownloadError;
use crate::file_hash::HashAlgorithm;
use crate::file_hash::remove_staged_file;
use crate::naming::sanitize_filename;
use crate::path_guard::TEMP_EXT;
use crate::publication::ReusePublication;
use crate::temp_file_guard::TempFileGuard;
use std::path::Path;
use std::path::PathBuf;
use tokio_util::sync::CancellationToken;

/// Normalize a user-provided checksum spec into the canonical `algo=hex`
/// form consumed by [`verify_checksum`].
///
/// BUG-CHECKSUM-PREFIX：用户常把从下载页复制来的、自带算法前缀的哈希值
/// （如 `sha256:abcdef...`）整段粘进哈希输入框，拼出 `sha256=sha256:abcdef...`
/// 这样的 spec；旧实现直接把 `sha256:abcdef...` 当哈希值参与比较，永远校验
/// 失败。本函数：
/// - 识别 `algo=hash` 中的 `algo`（含 `sha-256`/`sha256` 等别名）；
/// - 若 `hash` 自身带 `<prefix>:` 前缀，且该前缀归一化（去掉 `-`、转小写）
///   后与已选定的 `algo` 相同，剥离该前缀——**绝不**猜测/剥离与所选算法
///   不符的前缀，那是真实的输入错误，必须报错而非静默按错误算法比对；
/// - 校验剥离后的哈希是纯十六进制、且长度与算法匹配（md5=32, sha1=40,
///   sha256=64, sha512=128）。
///
/// 返回规范化后的 `algo=hex`（小写），或描述具体问题的错误字符串。
pub fn normalize_checksum_spec(spec: &str) -> Result<String, String> {
    let (algorithm, hex) = parse_checksum_spec(spec)?;
    let mut normalized = crate::file_hash::hash_spec(algorithm, hex);
    normalized.make_ascii_lowercase();
    Ok(normalized)
}

/// Validate a checksum spec and borrow its hex digest without changing its case.
pub(crate) fn parse_checksum_spec(spec: &str) -> Result<(HashAlgorithm, &str), String> {
    let spec = spec.trim();
    let (algo_raw, hash_raw) = spec
        .split_once('=')
        .map(|(algo, hash)| (algo.trim(), hash.trim()))
        .ok_or_else(|| format!("invalid checksum format (expected algo=hash): {}", spec))?;

    let algorithm = HashAlgorithm::parse(algo_raw).ok_or_else(|| {
        format!(
            "unsupported checksum algorithm: {}",
            algo_raw.to_lowercase()
        )
    })?;
    let algo = algorithm.as_str();

    // Strip a redundant "<algo>:" prefix pasted onto the hash itself — only
    // when it names the *same* algorithm already selected via `algo=`.
    let hash = if let Some((prefix, rest)) = hash_raw.split_once(':') {
        let normalized_prefix = prefix.trim().to_lowercase().replace('-', "");
        if normalized_prefix == algo {
            rest.trim()
        } else {
            return Err(format!(
                "checksum hash prefix does not match algorithm: expected {}, got {}",
                algo,
                prefix.trim()
            ));
        }
    } else {
        hash_raw
    };

    if hash.is_empty() || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "checksum hash is not valid hex: {}",
            hash.to_lowercase()
        ));
    }
    let expected_len = algorithm.hex_len();
    if hash.len() != expected_len {
        return Err(format!(
            "checksum hash length mismatch for {}: expected {} hex chars, got {}",
            algo,
            expected_len,
            hash.len()
        ));
    }

    Ok((algorithm, hash))
}

/// Verify that a file at `path` matches the checksum in `spec`.
///
/// `spec` format: `"algo=hexhash"`, e.g. `"sha-256=abc123..."` or `"md5=d41d8c..."`.
/// Supported algorithms: `sha-256`/`sha256`, `sha-512`/`sha512`, `sha-1`/`sha1`, `md5`.
/// `spec` is passed through [`normalize_checksum_spec`] first, which also
/// strips a redundant `<algo>:` prefix pasted onto the hash value.
/// Returns the normalized `algo=hex` spec (= the file's hash record) if the digest
/// matches, or `Err(DownloadError::ChecksumMismatch)` if not.
pub(crate) async fn verify_checksum(
    path: &Path,
    spec: &str,
    cancel: &CancellationToken,
) -> Result<(String, crate::file_hash::VerifiedFile), DownloadError> {
    let (checksum, file) = inspect_checksum(path, spec, cancel).await?;
    Ok((checksum?, file))
}

/// Verify a finished partial before it is published. On a mismatch the partial and its
/// recorded progress are discarded, so a retry downloads the file again.
///
/// # Errors
/// `ChecksumMismatch` if the digest differs, `Cancelled` if interrupted, otherwise the I/O error.
pub(crate) async fn verify_partial(
    db: &Db,
    task_id: &str,
    path: &Path,
    spec: &str,
    cancel: &CancellationToken,
) -> Result<(), DownloadError> {
    let (checksum, version) = inspect_checksum(path, spec, cancel).await?;
    let Err(error) = checksum else {
        return Ok(());
    };
    if let Err(cleanup_error) = discard_checksum_mismatch(db, task_id, path, version, false).await {
        crate::logger::report_warning(
            "download",
            "discard checksum-invalid partial",
            &cleanup_error,
        );
    }
    Err(error)
}

/// Keep the observed version even on a confirmed mismatch so only that
/// version can be discarded; I/O errors and stale observations carry none.
pub(super) async fn inspect_checksum(
    path: &Path,
    spec: &str,
    cancel: &CancellationToken,
) -> Result<
    (
        Result<String, DownloadError>,
        crate::file_hash::VerifiedFile,
    ),
    DownloadError,
> {
    let normalized = normalize_checksum_spec(spec).map_err(DownloadError::Other)?;
    let (algo, expected_hex) = normalized.split_once('=').ok_or_else(|| {
        DownloadError::Other(format!(
            "internal: normalized checksum spec missing separator: {}",
            normalized
        ))
    })?;
    let algorithm = HashAlgorithm::parse(algo).ok_or_else(|| {
        DownloadError::Other(format!(
            "internal: unsupported normalized algorithm: {algo}"
        ))
    })?;
    let path_owned = path.to_path_buf();
    let cancel = cancel.clone();
    let (actual_hex, file) = tokio::task::spawn_blocking(move || {
        crate::file_hash::hash_verified_file(&path_owned, algorithm, || cancel.is_cancelled())
    })
    .await
    .map_err(|e| DownloadError::Other(format!("checksum thread panicked: {}", e)))?
    .map_err(|error| match error {
        crate::file_hash::FileHashError::Cancelled => DownloadError::Cancelled,
        error => DownloadError::Other(format!("checksum: {error}")),
    })?;

    let checksum = if actual_hex == expected_hex {
        Ok(normalized)
    } else {
        Err(DownloadError::ChecksumMismatch(format!(
            "expected {}, got {}",
            expected_hex, actual_hex
        )))
    };
    Ok((checksum, file))
}

/// Only discard the file whose digest was read. Keep the old checkpoint when
/// a speculative full restart fails verification.
pub(super) async fn discard_checksum_mismatch(
    db: &Db,
    task_id: &str,
    path: &Path,
    verified: crate::file_hash::VerifiedFile,
    restart: bool,
) -> Result<(), DownloadError> {
    let publication = ReusePublication::lock(db).await;
    if publication.is_protected(path).await {
        return Err(DownloadError::UnverifiedSource);
    }
    if !restart {
        verified.recheck_stage(path)?;
        let version = verified
            .persistent_version()
            .ok_or(DownloadError::UnverifiedSource)?;
        // Persist the intent before unlinking so resume can finish the cleanup.
        db.begin_http_checksum_discard(task_id, &version).await?;
    }
    remove_staged_file(path, verified).await?;
    if !restart {
        db.finish_http_checksum_discard(task_id).await?;
    }
    Ok(())
}

pub(super) async fn finish_checksum_discard(
    db: &Db,
    task_id: &str,
    path: &Path,
    version: &crate::file_hash::PersistentFileVersion,
) -> Result<(), DownloadError> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(meta) if meta.is_file() => {
            if crate::file_hash::PersistentFileVersion::capture(path)
                .await?
                .as_ref()
                != Some(version)
            {
                return Err(DownloadError::UnverifiedSource);
            }
            tokio::fs::remove_file(path).await?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Ok(_) => return Err(DownloadError::UnverifiedSource),
        Err(error) => return Err(error.into()),
    }
    db.finish_http_checksum_discard(task_id).await?;
    Ok(())
}

pub(crate) async fn recover_http_checksum_discard(
    db: &Db,
    task_id: &str,
    save_dir: &str,
    file_name: &str,
) -> Result<bool, DownloadError> {
    let Some(version) = db.http_checksum_discard(task_id).await? else {
        return Ok(false);
    };
    let name = sanitize_filename(file_name);
    let path = Path::new(save_dir).join(format!("{name}{TEMP_EXT}"));
    match TempFileGuard::acquire(&path, task_id).await {
        Ok(_lease) => finish_checksum_discard(db, task_id, &path, &version).await?,
        Err(DownloadError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            // Missing parent: there is nothing left to unlink.
            db.finish_http_checksum_discard(task_id).await?;
        }
        Err(error) => return Err(error),
    }
    Ok(true)
}

pub(super) fn range_restart_failed(error: DownloadError) -> DownloadError {
    match error {
        DownloadError::Cancelled => error,
        error => DownloadError::RangeRestartFailed(Box::new(error)),
    }
}

/// Isolated, same-filesystem output for a speculative full restart. Until final
/// rename, the original segment layout and partial file remain resumable.
pub(super) struct RangeRestart {
    pub(super) dir: PathBuf,
    pub(super) path: PathBuf,
    pub(super) preserve_stage: bool,
}

pub(super) fn http_restart_dir(save_dir: &Path, task_id: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    let key = hex::encode(Sha256::digest(task_id.as_bytes()));
    save_dir.join(format!(".fluxdown-restart-{key}"))
}

pub(crate) async fn clean_http_restart_for_task(save_dir: &Path, task_id: &str) {
    let dir = http_restart_dir(save_dir, task_id);
    if let Err(error) = clean_http_restart_staging(&dir).await {
        tracing::warn!(task_id, path = %dir.display(), %error, "clean HTTP staging directory");
    }
}

pub(super) async fn clean_http_restart_staging(dir: &Path) -> std::io::Result<()> {
    match tokio::fs::symlink_metadata(dir).await {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            return Err(std::io::Error::other(
                "HTTP staging path is not a directory",
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    }
    match tokio::fs::remove_file(dir.join("download")).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    match tokio::fs::remove_dir(dir).await {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

impl RangeRestart {
    pub(super) async fn create(save_dir: &Path, task_id: &str) -> Result<Self, DownloadError> {
        let dir = http_restart_dir(save_dir, task_id);
        tokio::fs::create_dir(&dir).await?;
        Ok(Self {
            path: dir.join("download"),
            dir,
            preserve_stage: false,
        })
    }
}
