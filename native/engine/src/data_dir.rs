//! Application data directory resolution.
//!
//! Determines where FluxDown stores persistent data (database, logs, NMH manifests).
//!
//! ## Strategy
//!
//! | Platform        | Mode      | Directory                                      |
//! |-----------------|-----------|-------------------------------------------------|
//! | Windows         | 便携版     | `<exe_dir>/portable_data/`                      |
//! | Windows         | 安装版     | `%LOCALAPPDATA%\FluxDown\`                      |
//! | Linux           | —          | `$XDG_DATA_HOME/fluxdown/`                      |
//! | macOS           | —          | `~/Library/Application Support/fluxdown/`        |
//! | Android         | —          | `/data/data/<package>/files/fluxdown/`           |
//!
//! ### 便携模式检测（仅 Windows）
//!
//! exe 同目录下存在 `portable` 标记文件即视为便携模式。
//! 与 agent `runtime.rs::portable_data_dir` 及更新器 `update/install/detect.rs` 的判定保持一致。
//!
//! ### 便携数据迁移（≤ v0.2.x → v0.3+）
//!
//! v0.3 以前，便携数据直接散落在 `<exe_dir>/` 根层（与 exe/DLL 混在一起）。
//! 升级后首次启动时，旧文件自动迁移到 `portable_data/` 子目录：
//!
//! - 迁移幂等——目标已存在则跳过，进程内至多执行一次；
//! - SQLite 三件套（`flux_down.db` / `-wal` / `-shm`）作为原子组迁移，
//!   WAL 持有未 checkpoint 的事务，先于主库搬移，任何一步中断后下次启动都能接上；
//! - 失败的条目原地保留并记录到 `<portable_data>/migration_errors.log`
//!   （GUI 进程无可见 stderr），下次启动自动重试；主库 rename 失败时额外写
//!   `.db_migration_pending` 哨兵，下次启动将本进程自建的空库备份后重试整组。

use std::path::{Path, PathBuf};

/// Marker file name — a zero-byte file placed next to the exe by the portable
/// ZIP distribution.  Matches the agent's `portable` checks
/// (`runtime.rs::portable_data_dir`, `update/install/detect.rs`).
#[cfg(target_os = "windows")]
const PORTABLE_MARKER: &str = "portable";

/// Errors that can occur while resolving the application data directory.
#[derive(Debug, thiserror::Error)]
pub enum DataDirError {
    /// Failed to create the resolved directory (or one of its ancestors).
    #[error("failed to create data directory {path}: {source}")]
    CreateDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Resolve the application data directory (for DB, logs, NMH manifests, etc.).
///
/// `explicit` overrides auto-detection when set (e.g. a CLI `--data-dir` flag
/// or a Server per-tenant directory); pass `None` to fall back to the
/// platform-specific auto-detection below (portable marker / `LOCALAPPDATA` /
/// XDG / macOS Application Support).
///
/// The returned path is guaranteed to exist (created if necessary).
///
/// # Examples
///
/// ```
/// use fluxdown_engine::data_dir::resolve_data_dir;
///
/// // Auto-detect the platform data directory.
/// let dir = resolve_data_dir(None).expect("data dir should be creatable");
/// assert!(dir.is_absolute() || dir.as_os_str() == ".");
/// ```
pub fn resolve_data_dir(explicit: Option<&Path>) -> Result<PathBuf, DataDirError> {
    let dir = match explicit {
        Some(path) => path.to_path_buf(),
        None => resolve_data_dir_inner(),
    };
    std::fs::create_dir_all(&dir).map_err(|source| DataDirError::CreateDir {
        path: dir.clone(),
        source,
    })?;
    Ok(dir)
}

/// Windows 便携版（exe 旁有 `portable` 标记文件）的数据目录 `<exe 目录>/portable_data`；
/// 安装版与其他平台返回 `None`。宿主据此对便携数据沿用所在文件夹的权限，不收紧 ACL。
///
/// # Examples
///
/// ```
/// use fluxdown_engine::data_dir::portable_data_dir;
///
/// if let Some(dir) = portable_data_dir() {
///     assert!(dir.ends_with("portable_data"));
/// }
/// ```
#[must_use]
pub fn portable_data_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        is_portable().then(|| exe_dir().join(PORTABLE_DATA_DIR))
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

fn resolve_data_dir_inner() -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        let base = std::env::var("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
                PathBuf::from(home).join(".local").join("share")
            });
        base.join("fluxdown")
    }

    #[cfg(target_os = "macos")]
    {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
        PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("fluxdown")
    }

    #[cfg(target_os = "windows")]
    {
        if is_portable() {
            let root = exe_dir();
            let new_dir = root.join(PORTABLE_DATA_DIR);
            migrate_portable_data(&root, &new_dir);
            return new_dir;
        }
        // Installed mode: use %LOCALAPPDATA%\FluxDown (always user-writable).
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local).join("FluxDown");
        }
        // Fallback: %APPDATA%\FluxDown
        if let Some(appdata) = std::env::var_os("APPDATA") {
            return PathBuf::from(appdata).join("FluxDown");
        }
        // Last resort: exe directory (may fail on write, but better than ".").
        exe_dir()
    }

    // Android: 应用内部存储 `/data/data/<package>/files/fluxdown`。
    // 包名 = 进程名（`/proc/self/cmdline` 首个 NUL 之前的内容）。
    // 该目录无需任何存储权限即可读写，原生 Android 宿主同样使用 `filesDir/fluxdown`。
    #[cfg(target_os = "android")]
    {
        match android_package_name() {
            Some(pkg) => PathBuf::from(format!("/data/data/{pkg}/files/fluxdown")),
            None => exe_dir(),
        }
    }

    // Catch-all for other platforms (e.g. iOS stubs) — should never
    // be reached in practice.
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "windows",
        target_os = "android"
    )))]
    {
        exe_dir()
    }
}

