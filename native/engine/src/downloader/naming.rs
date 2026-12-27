//! 落盘名：去重、占名与完成后修正。

use super::html::SNIFF_HEAD_BYTES;
use super::html::read_file_head;
use crate::job::DownloadParams;
use crate::logger::log_info;
use crate::logger::log_warn;
use crate::output::DedupRules;
use crate::output::candidate_taken_by_probe;
use crate::output::dedup_output_name;
#[cfg(test)]
use crate::path_guard::TEMP_EXT;
use std::path::Path;
use std::time::Duration;

// ---------------------------------------------------------------------------
// Error
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// 完成期定名：任务名由引擎推断（`tasks.name_inferred`）时按记录的响应命名证据与临时
/// 文件头魔数精修（见 [`crate::naming::refine_inferred_name`]）；显式名（用户改名 / API
/// `out=` / CD 名）只在缺类型扩展名时按同一证据补扩展名（见
/// [`crate::naming::complete_explicit_extension`]），其余原样返回。读状态 / 读文件头失败
/// 只放弃精修，不影响下载完成。
pub(super) async fn refine_completed_name(
    p: &DownloadParams,
    temp_path: &Path,
    current: &str,
) -> String {
    let (inferred, resp_name, resp_mime) = match p.db.get_task_naming_state(&p.task_id).await {
        Ok(state) => state,
        Err(e) => {
            log_warn!(
                "[download] task {} failed to load naming state: {} (keeping '{}')",
                p.task_id,
                e,
                current
            );
            return current.to_string();
        }
    };
    if !inferred && !crate::naming::needs_type_extension(current) {
        return current.to_string();
    }
    let head = match read_file_head(temp_path, SNIFF_HEAD_BYTES).await {
        Ok(head) => head,
        Err(e) => {
            log_warn!(
                "[download] task {} failed to read {} for type sniffing: {}",
                p.task_id,
                temp_path.display(),
                e
            );
            Vec::new()
        }
    };
    let evidence = crate::naming::NameEvidence {
        disposition: (!resp_name.is_empty()).then_some(resp_name.as_str()),
        mime: (!resp_mime.is_empty()).then_some(resp_mime.as_str()),
        sniffed_ext: crate::naming::sniff_extension(&head),
    };
    let refined = if inferred {
        crate::naming::refine_inferred_name(current, &evidence)
    } else {
        crate::naming::complete_explicit_extension(current, &evidence)
    };
    match refined {
        Some(name) => {
            log_info!(
                "[download] task {} refined {} file name '{}' → '{}' (evidence: {:?})",
                p.task_id,
                if inferred { "inferred" } else { "explicit" },
                current,
                name,
                evidence
            );
            name
        }
        None => current.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Dedup file name: "file.txt" → "file (1).txt" etc.
// ---------------------------------------------------------------------------

/// Deduplicate a filename so it does not collide with any existing file in
/// `dir` **nor** with any in-flight download that has already reserved the
/// same temporary path.
///
/// # Parameters
/// - `dir`      – target save directory.
/// - `name`     – desired filename (e.g. `"video.mp4"`).
/// - `reserved` – snapshot of `DownloadManager::reserved_temp_paths`;
///   contains the `.fdownloading` paths that concurrent tasks have already
///   claimed.  Pass an empty set when the caller has no reserved paths to
///   check (e.g. resume tasks, which skip dedup entirely).
///
/// # Why `reserved` is needed
/// `dedup_filename` is called from inside a spawned tokio task, well after
/// the manager's synchronous section has finished.  Multiple tasks spawned
/// in the same batch can all enter `dedup_filename` concurrently; each sees
/// the same on-disk state (no `.fdownloading` file yet) and all independently
/// choose the same filename.  They then race to write the same temp file,
/// causing the last writer to silently overwrite the earlier ones.
///
/// By consulting `reserved` — a snapshot taken **before** spawning, in the
/// manager's synchronous section — each task can see which names its siblings
/// have already claimed and avoid them.
/// `avoid`:**小写折叠**的额外占用名(如 finalize 冲突时从 DB 采集的同目录
/// 未完成任务 file_name)。与磁盘条目一并视为冲突,防止 finalize 换名撞上
/// 兄弟任务「已预订但临时文件尚未落盘」的名字造成 DB 指针别名(两任务
/// file_name 指向同一磁盘名,误删其一即毁对方产物)。
///
/// `overwrite` 允许替换该名字对应的同名旧文件时:磁盘上**仅最终文件**存在
/// 不算冲突——保留原名,完成时由 finalize 覆盖旧文件;`.fdownloading` 临时
/// 文件、`reserved` 预订与 `avoid` 集合命中仍是硬冲突,照旧编号改名。目录
/// 同名也照旧改名(文件不能覆盖目录)。
pub async fn dedup_filename(
    dir: &Path,
    name: &str,
    reserved: &std::collections::HashSet<std::path::PathBuf>,
    avoid: &std::collections::HashSet<String>,
    overwrite: &crate::file_exists::OverwritePolicy,
) -> String {
    dedup_output_name(dir, name, Some(reserved), avoid, overwrite, false).await
}

/// 仅按磁盘状态复核一个已选定的候选名是否仍空闲(不看预订集合 / avoid)。
/// 预订公开之后复核:兄弟任务在「探测 → 预订」窗口内完成并释放预订时,其最终
/// 文件已在磁盘上,此处必然命中。`allow_overwrite` 仅对原名有意义。
pub(crate) fn name_free_on_disk(
    dir: &Path,
    candidate: &str,
    rules: &DedupRules<'_>,
    allow_overwrite: bool,
) -> std::io::Result<bool> {
    candidate_taken_by_probe(dir, candidate, rules, allow_overwrite).map(|taken| !taken)
}

/// 旧算法的参照实现(整目录 `read_dir`、条目名小写折叠、编号 1..=9999),仅供
/// 测试断言探测式去重与旧算法结果一致。耗尽编号返回空串(测试不覆盖该分支)。
#[cfg(test)]
pub(crate) fn dedup_reference_scan(
    dir: &Path,
    name: &str,
    reserved: &std::collections::HashSet<std::path::PathBuf>,
    avoid: &std::collections::HashSet<String>,
    allow_overwrite: bool,
) -> String {
    let existing: std::collections::HashSet<String> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().to_lowercase())
                .collect()
        })
        .unwrap_or_default();
    let reserved_or_avoided = |candidate: &str| {
        reserved.contains(&dir.join(format!("{candidate}{TEMP_EXT}")))
            || avoid.contains(&candidate.to_lowercase())
    };
    let temp_taken =
        |candidate: &str| existing.contains(&format!("{candidate}{TEMP_EXT}").to_lowercase());
    let original_taken = reserved_or_avoided(name)
        || temp_taken(name)
        || if allow_overwrite {
            dir.join(name).is_dir()
        } else {
            existing.contains(&name.to_lowercase())
        };
    if !original_taken {
        return name.to_string();
    }
    let path = Path::new(name);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    let ext = path.extension().and_then(|s| s.to_str());
    for index in 1..=9999 {
        let candidate = match ext {
            Some(ext) => format!("{stem} ({index}).{ext}"),
            None => format!("{stem} ({index})"),
        };
        if !reserved_or_avoided(&candidate)
            && !temp_taken(&candidate)
            && !existing.contains(&candidate.to_lowercase())
        {
            return candidate;
        }
    }
    String::new()
}

