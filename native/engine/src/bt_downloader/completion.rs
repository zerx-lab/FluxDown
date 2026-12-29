//! 完成布局：把暂存文件映射到成品路径并搬移。

use super::RETRY_DELAY;
use super::RETRY_SLEEP_BUDGET;
use super::StagedFileStamp;
use super::bt_stage_dir;
use super::cleanup_preflight_dirs;
use super::current_relative_path;
use super::dedup_name_in_dir;
use super::flat_paths::flat_path_parent;
use super::path_has_expected_file_len;
use super::short_id;
use super::stage_dir_has_real_data;
use crate::bt_types::BtHandle;
use crate::db::Db;
use crate::error::DownloadError;
use crate::logger::log_info;
use crate::logger::log_warn;
use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// 完成收尾用的文件计划：`selection` 里的非 padding 文件（相对路径 + 长度）、种子的
/// 非 padding 文件总数、是否多文件种子。元数据不可用时为空计划。
pub(super) fn completion_plan(
    handle: &BtHandle,
    selection: &[i32],
) -> (Vec<CompletionFileSpec>, usize, bool) {
    handle
        .with_metadata(|meta| {
            let total_non_padding = meta
                .file_infos
                .iter()
                .filter(|fi| !fi.attrs.padding)
                .count();
            let files: Vec<CompletionFileSpec> = selection
                .iter()
                .filter_map(|&i| {
                    let index = usize::try_from(i).ok()?;
                    let fi = meta.file_infos.get(index)?;
                    (!fi.attrs.padding).then(|| CompletionFileSpec {
                        relative_path: current_relative_path(handle, meta, index),
                        len: fi.len,
                    })
                })
                .collect();
            let is_multi_file = match meta.info.version() {
                // Pure v2 describes its layout in a file tree, not `info.files`.
                librqbit::TorrentVersion::V2 => match meta.file_infos.as_slice() {
                    [file] => file.relative_filename.components().nth(1).is_some(),
                    files => files.len() > 1,
                },
                _ => meta.info.info().files.is_some(),
            };
            (files, total_non_padding, is_multi_file)
        })
        .unwrap_or_default()
}