/// Android：从 `/proc/self/cmdline` 读取当前进程名（= 应用包名）。
/// 进程名可能带 `:subprocess` 后缀，取冒号前部分。
///
/// 供原生移动端宿主拼接应用专属外部目录等 Android 路径使用。
///
/// # Examples
///
/// ```ignore
/// // 仅在 Android 目标上可用
/// if let Some(pkg) = fluxdown_engine::data_dir::android_package_name() {
///     let dir = format!("/storage/emulated/0/Android/data/{pkg}/files/Download");
/// }
/// ```
#[cfg(target_os = "android")]
pub fn android_package_name() -> Option<String> {
    let raw = std::fs::read("/proc/self/cmdline").ok()?;
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let name = std::str::from_utf8(&raw[..end]).ok()?;
    let name = name.split(':').next().unwrap_or(name).trim();
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

/// 便携数据子目录名，位于 exe 所在目录内。
#[cfg(target_os = "windows")]
const PORTABLE_DATA_DIR: &str = "portable_data";

/// Windows portable detection: `portable` marker file exists next to the exe.
#[cfg(target_os = "windows")]
fn is_portable() -> bool {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        return dir.join(PORTABLE_MARKER).exists();
    }
    false
}

/// SQLite 主库文件名；`-wal` / `-shm` 为其伴生文件（见 [`migrate_db_group`]）。
#[cfg(any(target_os = "windows", test))]
const DB_FILE: &str = "flux_down.db";
#[cfg(any(target_os = "windows", test))]
const DB_WAL: &str = "flux_down.db-wal";
#[cfg(any(target_os = "windows", test))]
const DB_SHM: &str = "flux_down.db-shm";
/// 主库 rename 失败时写在新目录的哨兵：本进程随后会自建空库，
/// 下次启动凭它识别「新库是空壳」并重试迁移。
#[cfg(any(target_os = "windows", test))]
const DB_MIGRATION_PENDING: &str = ".db_migration_pending";

/// 独立迁移项（不含 DB 三件套——那组走 [`migrate_db_group`] 原子迁移）。
// 保留旧客户端数据目录的迁移名单，不能随 UI 工程移除而缩减。
#[cfg(any(target_os = "windows", test))]
const KNOWN_ITEMS: &[&str] = &[
    "settings.json",
    "logs",
    "icons",
    "bt_session",
    "plugins",
    "plugins-work",
    "bin",
];