/// 完成期占名改名:把 `src` 以不覆盖语义落到 `save_dir/name`,返回实际落盘的文件名。
///
/// 基于 [`claim_rename`] 的 `create_new` 占名。占名冲突(`AlreadyExists`)时:
/// `overwrite` 对原名授权且不在兄弟任务预订名 `avoid`(小写)内的普通旧文件,
/// 删除后重试一次;其余情况重新 dedup 换名(避开 `avoid`)。连续 5 次冲突视为
/// 目录被持续抢占,报错并保留 `src`。
/// 调用方须在返回名与 `name` 不同时同步任务的 file_name。
#[cfg(test)]
pub(crate) async fn claim_final_name(
    db: &crate::Db,
    src: &Path,
    save_dir: &Path,
    name: &str,
    overwrite: &crate::file_exists::OverwritePolicy,
    avoid: &std::collections::HashSet<String>,
) -> Result<String, crate::DownloadError> {
    let publication = crate::publication::ReusePublication::lock(db).await;
    crate::output::claim_output_name_locked(
        &publication,
        src,
        save_dir,
        name,
        overwrite,
        avoid,
        false,
    )
    .await
}

/// 将 HTTP 日期字符串解析为 [`std::time::SystemTime`]。
///
/// 覆盖 RFC 9110 §5.6.7 允许的三种格式：IMF-fixdate
/// （`Sun, 06 Nov 1994 08:49:37 GMT`，RFC 2822 子集）、过时的 RFC 850
/// （`Sunday, 06-Nov-94 08:49:37 GMT`）与 ANSI C `asctime()`
/// （`Sun Nov  6 08:49:37 1994`，按 UTC 解释）。
///
/// 星期字段是冗余修饰，现实中偶见服务器生成与日期不符的星期——若做一致性
/// 校验会整体拒绝本可用的时间戳，故解析前一律剥离星期、只信日期本身。
/// 全部格式失败、或时间早于 Unix 纪元（无法表示为文件时间戳）时返回 `None`。
pub(super) fn parse_http_date(s: &str) -> Option<std::time::SystemTime> {
    let s = s.trim();
    let ts = if let Some((_, rest)) = s.split_once(',') {
        // IMF-fixdate 与 RFC 850 都以「星期,」开头；剥离后按剩余字段解析
        // （RFC 2822 的星期本就可选，直接解析剩余部分即合法输入）。
        let rest = rest.trim();
        chrono::DateTime::parse_from_rfc2822(rest)
            .map(|dt| dt.timestamp())
            .or_else(|_| {
                chrono::NaiveDateTime::parse_from_str(rest, "%d-%b-%y %H:%M:%S GMT")
                    .map(|dt| dt.and_utc().timestamp())
            })
            .ok()?
    } else {
        // 无逗号：标准 RFC 2822（省略星期）或 asctime（首个空格前为星期缩写）。
        chrono::DateTime::parse_from_rfc2822(s)
            .map(|dt| dt.timestamp())
            .or_else(|_| {
                let rest = s.split_once(' ').map_or(s, |(_, r)| r).trim();
                chrono::NaiveDateTime::parse_from_str(rest, "%b %e %H:%M:%S %Y")
                    .map(|dt| dt.and_utc().timestamp())
            })
            .ok()?
    };
    let secs = u64::try_from(ts).ok()?;
    Some(std::time::UNIX_EPOCH + Duration::from_secs(secs))
}