/// At startup, finish any BT tasks that reached `STATUS_COMPLETED` but whose
/// staging directory was left behind (cleanup failed/interrupted after the
/// move loop succeeded, e.g. Windows file handles blocked `remove_dir_all`
/// and the app was killed before the retry succeeded).
///
/// 适用范围(与 download_manager 的 status==3 过滤一致):**仅**"全部 move
/// 成功但 staging 清理失败/中断"。move 中途崩溃时任务 status∈{1,2},不进
/// 本函数——那种情况的恢复路径是 resume + 完成幂等哨兵
/// (`bt_completion_top_<task_id>`,见 bt_download_inner 完成分支)。
///
/// For each task we check whether `save_dir/.bt_stage_<task_id>/` still
/// exists.  If it does:
///
/// 1. Drop empty-shell directories(逐文件降级 move 后残留的空目录骨架,
///    数据已全部移出)——绝不能被当作数据 rescue,否则 dedup 会把空壳移成
///    `<name> (1)/` 并把 DB file_name 指过去,真实数据指针丢失。
/// 2. Look for an entry whose name matches `current_file_name`; move it to
///    `save_dir/<dedup_name>`.  If not found, fall back to moving **every**
///    non-hidden entry individually.
/// 3. Return `(task_id, final_name)` pairs so the caller can update the DB.
///
/// 只搬不删：剩下的内容可能是唯一一份数据，由启动后的后台清理核对过再删
/// （`startup_cleanup::remove_stale_stage_dirs`）。
///
/// Uses synchronous I/O — called once at startup (via `spawn_blocking`)
/// before any BT session is active, so there is no concurrency risk.
pub fn rescue_stranded_staging_files(
    completed_bt_tasks: &[(String, String, String)], // (task_id, save_dir, current_file_name)
    // save_dir → 其他任务经完成哨兵声明的顶层名(小写折叠)。errored
    // mid-completion 的任务重启后会带哨兵重试,rescue 的 dedup 必须避开
    // 这些名字,否则 rescue 占名后对方重试复用哨兵会 merge/覆盖进
    // rescue 出的产物(跨任务哨兵劫持,同 compute_completion_layout)。
    claims_by_dir: &HashMap<String, HashSet<String>>,
) -> Vec<(String, String)> {
    let mut updates: Vec<(String, String)> = Vec::new();
    let empty_claims: HashSet<String> = HashSet::new();

    'tasks: for (task_id, save_dir, current_file_name) in completed_bt_tasks {
        let claimed = claims_by_dir.get(save_dir).unwrap_or(&empty_claims);
        let stage_dir = bt_stage_dir(save_dir, task_id);
        if !stage_dir.exists() {
            continue;
        }

        log_info!(
            "[BT] rescue: task={} staging dir still present at '{}', attempting recovery move",
            short_id(task_id),
            stage_dir.display()
        );

        let save_path = Path::new(save_dir);

        // Collect non-hidden entries from the staging dir, dropping
        // empty-shell directories on the spot (see doc item 1).  必须在
        // fast-path 查找之前过滤:container move 的空壳名恰好精确等于
        // current_file_name,否则会命中 fast path 被当数据移动。
        let entries: Vec<std::fs::DirEntry> = match std::fs::read_dir(&stage_dir) {
            Ok(rd) => {
                let mut entries = Vec::new();
                for entry in rd {
                    let entry = match entry {
                        Ok(entry) => entry,
                        Err(error) => {
                            log_warn!(
                                "[BT] rescue cannot enumerate staging directory {}: {}",
                                stage_dir.display(),
                                error
                            );
                            continue 'tasks;
                        }
                    };
                    if entry.file_name().to_string_lossy().starts_with('.') {
                        continue;
                    }
                    let path = entry.path();
                    if path.is_dir() && !stage_dir_has_real_data(&path) {
                        if let Err(error) = std::fs::remove_dir_all(&path)
                            && error.kind() != std::io::ErrorKind::NotFound
                        {
                            log_warn!(
                                "[BT] rescue empty shell cleanup failed for {}: {}",
                                path.display(),
                                error
                            );
                        }
                    } else {
                        entries.push(entry);
                    }
                }
                entries
            }
            Err(e) => {
                log_info!(
                    "[BT] rescue: task={} cannot read staging dir: {}",
                    short_id(task_id),
                    e
                );
                continue;
            }
        };

        if entries.is_empty() {
            continue;
        }

        // ------------------------------------------------------------------
        // Fast path: an entry whose name exactly matches current_file_name
        // (= resolved_name written to DB in Phase 3 / Phase 3.5).
        // Fires mainly for single-file torrents. Multi-file torrents stage each
        // file at its own relative path (the torrent-name container exists only
        // in save_dir, created by the completion move), so they normally take the
        // fallback path below — an entry matches here only when the torrent has
        // an inner directory named like its root.
        // Mirrors the `stage_item.exists()` branch in bt_download_inner.
        // ------------------------------------------------------------------
        let preferred = entries
            .iter()
            .find(|e| e.file_name().to_string_lossy() == current_file_name.as_str());

        // I-5 防御:save_dir/<current_file_name> 已存在时绝不能再改 DB
        // file_name——指到残留上,真正的完整产物反而变成无引用的磁盘孤儿。
        let product = save_path.join(current_file_name.as_str());
        if !current_file_name.is_empty() && product.exists() {
            log_info!(
                "[BT] rescue: task={} final product already present at '{}'",
                short_id(task_id),
                product.display()
            );
            continue;
        }

        if let Some(entry) = preferred {
            let child_name = entry.file_name();
            let child_name_str = child_name.to_string_lossy();
            let final_name = match dedup_name_in_dir(save_path, &child_name_str, claimed, false) {
                Ok(name) => name,
                Err(error) => {
                    log_warn!(
                        "[BT] rescue cannot choose destination name in {}: {}",
                        save_path.display(),
                        error
                    );
                    continue;
                }
            };
            let dst = save_path.join(&final_name);

            match move_path(&entry.path(), &dst) {
                Ok(()) => {
                    log_info!(
                        "[BT] rescue: task={} moved '{}' → '{}' (recovery complete)",
                        short_id(task_id),
                        entry.path().display(),
                        dst.display()
                    );
                    updates.push((task_id.to_string(), final_name));
                }
                Err(e) => {
                    log_info!(
                        "[BT] rescue: task={} failed to move '{}': {}",
                        short_id(task_id),
                        entry.path().display(),
                        e
                    );
                    // Leave staging dir in place for manual recovery.
                }
            }
            continue;
        }

        // ------------------------------------------------------------------
        // Fallback path: no entry matched current_file_name.
        // This mirrors the `stage_dir.exists()` fallback in bt_download_inner:
        // move every non-hidden child individually and report the first
        // successfully moved item as the new file_name.
        // ------------------------------------------------------------------
        log_info!(
            "[BT] rescue: task={} expected item '{}' not found in staging dir; \
             moving all children",
            short_id(task_id),
            current_file_name
        );

        let mut first_moved_name: Option<String> = None;
        for entry in &entries {
            let child_name = entry.file_name();
            let child_name_str = child_name.to_string_lossy();
            // save_dir 已有同名条目：可能是 "copy 成功 remove 被阻塞" 的残留，也可能属于
            // 别的任务。不 dedup 成 `(1)` 覆写 DB 指针，留给后台清理核对。
            if save_path.join(&child_name).exists() {
                log_info!(
                    "[BT] rescue: task={} child '{}' already present in '{}'; left in staging",
                    short_id(task_id),
                    child_name_str,
                    save_path.display()
                );
                continue;
            }
            let final_child_name =
                match dedup_name_in_dir(save_path, &child_name_str, claimed, false) {
                    Ok(name) => name,
                    Err(error) => {
                        log_warn!(
                            "[BT] rescue cannot choose destination name in {}: {}",
                            save_path.display(),
                            error
                        );
                        continue 'tasks;
                    }
                };
            let dst = save_path.join(&final_child_name);

            match move_path(&entry.path(), &dst) {
                Ok(()) => {
                    log_info!(
                        "[BT] rescue: task={} moved child '{}' → '{}'",
                        short_id(task_id),
                        entry.path().display(),
                        dst.display()
                    );
                    if first_moved_name.is_none() {
                        first_moved_name = Some(final_child_name);
                    }
                }
                Err(e) => {
                    log_info!(
                        "[BT] rescue: task={} failed to move child '{}': {}",
                        short_id(task_id),
                        entry.path().display(),
                        e
                    );
                }
            }
        }

        if let Some(name) = first_moved_name {
            updates.push((task_id.to_string(), name));
        }
    }

    updates
}

#[derive(Clone, Copy)]
pub(super) struct CompletionLayoutInput<'a> {
    pub(super) save_dir: &'a Path,
    pub(super) stage_dir: &'a Path,
    pub(super) selected_files: &'a [CompletionFileSpec],
    pub(super) all_selected: bool,
    pub(super) is_multi_file_torrent: bool,
    pub(super) custom_name: &'a str,
    pub(super) torrent_root_name: &'a str,
    pub(super) reuse_top: Option<&'a str>,
    /// Keep previously published names, even when replacing damaged data.
    pub(super) reuse_flat: Option<&'a HashMap<PathBuf, String>>,
    /// 「文件已存在时」全局行为(config `file_exists_behavior`):true =
    /// overwrite——fresh dedup 对磁盘上已存在的普通最终文件保留原名,
    /// 移动阶段先删旧文件再落盘;claimed/temp 仍硬冲突。批内 `taken`
    /// 互撞的编号 reconcile 恒按保守语义(编号变体绝不覆盖真实文件)。
    pub(super) allow_overwrite: bool,
    pub(super) claimed: &'a HashSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CompletionFileSpec {
    pub(super) relative_path: PathBuf,
    pub(super) len: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CompletionMove {
    pub(super) src: PathBuf,
    pub(super) dst: PathBuf,
    pub(super) expected_len: u64,
}

pub(super) struct CompletionLayout {
    pub(super) moves: Vec<CompletionMove>,
    pub(super) top_level_name: String,
    pub(super) task_owned_container: bool,
}