/// 触发旧版便携布局（≤ v0.2.x，数据散落 exe 根层）→ `portable_data/` 的
/// 一次性迁移（`Once` 保证进程内至多执行一次）。
///
/// 由 [`resolve_data_dir`] 在 Windows 便携模式下调用，所有解析数据目录的宿主
/// （daemon / CLI `--local` 等）都会触发；旧布局已迁移过时为 no-op。
///
/// 失败处理：条目原地保留、写 stderr 并落盘
/// `<new_dir>/migration_errors.log`（GUI 进程 stderr 不可见，且文件 logger
/// 尚未初始化——`logs/` 目录本身就是迁移目标之一），下次启动自动重试。
#[cfg(target_os = "windows")]
fn migrate_portable_data(old_root: &Path, new_dir: &Path) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let failures = migrate_portable_layout(old_root, new_dir);
        if failures.is_empty() {
            return;
        }
        for msg in &failures {
            eprintln!("[便携迁移] {msg}");
        }
        persist_migration_failures(new_dir, &failures);
    });
}

/// 执行旧便携布局 → `portable_data/` 的迁移，返回失败描述列表（空 = 全部成功）。
///
/// 幂等：目标已存在的条目跳过。迁移通过 `rename` 完成，成功后源文件即被移除。
///
/// 并发语义：旧版本进程仍在运行（DB 句柄未释放）时 `rename` 因共享冲突失败，
/// 条目原地保留并记录，等下次启动重试；两个新版进程并发迁移无害——`rename`
/// 原子，输家仅多一条失败记录。
#[cfg(any(target_os = "windows", test))]
fn migrate_portable_layout(old_root: &Path, new_dir: &Path) -> Vec<String> {
    let mut failures = Vec::new();
    if let Err(e) = std::fs::create_dir_all(new_dir) {
        failures.push(format!("创建目录失败 {}: {e}", new_dir.display()));
        return failures;
    }
    let pending = new_dir.join(DB_MIGRATION_PENDING).exists();
    migrate_db_group(old_root, new_dir, &mut failures);
    for name in KNOWN_ITEMS {
        let old_path = old_root.join(name);
        let new_path = new_dir.join(name);
        if pending && old_path.exists() {
            // 主库迁移失败那次启动里引擎预建的空目录；remove_dir 只删空目录，非空则保留。
            if let Err(error) = std::fs::remove_dir(&new_path)
                && !matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
                )
            {
                failures.push(format!("清理空目录失败 {}: {error}", new_path.display()));
            }
        }
        if old_path.exists()
            && !new_path.exists()
            && let Err(e) = std::fs::rename(&old_path, &new_path)
        {
            failures.push(format!(
                "移动失败 {} → {}: {e}",
                old_path.display(),
                new_path.display()
            ));
        }
    }
    if failures.is_empty()
        && let Err(error) = std::fs::remove_file(new_dir.join(DB_MIGRATION_PENDING))
        && error.kind() != std::io::ErrorKind::NotFound
    {
        failures.push(format!("清除迁移哨兵失败 {}: {error}", new_dir.display()));
    }
    failures
}

/// SQLite 三件套（主库 / WAL / SHM）原子组迁移。
///
/// WAL 持有未 checkpoint 的最近事务，新目录里的主库一旦缺了它就会静默丢失最近
/// 提交。主库是否已在新目录是「迁移完成」的唯一标志，所以 WAL 必须先到位：
///
/// - 旧主库不存在（含孤儿 WAL）或新主库已存在 → 整组跳过，绝不单独搬 WAL；
/// - WAL rename 失败 → 什么都没动，整组放弃；
/// - 主库 rename 失败 → WAL 搬回原位，下次启动重试整组；
/// - 上次在两步之间中断（旧侧只剩主库、新侧只有 WAL）→ 直接续搬主库；
/// - SHM 是共享内存索引，SQLite 会按需重建——失败仅记录、不回滚。
#[cfg(any(target_os = "windows", test))]
fn migrate_db_group(old_root: &Path, new_dir: &Path, failures: &mut Vec<String>) {
    migrate_db_group_with(old_root, new_dir, failures, &|from, to| {
        std::fs::rename(from, to)
    });
}

