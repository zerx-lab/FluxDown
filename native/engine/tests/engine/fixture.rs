//! 集成测试共享的临时目录清理。

use std::path::Path;
use std::time::Duration;

/// 删除测试临时目录。Windows 上 SQLite 连接池在 `drop` 后异步关闭，数据库文件
/// 句柄可能短暂未释放（ERROR_SHARING_VIOLATION = 32），有限重试后仍失败才判错。
pub async fn remove_fixture_dir(dir: &Path) {
    let mut attempt = 0;
    loop {
        match tokio::fs::remove_dir_all(dir).await {
            Ok(()) => return,
            Err(e) if e.raw_os_error() == Some(32) && attempt < 50 => {
                attempt += 1;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(e) => panic!("remove fixture {}: {e:?}", dir.display()),
        }
    }
}