pub(super) struct PlannedCompletion {
    pub(super) layout: CompletionLayout,
    pub(super) overwrite_dsts: HashSet<PathBuf>,
    pub(super) leases: Vec<Arc<Path>>,
}

/// 采集当前所有待移动 staged 文件的 `(path, len, mtime)` 指纹。
/// 任一文件缺失、长度与预期不符、或文件系统不支持读取 `modified` 时返回 `None`。
pub(super) fn capture_staging_snapshot(moves: &[CompletionMove]) -> Option<Vec<StagedFileStamp>> {
    if moves.is_empty() {
        return None;
    }
    let mut stamps = Vec::with_capacity(moves.len());
    for item in moves {
        let meta = std::fs::metadata(&item.src).ok()?;
        if !meta.is_file() || meta.len() != item.expected_len {
            return None;
        }
        let modified = meta.modified().ok()?;
        stamps.push(StagedFileStamp {
            path: item.src.clone(),
            len: meta.len(),
            modified,
        });
    }
    Some(stamps)
}

/// 预检所有完成目标路径的父目录是否合法且可创建（前置到全量分片校验之前，避免
/// 路径非法/只读卷/权限不足等硬错浪费数十分钟重哈希）。
///
/// 返回本次预检**新创建**的空目录（深到浅顺序），以便后续校验失败时回滚清理。
pub(super) fn preflight_completion_destinations(
    moves: &[CompletionMove],
    overwrite_dsts: &HashSet<PathBuf>,
) -> std::io::Result<Vec<PathBuf>> {
    let mut seen = HashSet::new();
    let mut created_dirs: Vec<PathBuf> = Vec::new();

    for item in moves {
        let Some(parent) = item.dst.parent() else {
            continue;
        };
        if parent.as_os_str().is_empty() || !seen.insert(parent.to_path_buf()) {
            continue;
        }
        // overwrite 模式下，待删旧普通文件本身会在 move 阶段先被移除；
        // 预检阶段跳过它及其后代目录，避免在删旧文件前误报 AlreadyExists。
        if parent.ancestors().any(|anc| overwrite_dsts.contains(anc)) {
            continue;
        }
        if let Ok(meta) = std::fs::metadata(parent) {
            if meta.is_dir() {
                continue;
            }
            cleanup_preflight_dirs(&created_dirs);
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!(
                    "output parent '{}' exists and is not a directory",
                    parent.display()
                ),
            ));
        }
        let mut missing: Vec<PathBuf> = Vec::new();
        for anc in parent.ancestors() {
            if anc.as_os_str().is_empty() || anc.exists() {
                break;
            }
            missing.push(anc.to_path_buf());
        }
        if let Err(err) = crate::path_guard::ensure_dir_sync(parent) {
            cleanup_preflight_dirs(&created_dirs);
            return Err(err);
        }
        created_dirs.extend(missing);
    }
    Ok(created_dirs)
}

/// 拼接完成移动失败的任务错误文案：透出首条底层失败原因（如非法路径 / 权限不足 / 磁盘满）。
pub(super) fn format_completion_move_error(stage_dir: &Path, first_error: Option<&str>) -> String {
    match first_error.map(str::trim).filter(|s| !s.is_empty()) {
        Some(reason) => format!(
            "已完成但部分文件移动失败（{reason}）;数据保留在 {}",
            stage_dir.display()
        ),
        None => format!(
            "已完成但部分文件移动失败;数据保留在 {}",
            stage_dir.display()
        ),
    }
}