/// 测试借此注入改名失败与中断。
#[cfg(any(target_os = "windows", test))]
type Rename<'a> = &'a dyn Fn(&Path, &Path) -> std::io::Result<()>;

#[cfg(any(target_os = "windows", test))]
fn migrate_db_group_with(
    old_root: &Path,
    new_dir: &Path,
    failures: &mut Vec<String>,
    rename: Rename<'_>,
) {
    let old_db = old_root.join(DB_FILE);
    let new_db = new_dir.join(DB_FILE);
    let old_wal = old_root.join(DB_WAL);
    let new_wal = new_dir.join(DB_WAL);
    if !old_db.exists() {
        return;
    }
    // 新库存在且无哨兵 → 已迁移（或用户在新布局下使用过），绝不覆盖。
    // 有哨兵 → 新库是上次迁移失败后本进程自建的空库，备份后重试。
    if new_db.exists() && !new_dir.join(DB_MIGRATION_PENDING).exists() {
        return;
    }
    // 两侧都有 WAL 时，旧主库旁边那份才属于它，新侧的不能被覆盖也不能混用。
    if (new_db.exists() || (old_wal.exists() && new_wal.exists()))
        && let Err(e) = backup_fresh_db(new_dir, rename)
    {
        failures.push(e);
        mark_migration_pending(new_dir, failures);
        return;
    }
    if old_wal.exists()
        && let Err(e) = rename(&old_wal, &new_wal)
    {
        failures.push(format!(
            "移动失败 {} → {}: {e}",
            old_wal.display(),
            new_wal.display()
        ));
        mark_migration_pending(new_dir, failures);
        return;
    }
    if let Err(e) = rename(&old_db, &new_db) {
        failures.push(format!(
            "移动失败 {} → {}: {e}",
            old_db.display(),
            new_db.display()
        ));
        // 旧主库已不在：另一个进程抢先搬走了它，WAL 必须留在新目录陪它。
        if old_db.exists() {
            restore_wal(&new_wal, &old_wal, failures, rename);
            mark_migration_pending(new_dir, failures);
        }
        return;
    }
    let old_shm = old_root.join(DB_SHM);
    let new_shm = new_dir.join(DB_SHM);
    if old_shm.exists()
        && !new_shm.exists()
        && let Err(e) = std::fs::rename(&old_shm, &new_shm)
    {
        failures.push(format!(
            "移动失败 {} → {}: {e}",
            old_shm.display(),
            new_shm.display()
        ));
    }
}

/// 引擎随后会在新目录自建空库；哨兵让下次启动识别并重试。
#[cfg(any(target_os = "windows", test))]
fn mark_migration_pending(new_dir: &Path, failures: &mut Vec<String>) {
    if let Err(error) = std::fs::write(new_dir.join(DB_MIGRATION_PENDING), b"") {
        failures.push(format!("写迁移哨兵失败 {}: {error}", new_dir.display()));
    }
}

/// 主库没搬成时把 WAL 送回旧主库旁边。留在新目录会被引擎随后自建的空库清掉，
/// 所以改名失败时退回复制。
#[cfg(any(target_os = "windows", test))]
fn restore_wal(new_wal: &Path, old_wal: &Path, failures: &mut Vec<String>, rename: Rename<'_>) {
    if !new_wal.exists() {
        return;
    }
    if let Err(e) = rename(new_wal, old_wal) {
        failures.push(format!(
            "回滚失败 {} → {}: {e}",
            new_wal.display(),
            old_wal.display()
        ));
        if let Err(e) = std::fs::copy(new_wal, old_wal) {
            failures.push(format!(
                "回滚复制失败 {} → {}: {e}",
                new_wal.display(),
                old_wal.display()
            ));
        }
    }
}

