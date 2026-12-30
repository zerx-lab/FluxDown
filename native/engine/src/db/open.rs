//! 打开数据库与引擎独占写入租约。

use super::Backend;
use super::Db;
#[cfg(any(target_os = "ios", all(test, unix)))]
use super::ios_paths;
use crate::error::DbError;
use fs2::FileExt;
use sqlx::Any;
use sqlx::pool::PoolConnection;
use std::fs::File;
use std::fs::OpenOptions;
use std::path::Path;
use std::path::PathBuf;

/// SQLite 连接级 PRAGMA（在 after_connect 钩子中对每个新连接执行）。
/// foreign_keys=ON 是 sqlx-sqlite 的默认值，无需重复设置。
/// busy_timeout 让撞上写锁的连接在 5s 内自旋重试而非立即抛
/// SQLITE_BUSY（code 5, database is locked）——覆盖多任务并发落库 /
/// WAL checkpoint / 删除事务之间的瞬时写-写冲突。
/// synchronous=NORMAL（WAL 下的推荐档）：提交不再每次 fsync WAL，只在
/// checkpoint 时同步；进程崩溃不丢已提交事务，仅整机掉电可能丢失最近
/// 数秒的提交（数据库本身不会损坏）。下载进度/任务元数据可由续传重建，
/// 换来批量导入与进度落库的 fsync 开销归零。
/// cache_size（负值单位为 KiB）：23 万任务级别的库里 UUID 主键的 B 树随机访问，
/// 512KiB 页缓存几乎必然未命中并反复 pread；标准档 16MiB 足以容纳常用索引的热页。
/// 该值是「每连接」上限且按需增长（空库不预占），连接池上限 5 条；按本机有效内存
/// 分档（[`crate::mem_budget`]：<1.5GiB 取 4MiB、<3GiB 取 8MiB），在 after_connect
/// 中单独设置。
pub(super) const SQLITE_PRAGMAS: &str = "PRAGMA journal_mode=WAL;\
 PRAGMA synchronous=NORMAL;\
 PRAGMA busy_timeout=5000;\
 PRAGMA temp_store=MEMORY;\
 PRAGMA mmap_size=0;\
 PRAGMA wal_autocheckpoint=1000;";

pub(super) const POSTGRES_ENGINE_ADVISORY_LOCK: i64 = 0x464C_5558_444F_574E_i64;

/// 引擎唯一写入者租约。必须与 [`Db`] 一起保留到引擎完全关闭。
pub struct EngineWriteGuard {
    file: File,
    postgres_connection: Option<tokio::sync::Mutex<PoolConnection<Any>>>,
}

pub(crate) fn sqlite_url(path: &Path) -> String {
    let path = path.to_string_lossy();
    // Windows 对 `\\?\` 路径不做规范化，换成 `/` 就打不开；编码后由驱动还原成反斜杠。
    let separator = if path.starts_with(r"\\?\") {
        "%5C"
    } else {
        "/"
    };
    // 驱动会对路径做百分号解码，并把 `?` / `#` 当作分隔符。
    let path = path
        .replace('%', "%25")
        .replace('?', "%3F")
        .replace('#', "%23")
        .replace('\\', separator);
    format!("sqlite:{path}?mode=rwc")
}

/// 旧版没有转义路径：含 `%41` 之类的目录会把库建到解码后的位置。那里有库而这里没有时
/// 返回旧库路径；调用方必须迁移或报错，不能静默新建空库。
fn misplaced_database(db_path: &Path) -> Result<Option<PathBuf>, DbError> {
    let path = db_path.to_string_lossy();
    let decoded = crate::naming::percent_decode_bytes(path.as_bytes());
    let legacy = PathBuf::from(String::from_utf8_lossy(&decoded).into_owned());
    if legacy == db_path || db_path.try_exists()? || !legacy.try_exists()? {
        return Ok(None);
    }
    Ok(Some(legacy))
}