pub(super) fn compute_completion_layout(
    input: CompletionLayoutInput<'_>,
) -> std::io::Result<Option<CompletionLayout>> {
    let CompletionLayoutInput {
        save_dir,
        stage_dir,
        selected_files,
        all_selected,
        is_multi_file_torrent,
        custom_name,
        torrent_root_name,
        reuse_top,
        reuse_flat,
        allow_overwrite,
        claimed,
    } = input;

    if selected_files.is_empty() {
        return Ok(None);
    }

    // 路径穿越防护:selected paths 源自 torrent 元数据(file_infos[i].
    // relative_filename),恶意种子可塞入 `..` / 绝对路径 / 盘符前缀,使
    // `stage_dir.join(rel)` 逃出 staging 目录(读到任意位置文件)或破坏 dst 归属。
    // 任一选中路径不安全即整体拒绝(返回 None → 调用方标 STATUS_ERROR),决不
    // 移动可疑数据。空字节无法出现在 String 派生的 Path 中,这里按组件做词法校验
    // (不做 canonicalize 以避免额外 I/O 与文件不存在时的误报)。
    // (BUG-BT-PATH-TRAVERSAL)
    let path_is_safe = |rel: &Path| -> bool {
        use std::path::Component;
        if rel.as_os_str().is_empty() || rel.is_absolute() {
            return false;
        }
        rel.components().all(|c| matches!(c, Component::Normal(_)))
    };
    if let Some(bad) = selected_files
        .iter()
        .map(|f| &f.relative_path)
        .find(|p| !path_is_safe(p))
    {
        log_info!(
            "[BT] completion: rejecting unsafe selected path '{}' (path traversal guard)",
            bad.display(),
        );
        return Ok(None);
    }

    let torrent_root = crate::naming::sanitize_directory_name(torrent_root_name);
    // 防御性清洗 custom_name：即便历史 DB 行（如 0.6.10 写入的未清洗 bt_custom_name）
    // 含 `:` / `/` / Windows 保留名等非法字符，落盘前也一律转为合法单路径组件（#1349）。
    let sanitized_custom = {
        let trimmed = custom_name.trim();
        (!trimmed.is_empty()).then(|| {
            if is_multi_file_torrent {
                crate::naming::sanitize_directory_name(trimmed)
            } else {
                crate::naming::sanitize_filename(trimmed)
            }
        })
    };
    let custom_name = sanitized_custom.as_deref().unwrap_or("");
    // 存量脏哨兵（如旧版写入含 `:` / `/` 的 `bt_completion_top_*`）不得继续复用，
    // 否则升级后重试会继续撞 os error 123；丢弃后由 fresh dedup 生成合法顶层名并覆写哨兵。
    let reuse_top = reuse_top.filter(|n| crate::naming::is_safe_filename_component(n));
    let desired_container = if custom_name.is_empty() {
        torrent_root.as_str()
    } else {
        custom_name
    };

    // Rqbit's default CLI/session behavior places all-selected multi-file
    // torrents under `<torrent name>/`. FluxDown overrides rqbit's
    // output_folder with a hidden staging dir, so we recreate that outer root
    // here and preserve every torrent-relative path below it. If a valid
    // torrent happens to contain an inner directory with the same name as the
    // torrent root, that inner component must remain (`Root/Root/file`).
    //
    // #543: this must also trigger for a *partial* multi-file selection as
    // long as at least one selected file lives under a sub-directory —
    // otherwise the flat per-basename branch below silently drops that
    // sub-directory structure. A partial selection whose files are all
    // top-level keeps the flat-move behavior (no container to build).
    let has_selected_subdir = selected_files.iter().any(|file| {
        file.relative_path
            .parent()
            .is_some_and(|p| !p.as_os_str().is_empty())
    });
    if is_multi_file_torrent && (all_selected || has_selected_subdir || !custom_name.is_empty()) {
        let final_top = match reuse_top.filter(|name| !name.starts_with('.')) {
            Some(n) if !save_dir.join(n).exists() || save_dir.join(n).is_dir() => n.to_string(),
            _ => dedup_name_in_dir(save_dir, desired_container, claimed, allow_overwrite)?,
        };
        let dst_root = save_dir.join(&final_top);
        let moves = selected_files
            .iter()
            .map(|file| CompletionMove {
                src: stage_dir.join(&file.relative_path),
                dst: dst_root.join(&file.relative_path),
                expected_len: file.len,
            })
            .collect();
        return Ok(Some(CompletionLayout {
            moves,
            top_level_name: final_top,
            task_owned_container: true,
        }));
    }

    // Single-file flat move: reached only when the container branch above
    // did not fire — i.e. a genuinely single-file torrent, or a multi-file
    // torrent without a custom name whose one selected file sits at the top
    // level (no sub-dir).
    if selected_files.len() == 1 {
        let file = &selected_files[0];
        let rel = &file.relative_path;
        let basename = rel
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("download")
            .to_string();
        // 改名没写扩展名时借原文件名补上，与 HTTP 显式名同一规则。
        let renamed = (!custom_name.is_empty()).then(|| {
            let completed = crate::naming::complete_extension_from_name(custom_name, &basename)
                .unwrap_or_else(|| custom_name.to_owned());
            crate::naming::sanitize_filename(&completed)
        });
        let desired = renamed.as_deref().unwrap_or(basename.as_str());
        let src = stage_dir.join(rel);
        let final_name = match reuse_top {
            // 仅当哨兵名未被占用才复用;dst 已存在(无论类型)时 fresh dedup 换名,绝不
            // REPLACE 覆盖(见函数 doc)。例外:暂存文件已不在、dst 长度相符 ⟹ 上次已落位、
            // 只是完成状态没记上。没有源文件就不会覆盖它,是否真是成品由随后的分片校验决定。
            Some(n)
                if !save_dir.join(n).exists()
                    || (!src.exists()
                        && path_has_expected_file_len(&save_dir.join(n), file.len)) =>
            {
                n.to_string()
            }
            _ => dedup_name_in_dir(save_dir, desired, claimed, allow_overwrite)?,
        };
        let dst = save_dir.join(&final_name);
        return Ok(Some(CompletionLayout {
            moves: vec![CompletionMove {
                src,
                dst,
                expected_len: file.len,
            }],
            top_level_name: final_name,
            task_owned_container: false,
        }));
    }

    // Partial selection of several top-level files, with no container.
    // Reserve the prior destinations first so a fresh collision cannot
    // displace a later sibling whose staged copy is already gone.
    // `taken` 存小写折叠名:批内两个仅大小写不同的 basename(种子内合法)
    // 在 Windows 上是同一 dst,精确比较会漏判并互相覆盖。
    let mut taken: HashSet<String> = reuse_flat
        .into_iter()
        .flat_map(HashMap::values)
        .map(|name| name.to_lowercase())
        .collect();
    let mut moves: Vec<CompletionMove> = Vec::with_capacity(selected_files.len());
    let mut top_level: Option<String> = None;
    for file in selected_files {
        let rel = &file.relative_path;
        let src = stage_dir.join(rel);
        let basename = rel
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("download");
        let prior = reuse_flat.and_then(|paths| paths.get(&src));
        let mut candidate = match prior {
            Some(name) => name.clone(),
            None => dedup_name_in_dir(save_dir, basename, claimed, allow_overwrite)?,
        };
        // Then dedup against names already chosen in *this* batch.  Use a plain
        // numeric counter on the seed's stem/ext (`stem (n).ext`) rather than
        // prepending `_` to the whole candidate, which previously stacked
        // underscores (`_file (1).ext`, `__file (1).ext`, …) and corrupted the
        // base name.  This keeps the same `name (n).ext` style as
        // `dedup_name_in_dir` itself.
        if prior.is_none() && taken.contains(&candidate.to_lowercase()) {
            let stem = Path::new(basename)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(basename);
            let ext = Path::new(basename).extension().and_then(|s| s.to_str());
            // 1..=9999 mirrors the bound in `dedup_name_in_dir`, preventing an
            // unbounded loop in the pathological all-collisions case.
            for n in 1..=9999u32 {
                let numbered = match ext {
                    Some(e) => format!("{} ({}).{}", stem, n, e),
                    None => format!("{} ({})", stem, n),
                };
                // Reconcile against disk again so we never overwrite a real file.
                // (恒保守:overwrite 只放行原名,编号变体绝不覆盖真实文件。)
                let deduped = dedup_name_in_dir(save_dir, &numbered, claimed, false)?;
                if !taken.contains(&deduped.to_lowercase()) {
                    candidate = deduped;
                    break;
                }
            }
            // 极端兜底:9999 个编号变体都被占用(需约 1 万个同 basename 文件挤入同一
            // 扁平目录)时,candidate 仍为已占用名,会导致 moves 出现重复目标 → 落盘时
            // 静默覆盖丢数据。此处用 UUID 后缀保证唯一,杜绝覆盖。
            if taken.contains(&candidate.to_lowercase()) {
                let uniq = uuid::Uuid::new_v4();
                candidate = match ext {
                    Some(e) => format!("{} ({}).{}", stem, uniq, e),
                    None => format!("{} ({})", stem, uniq),
                };
            }
        }
        taken.insert(candidate.to_lowercase());
        let dst = save_dir.join(&candidate);
        if top_level.is_none() {
            top_level = Some(candidate.clone());
        }
        moves.push(CompletionMove {
            src,
            dst,
            expected_len: file.len,
        });
    }

    Ok(Some(CompletionLayout {
        moves,
        top_level_name: top_level.unwrap_or_else(|| "download".to_string()),
        task_owned_container: false,
    }))
}