/// 把 UTC 时间格式化为 RFC 9110 IMF-fixdate（`Sun, 06 Nov 1994 08:49:37 GMT`）。
///
/// 非 HTTP 协议（FTP `MDTM`）拿到的服务器时间经此转成与 `Last-Modified` 相同的
/// 文本形态，统一交给 [`parse_http_date`] / [`apply_server_mtime`] 处理。
pub(crate) fn format_http_date(time: chrono::NaiveDateTime) -> String {
    time.format("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

/// 把已完成下载的最终文件修改时间设为服务器提供的 `Last-Modified` 时间。
///
/// 时间戳属于尽力而为的元数据：`last_modified` 为空（服务器未提供）、解析
/// 失败或写入失败都只记日志直接返回——此刻文件数据已完整落盘，任何元数据
/// 失败都不允许把成功的下载变成错误。
pub(crate) async fn apply_server_mtime(dest: &Path, last_modified: &str, task_id: &str) {
    if last_modified.is_empty() {
        log_info!(
            "[download] task {} 服务器未提供文件时间（Last-Modified / MDTM），{} 保留本地完成时间",
            task_id,
            dest.display()
        );
        return;
    }
    let Some(mtime) = parse_http_date(last_modified) else {
        log_info!(
            "[download] task {} 无法解析 Last-Modified \"{}\"，保留本地完成时间",
            task_id,
            last_modified
        );
        return;
    };
    let path = dest.to_path_buf();
    // set_times 是同步系统调用，放阻塞线程池。
    let result = tokio::task::spawn_blocking(move || {
        let mut options = std::fs::OpenOptions::new();
        // Windows 只申请 FILE_WRITE_ATTRIBUTES：仅含属性权限的打开不参与共享模式
        // 检查，刚 rename 完时杀软 / 索引服务以拒绝共享写的方式打开文件也不会
        // ERROR_SHARING_VIOLATION（完整写权限会因此失败、退回本地完成时间）。
        #[cfg(windows)]
        std::os::windows::fs::OpenOptionsExt::access_mode(
            &mut options,
            windows_sys::Win32::Storage::FileSystem::FILE_WRITE_ATTRIBUTES,
        );
        #[cfg(not(windows))]
        options.write(true);
        let file = options.open(&path)?;
        file.set_times(std::fs::FileTimes::new().set_modified(mtime))
    })
    .await;
    match result {
        Ok(Ok(())) => {
            log_info!(
                "[download] task {} 文件修改时间已设为服务器时间 {}",
                task_id,
                last_modified
            );
        }
        Ok(Err(e)) => {
            log_info!(
                "[download] task {} 设置服务器文件时间失败：{}（保留本地完成时间）",
                task_id,
                e
            );
        }
        Err(e) => {
            log_info!(
                "[download] task {} 设置服务器文件时间的阻塞任务异常：{}",
                task_id,
                e
            );
        }
    }
}