fn misplaced_error(db_path: &Path, legacy: &Path) -> DbError {
    DbError::MisplacedDatabase {
        expected: db_path.display().to_string(),
        found: legacy.display().to_string(),
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// 把旧版建在解码路径的库复制到正确位置，旧库原样保留。调用方必须已持有数据目录的写入租约。
///
/// 改名是最后一步：此前任何失败或崩溃都不会留下 `db_path`，下次启动重新迁移。
async fn migrate_misplaced_database(db_path: &Path) -> Result<(), DbError> {
    let Some(legacy) = misplaced_database(db_path)? else {
        return Ok(());
    };
    // 旧库所在目录有自己的租约文件：它也是别的数据目录，无法判断库归谁。
    // 目标旁有残留 WAL：SQLite 会把它回放进复制来的主库，造成损坏。
    if legacy.with_file_name("engine.lock").try_exists()?
        || with_suffix(db_path, "-wal").try_exists()?
    {
        return Err(misplaced_error(db_path, &legacy));
    }

    let source = Db::connect_uninitialized(&sqlite_url(&legacy)).await?;
    let checkpoint = source.wal_checkpoint().await;
    source.close().await;
    checkpoint?;
    // 还有未并入主库的提交（库被其他进程占用），只复制主库会丢数据。
    match std::fs::metadata(with_suffix(&legacy, "-wal")) {
        Ok(wal) if wal.len() > 0 => return Err(misplaced_error(db_path, &legacy)),
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }

    let (from, to) = (legacy.clone(), db_path.to_owned());
    tokio::task::spawn_blocking(move || copy_database(&from, &to))
        .await
        .map_err(std::io::Error::other)??;
    crate::logger::log_info!(
        "[db] copied database left by an older version from {} to {}",
        legacy.display(),
        db_path.display()
    );
    Ok(())
}

fn copy_database(from: &Path, to: &Path) -> std::io::Result<()> {
    let temp = with_suffix(to, ".migrating");
    let copied = std::fs::copy(from, &temp)
        .and_then(|_| OpenOptions::new().write(true).open(&temp)?.sync_all())
        // 不用 `rename_noreplace`：它在 exFAT 上先建 0 字节占位，此时崩溃会让下次启动
        // 把占位当成空库。写入租约已保证没有别人在建 `to`。
        .and_then(|()| std::fs::rename(&temp, to));
    if let Err(error) = copied {
        if let Err(cleanup) = std::fs::remove_file(&temp)
            && cleanup.kind() != std::io::ErrorKind::NotFound
        {
            crate::logger::report_warning("database", "remove partial database copy", &cleanup);
        }
        return Err(error);
    }
    #[cfg(unix)]
    if let Some(dir) = to.parent() {
        File::open(dir)?.sync_all()?;
    }
    Ok(())
}

pub(super) fn acquire_engine_file_lease(data_dir: &Path) -> Result<EngineWriteGuard, DbError> {
    std::fs::create_dir_all(data_dir)?;
    let lock_path: PathBuf = data_dir.join("engine.lock");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)?;
    if let Err(error) = file.try_lock_exclusive() {
        // Windows 上 fs2 返回 ERROR_LOCK_VIOLATION，std 不把它映射为 WouldBlock；
        // 与 fs2 自身的争用错误码比较才能识别「已有写入者」。
        let contended = error.kind() == std::io::ErrorKind::WouldBlock
            || (error.raw_os_error().is_some()
                && error.raw_os_error() == fs2::lock_contended_error().raw_os_error());
        if contended {
            return Err(DbError::WriterLeaseHeld(lock_path.display().to_string()));
        }
        return Err(DbError::Io(error));
    }
    Ok(EngineWriteGuard {
        file,
        postgres_connection: None,
    })
}

impl std::fmt::Debug for EngineWriteGuard {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EngineWriteGuard")
            .field("postgres", &self.postgres_connection.is_some())
            .finish_non_exhaustive()
    }
}

impl EngineWriteGuard {
    /// 校验写入者租约仍然有效，供宿主定期心跳调用。
    ///
    /// PostgreSQL 的 advisory lock 寿命等于持锁连接的寿命；连接被 LB/NAT/主备切换
    /// 断掉后，另一个实例即可拿到锁而本实例毫不知情。在持锁会话上重入加锁：
    /// 连接已断则 SQL 直接报错，会话仍在则重入成功（随即解一次锁保持计数平衡）。
    /// SQLite 后端的文件锁由内核随进程持有，无需校验。
    pub async fn verify_lease(&self) -> Result<(), DbError> {
        let Some(connection) = &self.postgres_connection else {
            return Ok(());
        };
        let mut connection = connection.lock().await;
        let still_held = sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_lock($1)")
            .bind(POSTGRES_ENGINE_ADVISORY_LOCK)
            .fetch_one(&mut **connection)
            .await?;
        if !still_held {
            return Err(DbError::WriterLeaseHeld(
                "PostgreSQL advisory lock lost".to_owned(),
            ));
        }
        sqlx::query("SELECT pg_advisory_unlock($1)")
            .bind(POSTGRES_ENGINE_ADVISORY_LOCK)
            .execute(&mut **connection)
            .await?;
        Ok(())
    }
}

impl Drop for EngineWriteGuard {
    fn drop(&mut self) {
        if let Err(error) = FileExt::unlock(&self.file) {
            // Closing the file releases the lease even if explicit unlocking fails.
            crate::logger::report_warning("database", "unlock engine writer lease", &error);
        }
    }
}