/// Move a file or directory from `src` to `dst` — 零拷贝优先的三级降级链。
///
/// 1. `std::fs::rename`:同卷原子零拷贝。Windows 上目录内存在任何打开的
///    子文件句柄时对**目录** rename 报 ACCESS_DENIED——librqbit 对种子内
///    全部文件持句柄直到任务删除,`pause()` 只把 `File` 转移进
///    `TorrentStatePaused` 而不关闭(BUG-BT-DIR-RENAME-2X),因此多文件
///    种子的整目录 rename 在做种句柄存活期间必然失败。
/// 2. 目录降级:递归**逐文件** rename——文件级 rename 对 FULL-share 句柄
///    (Rust/librqbit 默认打开模式)免疫,仍是同卷零拷贝。性能参考:目录
///    rename ~5ms;逐文件 ~0.1-0.5ms/个,5000 文件最坏 1-2s,典型种子
///    (<100 文件)<50ms,仅降级路径消耗。
/// 3. copy + remove 兜底:仅剩真正跨卷(EXDEV)等场景,逐文件发生于
///    [`move_file`] 内,中途失败清理半成品 dst、保留 src 可重试。
pub(crate) fn move_path(src: &Path, dst: &Path) -> std::io::Result<()> {
    move_path_with_file_replace(src, dst, false, &CancellationToken::new())
}

/// `cancel` 触发后不再开始新文件，也不再删除任何源文件或目标文件：停机后接替的进程可能
/// 已按日志续搬同一批文件。
pub(crate) fn move_path_with_file_replace(
    src: &Path,
    dst: &Path,
    replace_file: bool,
    cancel: &CancellationToken,
) -> std::io::Result<()> {
    if cancel.is_cancelled() {
        return Err(move_stopped());
    }
    if !src.is_dir() {
        let mut budget = RETRY_SLEEP_BUDGET;
        // 顶层文件 move 一律 noreplace(见 move_file doc):dedup 在完成锁内
        // 保证 dst 空闲,此刻 dst 已被占只能是锁外写者(HTTP finalize/外部
        // 程序)在 dedup 与 move 的间隙抢得——占位声明使本次 move 失败重试
        // 换名,决不 REPLACE 覆盖对方产物。
        return move_file(src, dst, &mut budget, replace_file, cancel);
    }
    // 防御(实测:Windows `rename(dir, existing_file)` 会静默吞掉该文件):
    // dst 已存在且不是目录 → 不走目录 rename 快路径,直接报错让上层处理
    // (compute_completion_layout 的哨兵类型校验通常已把这种情况引回
    // fresh dedup,此处是最后防线)。
    if dst.exists() && !dst.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "destination exists and is not a directory",
        ));
    }
    if std::fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    let mut budget = RETRY_SLEEP_BUDGET;
    move_dir_recursive(src, dst, &mut budget, cancel)?;
    // 移空后清掉 src 残留骨架(空目录树);失败无害——完成路径的 staging
    // 清理(带重试)与启动清理兜底。
    if let Err(error) = std::fs::remove_dir_all(src)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        log_warn!(
            "[BT] moved directory skeleton cleanup failed for {}: {}",
            src.display(),
            error
        );
    }
    Ok(())
}

/// 移动单个文件:rename → 对 ERROR_SHARING_VIOLATION(32)/
/// ERROR_LOCK_VIOLATION(33) 在预算内退避重试(第三方独占句柄如 AV 扫描,
/// Rust 默认 FULL-share 句柄不触发)→ copy 兜底。
///
/// `replace` 语义:
/// - `true`(容器 merge 子文件,经 [`move_dir_recursive`]):rename 为
///   Windows `MoveFileExW(MOVEFILE_REPLACE_EXISTING)`,覆盖已存在 dst——
///   重试幂等必需:上次尝试可能留下**截断的**半拷贝子文件,必须能盖写。
///   dst 目录树属于本任务(哨兵复用校验 + create_dir_all 创建),无跨任务
///   覆盖风险。
/// - `false`(顶层文件 move):先以 `create_new(dst)` **原子占名**——两个
///   写者(并发 HTTP finalize、另一 BT 完成)竞争同名时后到者得
///   `AlreadyExists`,决不覆盖;成功后 rename/copy 覆盖的是**自己的**占位
///   文件。占名失败向上传播,completion 标 ERROR,自动重试 fresh dedup
///   换名,自愈。崩溃于占名与 rename 之间会遗留 0 字节占位孤儿(重试
///   dedup 自动避开),属可接受的罕见崩溃残留。
///
/// copy 成功但 remove_file(src) 失败(实测:share=READ 无 DELETE 的第三方
/// 句柄允许读、不允许删)→ 返回 Ok:dst 已是完整副本,任务目标达成;src
/// 残留在 staging 内由 staging 清理(带重试)与启动清理移除——绝不能因
/// "伪失败"把整次 completion 标 ERROR 触发无谓的重验重下。
pub(super) fn move_file(
    src: &Path,
    dst: &Path,
    budget: &mut u32,
    replace: bool,
    cancel: &CancellationToken,
) -> std::io::Result<()> {
    if cancel.is_cancelled() {
        return Err(move_stopped());
    }
    if !replace {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dst)
            .map(drop)?;
    }
    // 上次被打断的回滚可能在源旁边留下半截复制。
    discard_partial_copy(src);
    match rename_with_retry(src, dst, budget) {
        Ok(()) => Ok(()),
        Err(error) => copy_then_remove(src, dst, budget, replace, error, cancel),
    }
}