/// 把本进程在迁移失败后新建的空库三件套改名备份，给旧库让位。
/// 备份而非删除：万一新库里已有用户数据也不会丢。
///
/// 主库最后改名：中断后若只剩新库的 WAL，下次启动会把它误认成旧主库已搬到位的 WAL。
/// 中途失败则全部改回，否则引擎会打开一个缺 WAL 的新库。
#[cfg(any(target_os = "windows", test))]
fn backup_fresh_db(new_dir: &Path, rename: Rename<'_>) -> Result<(), String> {
    let ts = chrono::Local::now().format("%Y%m%d%H%M%S");
    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
    for name in [DB_WAL, DB_SHM, DB_FILE] {
        let src = new_dir.join(name);
        if !src.exists() {
            continue;
        }
        let dst = new_dir.join(format!("{name}.pre_migration_{ts}"));
        if let Err(e) = rename(&src, &dst) {
            let mut message = format!("备份新库失败 {} → {}: {e}", src.display(), dst.display());
            for (src, dst) in moved.iter().rev() {
                if let Err(e) = rename(dst, src) {
                    message.push_str(&format!(
                        "；还原失败 {} → {}: {e}",
                        dst.display(),
                        src.display()
                    ));
                }
            }
            return Err(message);
        }
        moved.push((src, dst));
    }
    Ok(())
}

/// 迁移失败信息落盘：`<new_dir>/migration_errors.log`（追加）。
///
/// 放数据目录根层而非 `logs/`——迁移失败时若在此处预创建 `logs/` 目录，
/// 会让下次启动误判 `logs` 已迁移而永久跳过它。
#[cfg(any(target_os = "windows", test))]
fn persist_migration_failures(new_dir: &Path, failures: &[String]) {
    use std::io::Write;
    let path = new_dir.join("migration_errors.log");
    let mut file = match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) => {
            eprintln!("[便携迁移] 打开迁移诊断失败 {}: {error}", path.display());
            return;
        }
    };
    let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
    for msg in failures {
        if let Err(error) = writeln!(file, "{ts} [便携迁移] {msg}") {
            eprintln!("[便携迁移] 写迁移诊断失败: {error}; {msg}");
        }
    }
}