impl Db {
    /// 在 `dir` 目录下打开（不存在则创建）SQLite 数据库 `flux_down.db`。
    ///
    /// 桌面 App 的默认持久化路径；服务器端可改用 [`Db::connect`] 按 URL
    /// 连接 SQLite 或 PostgreSQL。
    pub async fn open(dir: &Path) -> Result<Self, DbError> {
        let db_path = dir.join("flux_down.db");
        // 没有写入租约，不能迁移。
        if let Some(legacy) = misplaced_database(&db_path)? {
            return Err(misplaced_error(&db_path, &legacy));
        }
        let url = sqlite_url(&db_path);
        Self::connect(&url).await
    }

    /// 打开 SQLite 数据库并在任何连接或 schema 变更前获取唯一写入者文件租约。
    pub async fn open_exclusive(dir: &Path) -> Result<(Self, EngineWriteGuard), DbError> {
        let guard = acquire_engine_file_lease(dir)?;
        let db_path = dir.join("flux_down.db");
        migrate_misplaced_database(&db_path).await?;
        let url = sqlite_url(&db_path);
        let db = Self::connect_uninitialized(&url).await?;
        db.init_schema().await?;
        #[cfg(any(target_os = "ios", all(test, unix)))]
        ios_paths::migrate(&db, dir).await?;
        Ok((db, guard))
    }

    /// 按连接 URL 打开数据库。
    ///
    /// - `sqlite:/path/to/db?mode=rwc` / `sqlite::memory:` → SQLite
    /// - `postgres://user:pass@host:5432/db` → PostgreSQL
    pub async fn connect(url: &str) -> Result<Self, DbError> {
        let db = Self::connect_uninitialized(url).await?;
        db.init_schema().await?;
        Ok(db)
    }

    /// 关闭连接池并等待所有连接释放（所有 clone 共享同一连接池）。
    ///
    /// 之后任何查询都会失败。用于需要立即释放数据库文件句柄的场景：Windows 上
    /// 仅 `drop` 时连接异步关闭，紧接着删除数据目录会撞 `ERROR_SHARING_VIOLATION`。
    pub async fn close(&self) {
        self.pool.close().await;
    }

    /// 获取本机文件租约；PostgreSQL 还会在 schema 初始化前获取全局 advisory lock。
    pub async fn connect_exclusive(
        url: &str,
        data_dir: &Path,
    ) -> Result<(Self, EngineWriteGuard), DbError> {
        let mut guard = acquire_engine_file_lease(data_dir)?;
        let db = Self::connect_uninitialized(url).await?;
        if db.backend == Backend::Postgres {
            let mut connection = db.pool.acquire().await?;
            let acquired = sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_lock($1)")
                .bind(POSTGRES_ENGINE_ADVISORY_LOCK)
                .fetch_one(&mut *connection)
                .await?;
            if !acquired {
                return Err(DbError::WriterLeaseHeld(
                    "PostgreSQL advisory lock".to_owned(),
                ));
            }
            connection.close_on_drop();
            guard.postgres_connection = Some(tokio::sync::Mutex::new(connection));
        }
        db.init_schema().await?;
        Ok((db, guard))
    }

    /// Manually run a WAL checkpoint to merge the write-ahead log back into the
    /// main database file.  Called when all downloads are idle (no active tasks)
    /// so the WAL doesn't grow unbounded and no background autocheckpoint causes
    /// unexpected disk I/O.  No-op on PostgreSQL (WAL is server-managed).
    pub async fn wal_checkpoint(&self) -> Result<(), DbError> {
        match self.backend {
            Backend::Sqlite => {
                sqlx::raw_sql("PRAGMA wal_checkpoint(TRUNCATE);")
                    .execute(&self.pool)
                    .await?;
            }
            Backend::Postgres => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::sqlite_url;
    use sqlx::sqlite::SqliteConnectOptions;
    use std::path::Path;

    #[test]
    fn verbatim_windows_paths_reach_sqlite_unchanged() -> Result<(), sqlx::Error> {
        for path in [
            r"\\?\C:\Users\a b\100%41 #1\flux_down.db",
            r"\\?\UNC\nas\share\flux_down.db",
        ] {
            let url = sqlite_url(Path::new(path));
            let options: SqliteConnectOptions = url.parse()?;
            assert_eq!(options.get_filename(), Path::new(path), "{url}");
        }
        assert_eq!(
            sqlite_url(Path::new(r"C:\data\flux_down.db")),
            "sqlite:C:/data/flux_down.db?mode=rwc"
        );
        Ok(())
    }
}