fn rename_with_retry(src: &Path, dst: &Path, budget: &mut u32) -> std::io::Result<()> {
    loop {
        match std::fs::rename(src, dst) {
            Ok(()) => return Ok(()),
            Err(e) => {
                // 错误码 32/33 = ERROR_SHARING_VIOLATION/ERROR_LOCK_VIOLATION,
                // 是 Win32 专属语义;Unix 的 errno 32/33 是 EPIPE/EDOM(rename
                // 不会返回,但 FUSE 等异常文件系统理论上可能),门控避免在
                // Unix 上对不可恢复错误做无意义的 2s 退避。
                #[cfg(windows)]
                let transient = matches!(e.raw_os_error(), Some(32) | Some(33));
                #[cfg(not(windows))]
                let transient = false;
                if !transient || *budget == 0 {
                    return Err(e);
                }
                *budget -= 1;
                std::thread::sleep(RETRY_DELAY);
            }
        }
    }
}

const PARTIAL_COPY_PREFIX: &str = ".fluxdown-copy-";

/// 复制到 `dst` 期间使用的同目录临时名：名字固定，重试时覆盖自己上次的半截。
fn partial_copy_path(dst: &Path) -> PathBuf {
    use std::hash::{DefaultHasher, Hash as _, Hasher as _};

    let mut hasher = DefaultHasher::new();
    dst.file_name().hash(&mut hasher);
    dst.with_file_name(format!("{PARTIAL_COPY_PREFIX}{:016x}", hasher.finish()))
}

/// 清掉复制到 `path` 时被打断留下的临时文件。
pub(crate) fn discard_partial_copy(path: &Path) {
    let partial = partial_copy_path(path);
    if let Err(error) = std::fs::remove_file(&partial)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        log_warn!(
            "[BT] partial copy cleanup failed for {}: {}",
            partial.display(),
            error
        );
    }
}

fn move_stopped() -> std::io::Error {
    std::io::Error::other("the move was stopped before it finished")
}

/// [`move_file`] 的复制兜底：先复制到临时名，落盘后改成正式名，最后删源。正式名下始终是完整
/// 文件，搬移或回滚在任何一步被打断，续搬都不会拿半截文件覆盖完整的那份。
pub(super) fn copy_then_remove(
    src: &Path,
    dst: &Path,
    budget: &mut u32,
    replace: bool,
    rename_error: std::io::Error,
    cancel: &CancellationToken,
) -> std::io::Result<()> {
    let partial = partial_copy_path(dst);
    // 副本带源文件的权限：上次留下的只读半截无法覆盖，先删掉。
    discard_partial_copy(dst);
    let copied =
        std::fs::copy(src, &partial).and_then(|_| crate::output::sync_copied_file(&partial));
    if cancel.is_cancelled() {
        return Err(move_stopped());
    }
    match copied.and_then(|()| rename_with_retry(&partial, dst, budget)) {
        Ok(()) => {
            if let Some(parent) = dst.parent()
                && let Err(error) = crate::bt_durability::sync_dir(parent)
            {
                // Windows 需要管理员权限，部分网络卷不支持：只是断电保护变弱。
                tracing::debug!(path = %parent.display(), %error, "moved file name was not flushed");
            }
            if let Err(e) = std::fs::remove_file(src) {
                log_info!(
                    "[BT] move_file: copied but could not remove src '{}' ({}); leaving residue for staging cleanup",
                    src.display(),
                    e
                );
            }
            Ok(())
        }
        Err(copy_err) => {
            log_warn!(
                "[BT] copy fallback failed for {} → {}: {}",
                src.display(),
                dst.display(),
                copy_err
            );
            discard_partial_copy(dst);
            // 只清自己的占位；`replace` 时目标是已有文件，可能是唯一的完整副本。
            if !replace
                && let Err(error) = std::fs::remove_file(dst)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                log_warn!(
                    "[BT] incomplete copy cleanup failed for {}: {}",
                    dst.display(),
                    error
                );
            }
            // 跨卷本来就不能 rename，根因是复制失败（如磁盘已满）；其余报更早的 rename 错误。
            if rename_error.kind() == std::io::ErrorKind::CrossesDevices {
                Err(copy_err)
            } else {
                Err(rename_error)
            }
        }
    }
}