/// Returns the exe's parent directory, falling back to CWD or ".".
#[allow(dead_code)]
fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::{
        DB_FILE, DB_MIGRATION_PENDING, DB_SHM, DB_WAL, migrate_db_group, migrate_db_group_with,
        migrate_portable_layout, persist_migration_failures,
    };
    use std::fs;
    use std::path::{Path, PathBuf};

    fn fresh_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_portable_migrate_{name}_{}",
            std::process::id()
        ));

        if let Err(error) = fs::remove_dir_all(&dir) {
            assert_eq!(
                error.kind(),
                std::io::ErrorKind::NotFound,
                "clean test path: {error}"
            );
        }
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    #[test]
    fn migrates_known_items_and_db_group() {
        let root = fresh_root("fresh");
        let new_dir = root.join("portable_data");
        write(&root.join(DB_FILE), "db");
        write(&root.join(DB_WAL), "wal");
        write(&root.join(DB_SHM), "shm");
        write(&root.join("settings.json"), "{}");
        write(&root.join("icons").join("custom_icon.ico"), "ico");
        write(&root.join("logs").join("fluxdown_2026-01-01.log"), "log");
        // exe 根层的非数据文件（exe/DLL）不在清单内，必须原地保留。
        write(&root.join("flux_down.exe"), "bin");

        let failures = migrate_portable_layout(&root, &new_dir);
        assert!(failures.is_empty(), "{failures:?}");
        assert_eq!(fs::read_to_string(new_dir.join(DB_FILE)).unwrap(), "db");
        assert_eq!(fs::read_to_string(new_dir.join(DB_WAL)).unwrap(), "wal");
        assert_eq!(fs::read_to_string(new_dir.join(DB_SHM)).unwrap(), "shm");
        assert!(new_dir.join("icons").join("custom_icon.ico").exists());
        assert!(
            new_dir
                .join("logs")
                .join("fluxdown_2026-01-01.log")
                .exists()
        );
        assert!(!root.join(DB_FILE).exists());
        assert!(!root.join("icons").exists());
        assert!(root.join("flux_down.exe").exists());

        if let Err(error) = fs::remove_dir_all(&root)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("best-effort test directory cleanup: {error}");
        }
    }

    #[test]
    fn second_run_is_noop() {
        let root = fresh_root("idempotent");
        let new_dir = root.join("portable_data");
        write(&root.join(DB_FILE), "db");
        write(&root.join("settings.json"), "{}");
        assert!(migrate_portable_layout(&root, &new_dir).is_empty());
        let failures = migrate_portable_layout(&root, &new_dir);
        assert!(failures.is_empty(), "{failures:?}");
        assert_eq!(fs::read_to_string(new_dir.join(DB_FILE)).unwrap(), "db");

        if let Err(error) = fs::remove_dir_all(&root)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("best-effort test directory cleanup: {error}");
        }
    }

    #[test]
    fn existing_target_is_never_overwritten() {
        let root = fresh_root("keep_target");
        let new_dir = root.join("portable_data");
        write(&root.join("settings.json"), "old");
        write(&new_dir.join("settings.json"), "new");
        let failures = migrate_portable_layout(&root, &new_dir);
        assert!(failures.is_empty(), "{failures:?}");
        // 新数据保留，旧文件原地不动。
        assert_eq!(
            fs::read_to_string(new_dir.join("settings.json")).unwrap(),
            "new"
        );
        assert_eq!(
            fs::read_to_string(root.join("settings.json")).unwrap(),
            "old"
        );

        if let Err(error) = fs::remove_dir_all(&root)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("best-effort test directory cleanup: {error}");
        }
    }

    #[test]
    fn orphan_wal_is_never_moved_alone() {
        let root = fresh_root("orphan_wal");
        let new_dir = root.join("portable_data");
        fs::create_dir_all(&new_dir).unwrap();
        write(&root.join(DB_WAL), "wal");
        let mut failures = Vec::new();
        migrate_db_group(&root, &new_dir, &mut failures);
        assert!(failures.is_empty(), "{failures:?}");
        assert!(root.join(DB_WAL).exists());
        assert!(!new_dir.join(DB_WAL).exists());

        if let Err(error) = fs::remove_dir_all(&root)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("best-effort test directory cleanup: {error}");
        }
    }

    #[test]
    fn db_group_skipped_when_new_db_exists() {
        let root = fresh_root("group_skip");
        let new_dir = root.join("portable_data");
        write(&root.join(DB_FILE), "old-db");
        write(&root.join(DB_WAL), "old-wal");
        write(&new_dir.join(DB_FILE), "new-db");
        let mut failures = Vec::new();
        migrate_db_group(&root, &new_dir, &mut failures);
        assert!(failures.is_empty(), "{failures:?}");
        // 新主库不被覆盖，旧三件套原地保留——绝不把旧 WAL 混到新主库旁。
        assert_eq!(fs::read_to_string(new_dir.join(DB_FILE)).unwrap(), "new-db");
        assert!(root.join(DB_FILE).exists());
        assert!(root.join(DB_WAL).exists());
        assert!(!new_dir.join(DB_WAL).exists());

        if let Err(error) = fs::remove_dir_all(&root)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("best-effort test directory cleanup: {error}");
        }
    }

    #[test]
    fn fresh_db_left_by_failed_rename_is_replaced_on_retry() {
        let root = fresh_root("retry_sentinel");
        let new_dir = root.join("portable_data");
        write(&root.join(DB_FILE), "old-db");
        write(&root.join("settings.json"), "old-settings");
        // 上次启动：主库 rename 失败 → 哨兵，引擎随后自建空库与空目录。
        write(&new_dir.join(super::DB_MIGRATION_PENDING), "");
        write(&new_dir.join(DB_FILE), "empty-db");
        fs::create_dir_all(new_dir.join("plugins")).unwrap();
        fs::create_dir_all(root.join("plugins")).unwrap();
        write(&root.join("plugins").join("a.js"), "x");
        let failures = migrate_portable_layout(&root, &new_dir);
        assert!(failures.is_empty(), "{failures:?}");
        assert_eq!(fs::read_to_string(new_dir.join(DB_FILE)).unwrap(), "old-db");
        assert!(new_dir.join("plugins").join("a.js").exists());
        assert!(!new_dir.join(super::DB_MIGRATION_PENDING).exists());

        if let Err(error) = fs::remove_dir_all(&root)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("best-effort test directory cleanup: {error}");
        }
    }

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    /// 旧布局目录：主库里有 1 行，另有 1 行只存在于 WAL。
    async fn legacy_root_with_uncheckpointed_row(name: &str) -> TestResult<PathBuf> {
        use sqlx::{ConnectOptions, Connection};
        let root = fresh_root(name);
        let source = root.join("source.db");
        let mut db = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&source)
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .pragma("wal_autocheckpoint", "0")
            .connect()
            .await?;
        for statement in [
            "CREATE TABLE tasks (id INTEGER)",
            "INSERT INTO tasks VALUES (1)",
            "PRAGMA wal_checkpoint(TRUNCATE)",
            "INSERT INTO tasks VALUES (2)",
        ] {
            sqlx::query(statement).execute(&mut db).await?;
        }
        // 连接仍打开时复制，等同进程被杀后留下的文件：正常关闭会 checkpoint 并删除 WAL。
        fs::copy(&source, root.join(DB_FILE))?;
        fs::copy(root.join("source.db-wal"), root.join(DB_WAL))?;
        db.close().await?;
        Ok(root)
    }

    async fn row_count(db: &Path) -> TestResult<i64> {
        use sqlx::{ConnectOptions, Connection};
        let mut db = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(db)
            .connect()
            .await?;
        let rows = sqlx::query_scalar("SELECT COUNT(*) FROM tasks")
            .fetch_one(&mut db)
            .await?;
        db.close().await?;
        Ok(rows)
    }

    #[tokio::test]
    async fn migration_interrupted_at_any_rename_keeps_the_latest_commit() -> TestResult {
        for completed in 0..=2 {
            let root = legacy_root_with_uncheckpointed_row(&format!("crash_{completed}")).await?;
            let new_dir = root.join("portable_data");
            fs::create_dir_all(&new_dir)?;
            let renames = std::cell::Cell::new(0);
            let crash = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                migrate_db_group_with(&root, &new_dir, &mut Vec::new(), &|from, to| {
                    assert!(renames.get() < completed, "simulated crash");
                    renames.set(renames.get() + 1);
                    fs::rename(from, to)
                });
            }));
            assert_eq!(crash.is_err(), completed < 2);

            let failures = migrate_portable_layout(&root, &new_dir);
            assert!(failures.is_empty(), "{failures:?}");
            assert_eq!(
                row_count(&new_dir.join(DB_FILE)).await?,
                2,
                "commit lost after a crash following {completed} renames"
            );
            fs::remove_dir_all(&root)?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn wal_moved_without_its_database_is_completed_on_the_next_start() -> TestResult {
        let root = legacy_root_with_uncheckpointed_row("wal_only_moved").await?;
        let new_dir = root.join("portable_data");
        fs::create_dir_all(&new_dir)?;
        fs::rename(root.join(DB_WAL), new_dir.join(DB_WAL))?;

        let failures = migrate_portable_layout(&root, &new_dir);
        assert!(failures.is_empty(), "{failures:?}");
        assert!(!root.join(DB_FILE).exists());
        assert_eq!(row_count(&new_dir.join(DB_FILE)).await?, 2);
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    /// 主库改名失败；`wal_stuck` 时搬过去的 WAL 也改不回来。
    fn migrate_with_locked_database(root: &Path, new_dir: &Path, wal_stuck: bool) -> Vec<String> {
        let mut failures = Vec::new();
        migrate_db_group_with(root, new_dir, &mut failures, &|from, to| {
            if from == root.join(DB_FILE) || (wal_stuck && from == new_dir.join(DB_WAL)) {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            fs::rename(from, to)
        });
        failures
    }

    #[tokio::test]
    async fn failed_database_rename_puts_the_wal_back() -> TestResult {
        for wal_stuck in [false, true] {
            let root = legacy_root_with_uncheckpointed_row(&format!("locked_{wal_stuck}")).await?;
            let new_dir = root.join("portable_data");
            fs::create_dir_all(&new_dir)?;
            let wal = fs::read(root.join(DB_WAL))?;

            let failures = migrate_with_locked_database(&root, &new_dir, wal_stuck);
            assert!(!failures.is_empty());
            assert!(root.join(DB_FILE).exists());
            assert_eq!(fs::read(root.join(DB_WAL))?, wal);
            assert!(!new_dir.join(DB_FILE).exists());
            assert!(new_dir.join(DB_MIGRATION_PENDING).exists());

            // 引擎随后在新目录自建空库；下次启动仍须换回旧库且不混入新库的 WAL。
            write(&new_dir.join(DB_FILE), "fresh-db");
            write(&new_dir.join(DB_WAL), "fresh-wal");
            let failures = migrate_portable_layout(&root, &new_dir);
            assert!(failures.is_empty(), "{failures:?}");
            assert_eq!(row_count(&new_dir.join(DB_FILE)).await?, 2);
            fs::remove_dir_all(&root)?;
        }
        Ok(())
    }

    /// 两个进程同时迁移：输家发现主库已被搬走时，不能再把 WAL 从它身边拿走。
    #[test]
    fn losing_a_migration_race_leaves_the_wal_with_the_database() -> TestResult {
        let root = fresh_root("race");
        let new_dir = root.join("portable_data");
        fs::create_dir_all(&new_dir)?;
        write(&root.join(DB_FILE), "db");
        write(&root.join(DB_WAL), "wal");
        migrate_db_group_with(&root, &new_dir, &mut Vec::new(), &|from, to| {
            fs::rename(from, to)?;
            if from == root.join(DB_FILE) {
                return Err(std::io::ErrorKind::NotFound.into());
            }
            Ok(())
        });
        assert_eq!(fs::read_to_string(new_dir.join(DB_FILE))?, "db");
        assert_eq!(fs::read_to_string(new_dir.join(DB_WAL))?, "wal");
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    /// 备份自建空库时中断，不能让下次启动把空库的 WAL 配给旧主库。
    #[test]
    fn interrupted_fresh_db_backup_never_pairs_its_wal_with_the_old_database() -> TestResult {
        for completed in 0..=3 {
            let root = fresh_root(&format!("backup_crash_{completed}"));
            let new_dir = root.join("portable_data");
            write(&root.join(DB_FILE), "old-db");
            write(&new_dir.join(DB_MIGRATION_PENDING), "");
            write(&new_dir.join(DB_FILE), "fresh-db");
            write(&new_dir.join(DB_WAL), "fresh-wal");
            let renames = std::cell::Cell::new(0);
            let crash = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                migrate_db_group_with(&root, &new_dir, &mut Vec::new(), &|from, to| {
                    assert!(renames.get() < completed, "simulated crash");
                    renames.set(renames.get() + 1);
                    fs::rename(from, to)
                });
            }));
            assert_eq!(crash.is_err(), completed < 3);

            let failures = migrate_portable_layout(&root, &new_dir);
            assert!(failures.is_empty(), "{failures:?}");
            assert_eq!(fs::read_to_string(new_dir.join(DB_FILE))?, "old-db");
            assert!(!new_dir.join(DB_WAL).exists());
            fs::remove_dir_all(&root)?;
        }
        Ok(())
    }

    #[test]
    fn failures_are_persisted_to_data_dir_root() {
        let root = fresh_root("persist");
        let new_dir = root.join("portable_data");
        fs::create_dir_all(&new_dir).unwrap();
        persist_migration_failures(&new_dir, &["boom".to_string()]);
        let content = fs::read_to_string(new_dir.join("migration_errors.log")).unwrap();
        assert!(content.contains("[便携迁移] boom"), "{content}");
        // 不得预创建 logs/ 目录（会让下次启动误判 logs 已迁移）。
        assert!(!new_dir.join("logs").exists());

        if let Err(error) = fs::remove_dir_all(&root)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("best-effort test directory cleanup: {error}");
        }
    }
}