/// 递归逐文件移动目录内容(merge 语义:dst 已存在目录 → 并入;实测
/// create_dir_all 对已存在目录 Ok、对已存在同名文件 Err(AlreadyExists))。
/// 单个子项失败**不中止兄弟项**(尽量多移,减少下一轮重试量),记录首个
/// 错误于循环结束后返回——上层将本次 completion 标 ERROR 并保留重试。
pub(super) fn move_dir_recursive(
    src: &Path,
    dst: &Path,
    budget: &mut u32,
    cancel: &CancellationToken,
) -> std::io::Result<()> {
    crate::path_guard::ensure_dir_sync(dst)?;
    let mut first_err: Option<std::io::Error> = None;
    for entry in std::fs::read_dir(src)? {
        if cancel.is_cancelled() {
            return Err(move_stopped());
        }
        let entry = entry?;
        // 被打断的复制留下的半截，随空目录一起清掉。
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(PARTIAL_COPY_PREFIX)
        {
            continue;
        }
        let child_dst = dst.join(entry.file_name());
        let result = match entry.file_type() {
            Ok(t) if t.is_dir() => move_dir_recursive(&entry.path(), &child_dst, budget, cancel),
            Ok(_) => move_file(&entry.path(), &child_dst, budget, true, cancel),
            Err(e) => Err(e),
        };
        if let Err(e) = result
            && first_err.is_none()
        {
            first_err = Some(e);
        }
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CompletionMoveOutcome {
    Moved,
    PriorSuccess,
    MissingSource,
}

pub(super) fn remove_completion_src_residue(src: &Path) {
    let result = if src.is_dir() {
        std::fs::remove_dir_all(src)
    } else {
        std::fs::remove_file(src)
    };
    if let Err(error) = result
        && error.kind() != std::io::ErrorKind::NotFound
    {
        log_warn!(
            "[BT] verified completion residue cleanup failed for {}: {}",
            src.display(),
            error
        );
    }
}

pub(super) async fn record_completion_kind(
    db: &Db,
    id: &str,
    path: &Path,
) -> Result<(), DownloadError> {
    let kind = tokio::fs::metadata(path).await?;
    db.update_task_directory(id, kind.is_dir()).await?;
    Ok(())
}

pub(super) async fn completion_path_busy(db: &Db, path: &Path) -> bool {
    let busy = db.is_bt_move_path(path).await || db.intermediate_outputs.overlaps(path).await;
    #[cfg(feature = "plugins")]
    let busy = busy || db.completion_hook_outputs.overlaps(path).await;
    busy
}

pub(super) async fn plan_completion_outputs(
    db: &Db,
    input: CompletionLayoutInput<'_>,
) -> Result<Option<PlannedCompletion>, DownloadError> {
    use crate::publication::linked_path_in;

    let _publication = db.lock_bt_publication().await?;
    let busy = |path: &Path| {
        DownloadError::Other(format!("file operations are busy at {}", path.display()))
    };
    let linked = |path: &Path| {
        DownloadError::Other(format!(
            "cannot replace a file referenced by a completed download: {}",
            path.display()
        ))
    };

    // A lease on the directory itself blocks all numbered alternatives.
    if db.moving_outputs.contains(input.save_dir).await
        || db.intermediate_outputs.contains(input.save_dir).await
    {
        return Err(busy(input.save_dir));
    }
    #[cfg(feature = "plugins")]
    if db.completion_hook_outputs.contains(input.save_dir).await {
        return Err(busy(input.save_dir));
    }
    if completion_path_busy(db, input.stage_dir).await {
        return Err(busy(input.stage_dir));
    }

    let links = db.reused_file_paths().await?;
    if linked_path_in(&links, input.stage_dir, &[]).await {
        return Err(linked(input.stage_dir));
    }
    let mut claimed = Cow::Borrowed(input.claimed);
    let mut reuse_top = input.reuse_top;
    let layout = loop {
        let Some(layout) = compute_completion_layout(CompletionLayoutInput {
            claimed: &claimed,
            reuse_top,
            ..input
        })?
        else {
            return Ok(None);
        };
        if layout.task_owned_container {
            break layout;
        }
        let mut retry = false;
        for item in &layout.moves {
            if completion_path_busy(db, &item.dst).await
                || linked_path_in(&links, &item.dst, &[]).await
            {
                if input
                    .reuse_flat
                    .is_some_and(|paths| paths.contains_key(&item.src))
                {
                    return Err(busy(&item.dst));
                }
                let name = crate::path_guard::file_name(&item.dst)?;
                if !claimed.to_mut().insert(name.to_lowercase()) {
                    return Err(busy(&item.dst));
                }
                retry = true;
            }
        }
        if !retry {
            break layout;
        }
        reuse_top = None;
    };

    let mut paths = vec![input.stage_dir.to_owned()];
    let mut overwrite_dsts = HashSet::new();
    if layout.task_owned_container {
        let top = input.save_dir.join(&layout.top_level_name);
        if completion_path_busy(db, &top).await {
            return Err(busy(&top));
        }
        if input.allow_overwrite && top.is_file() {
            if linked_path_in(&links, &top, &[]).await {
                return Err(linked(&top));
            }
            overwrite_dsts.insert(top.clone());
        }
        paths.push(top);
    } else {
        paths.extend(layout.moves.iter().map(|item| item.dst.clone()));
    }
    for item in &layout.moves {
        // A previously moved, verified destination can be used when the
        // source is missing. Never replace a linked child during retry.
        if item.src.exists() {
            if layout.task_owned_container
                && (input.allow_overwrite || input.reuse_top.is_some())
                && linked_path_in(&links, &item.dst, &[]).await
            {
                return Err(linked(&item.dst));
            }
            if input.allow_overwrite
                && item.dst.is_file()
                && !input
                    .reuse_flat
                    .is_some_and(|paths| paths.contains_key(&item.src))
            {
                overwrite_dsts.insert(item.dst.clone());
            }
        }
    }
    crate::publication::ensure_no_path_edits(db, paths.iter().map(PathBuf::as_path))
        .await
        .map_err(DownloadError::Other)?;
    Ok(Some(PlannedCompletion {
        layout,
        overwrite_dsts,
        leases: db.moving_outputs.protect_many(paths),
    }))
}

pub(super) fn move_completion_item(
    src: &Path,
    dst: &Path,
    expected_len: u64,
    retrying_completion: bool,
    task_owned_container: bool,
    dst_verified: bool,
) -> std::io::Result<CompletionMoveOutcome> {
    if !src.exists() {
        return if retrying_completion
            && dst_verified
            && dst.exists()
            && path_has_expected_file_len(dst, expected_len)
        {
            Ok(CompletionMoveOutcome::PriorSuccess)
        } else {
            Ok(CompletionMoveOutcome::MissingSource)
        };
    }

    if retrying_completion
        && task_owned_container
        && dst_verified
        && dst.exists()
        && path_has_expected_file_len(dst, expected_len)
    {
        remove_completion_src_residue(src);
        return Ok(CompletionMoveOutcome::PriorSuccess);
    }

    if !path_has_expected_file_len(src, expected_len) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "staged source length mismatch: expected {} bytes",
                expected_len
            ),
        ));
    }

    if let Some(parent) = dst.parent() {
        crate::path_guard::ensure_dir_sync(parent)?;
    }
    if retrying_completion && task_owned_container && dst.exists() {
        move_path_with_file_replace(src, dst, true, &CancellationToken::new())?;
    } else {
        move_path(src, dst)?;
    }
    Ok(CompletionMoveOutcome::Moved)
}

pub(super) fn resolve_completion_verify_path(
    staged_path: PathBuf,
    completion_moves: &[CompletionMove],
    dst_fallbacks: &HashSet<PathBuf>,
) -> PathBuf {
    if dst_fallbacks.is_empty() {
        return staged_path;
    }
    if let Some(dst) = completion_moves
        .iter()
        .find(|m| m.src == staged_path)
        .map(|m| &m.dst)
        .filter(|dst| dst_fallbacks.contains(*dst))
    {
        return dst.clone();
    }
    staged_path
}

/// 选择窗传来的落盘名：去首尾空白后为空 = 不改名；否则按文件名规则清洗成单段名字。
pub(super) fn accepted_custom_name(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    (!trimmed.is_empty()).then(|| crate::naming::sanitize_filename(trimmed))
}

/// 上次完成搬移后还没记成完成就被强杀：把已落盘的文件搬回暂存目录，之后照常校验并完成。
/// 不搬回的话，缺文件的暂存目录会整份重下，落盘时还会多出「(1)」。
///
/// 只搬能确认属于本任务、现在仍选中的文件：有完成哨兵、边车与种子一致、暂存里已没有、
/// 长度相符。只改名不复制；单个文件搬不动（如被占用）时留在原处重下。
///
/// `lock_wait` 限制等发布锁的时间；在 actor 里调用时必须给，插件工具可能占着它很久。
pub(crate) async fn restore_unfinished_completion(
    db: &Db,
    task_id: &str,
    (save_dir, stage_dir): (&Path, &Path),
    sidecar: PathBuf,
    info_hash: &str,
    lock_wait: Option<Duration>,
) -> Result<usize, DownloadError> {
    if db
        .get_config(&format!("bt_completion_top_{task_id}"))
        .await?
        .is_none()
    {
        return Ok(0);
    }
    let selected = db
        .load_bt_selected_files(task_id)
        .await?
        .unwrap_or_default();
    let (_, renames) = db
        .get_task_bt_file_state(task_id)
        .await?
        .unwrap_or_default();
    let (save, stage) = (save_dir.to_owned(), stage_dir.to_owned());
    let recorded = tokio::task::spawn_blocking(move || {
        let renames = crate::bt_task_files::parse_rename_table(&renames);
        crate::bt_partfile::load_landed_files(&sidecar, &save, &stage, &renames)
    })
    .await
    .map_err(|e| DownloadError::Other(format!("read landed BT files: {e}")))?
    .map_err(DownloadError::Other)?;
    let Some((recorded_hash, files)) = recorded else {
        return Ok(0);
    };
    if !recorded_hash.eq_ignore_ascii_case(info_hash) {
        return Ok(0);
    }
    let _publication = match lock_wait {
        Some(wait) => tokio::time::timeout(wait, db.lock_bt_publication())
            .await
            .map_err(|_| DownloadError::Other("file operations are busy".to_owned()))??,
        None => db.lock_bt_publication().await?,
    };
    let flat = super::flat_paths::FlatCompletionPaths::load(db, task_id).await?;
    let links = db.reused_file_paths().await?;
    let mut free = Vec::with_capacity(files.len());
    for file in files {
        // 取消勾选的留在保存目录：搬回暂存会随完成清理一起删掉。
        let wanted = selected.is_empty()
            || i32::try_from(file.file_id).is_ok_and(|id| selected.contains(&id));
        if wanted
            && !completion_path_busy(db, &file.dst).await
            && !crate::publication::linked_path_in(&links, &file.dst, &[]).await
        {
            free.push(file);
        }
    }
    if let Err(reason) =
        crate::publication::ensure_no_path_edits(db, free.iter().map(|f| f.dst.as_path())).await
    {
        return Err(DownloadError::Other(reason));
    }
    tokio::task::spawn_blocking(move || {
        let take_back = |file: &crate::bt_partfile::LandedFile| -> std::io::Result<bool> {
            let landed = std::fs::symlink_metadata(&file.dst)
                .is_ok_and(|meta| meta.is_file() && meta.len() == file.len);
            if !landed || std::fs::symlink_metadata(&file.staged).is_ok() {
                return Ok(false);
            }
            if let Some(flat) = &flat {
                let name = crate::path_guard::file_name(&file.dst)?;
                if flat.owned_file(name, &file.dst)?.is_none() {
                    return Ok(false);
                }
            }
            if let Some(parent) = file.staged.parent() {
                crate::path_guard::ensure_dir_sync(parent)?;
            }
            super::flat_paths::publish_flat_path(&file.dst, &file.staged, false)?;
            Ok(true)
        };
        let mut restored = 0;
        for file in &free {
            match take_back(file) {
                Ok(true) => restored += 1,
                Ok(false) => {}
                Err(error) => log_warn!("[BT] could not take back {}: {error}", file.dst.display()),
            }
        }
        restored
    })
    .await
    .map_err(|e| DownloadError::Other(format!("restore landed BT files: {e}")))
}

/// 状态 3 已落库：重试日志不再需要，清掉搬空的 staging。
///
/// Windows 上做种仍可能短暂占用 staging 内的句柄，因此重试几次；删不掉的留给启动清理。
pub(super) async fn clean_completed_staging(db: &Db, task_id: &str, stage_dir: &Path) {
    for prefix in ["bt_completion_top_", "bt_completion_flat_"] {
        if let Err(error) = db.delete_config(&format!("{prefix}{task_id}")).await {
            crate::logger::report_error("BT", "remove completion retry journal", &error);
        }
    }
    for attempt in 1u8..=4 {
        match tokio::fs::remove_dir_all(stage_dir).await {
            Ok(()) => return,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) if attempt == 4 => log_info!(
                "[BT] task={} staging dir '{}' could not be removed — left for startup cleanup: {}",
                short_id(task_id),
                stage_dir.display(),
                error
            ),
            Err(_) => tokio::time::sleep(Duration::from_millis(250)).await,
        }
    }
}

impl CompletionMove {
    pub(super) fn flat_name(&self) -> std::io::Result<Cow<'_, str>> {
        Ok(self
            .dst
            .file_name()
            .ok_or(std::io::ErrorKind::InvalidInput)?
            .to_string_lossy())
    }

    pub(super) fn flat_dirs(&self) -> std::io::Result<(&Path, &Path)> {
        Ok((flat_path_parent(&self.dst)?, flat_path_parent(&self.src)?))
    }
}
