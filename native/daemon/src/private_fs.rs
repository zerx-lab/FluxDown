//! 数据目录 / 凭据文件的私有权限收紧。
//!
//! Unix 用 0700/0600；Windows 把 ACL 收紧为当前用户、SYSTEM 与 Administrators，与 agent 共用
//! `native/windows_acl.rs`。
//!
//! Windows 便携版（`fluxdown_engine::data_dir::portable_data_dir`）不收紧：便携目录随文件夹在
//! 机器与账户之间迁移，旁边的程序文件同样只受文件夹权限保护；锁给单一 SID 后重装系统即连
//! 管理员都打不开。旧版本收紧过的便携目录在首次启动时一次性恢复为继承。

use std::path::Path;

/// 便携目录已恢复为继承父目录 ACL 的标记（与 agent 同名）。
#[cfg(windows)]
const INHERITED_ACL_MARKER: &str = ".acl-inherited";

/// 启动时收紧数据目录：其后在目录内创建的 DB、token、blob 目录自动继承。
pub async fn secure_data_dir(path: &Path) -> Result<(), std::io::Error> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).await
    }
    #[cfg(windows)]
    {
        if is_portable_path(path) {
            return restore_inherited_acl(path).await;
        }
        restrict_to_current_user(path, true).await
    }
    #[cfg(not(any(unix, windows)))]
    {
        restrict_to_current_user(path, true).await
    }
}

/// `path` 是否位于 Windows 便携数据目录内。
#[cfg(windows)]
fn is_portable_path(path: &Path) -> bool {
    fluxdown_engine::data_dir::portable_data_dir()
        .is_some_and(|portable| path.starts_with(portable))
}

/// `%SystemRoot%\System32\icacls.exe`；取不到时退回按 PATH 查找。
#[cfg(windows)]
fn icacls_program() -> std::path::PathBuf {
    std::env::var_os("SystemRoot")
        .map(|root| {
            std::path::PathBuf::from(root)
                .join("System32")
                .join("icacls.exe")
        })
        .filter(|path| path.is_file())
        .unwrap_or_else(|| std::path::PathBuf::from("icacls"))
}

#[cfg(windows)]
async fn run_icacls(path: &Path, args: Vec<String>) -> Result<(), std::io::Error> {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let path = path.to_owned();
    let status = tokio::task::spawn_blocking(move || {
        std::process::Command::new(icacls_program())
            .arg(path)
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
    })
    .await
    .map_err(std::io::Error::other)??;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("icacls failed ({status})")))
    }
}

/// 便携目录：一次性把整棵树恢复为继承所在文件夹的 ACL；失败只记录，结果写入标记不再重复遍历。
#[cfg(windows)]
async fn restore_inherited_acl(path: &Path) -> Result<(), std::io::Error> {
    let marker = path.join(INHERITED_ACL_MARKER);
    if tokio::fs::try_exists(&marker).await? {
        return Ok(());
    }
    let args = ["/reset", "/T", "/C", "/Q"].map(str::to_owned).to_vec();
    if let Err(error) = run_icacls(path, args).await {
        tracing::warn!(path = %path.display(), error = %error, "could not restore inherited ACLs on the portable data directory");
    }
    tokio::fs::write(&marker, b"").await
}

/// 仅当前用户（及 SYSTEM / Administrators）可访问 `path`；`inheritable` 为真时对目录内新建项
/// 可继承。便携目录内与非 Windows 为空操作。
#[cfg(windows)]
pub async fn restrict_to_current_user(
    path: &Path,
    inheritable: bool,
) -> Result<(), std::io::Error> {
    if is_portable_path(path) {
        return Ok(());
    }
    let sid = current_user_sid().await?;
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        crate::windows_acl::restrict_to_user(&path, &sid, inheritable)
    })
    .await
    .map_err(std::io::Error::other)?
}

#[cfg(not(windows))]
pub async fn restrict_to_current_user(
    _path: &Path,
    _inheritable: bool,
) -> Result<(), std::io::Error> {
    Ok(())
}

#[cfg(windows)]
async fn current_user_sid() -> Result<String, std::io::Error> {
    use std::os::windows::process::CommandExt;
    static SID: std::sync::OnceLock<String> = std::sync::OnceLock::new();

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if let Some(sid) = SID.get() {
        return Ok(sid.clone());
    }
    let output = tokio::task::spawn_blocking(|| {
        std::process::Command::new("whoami")
            .args(["/user", "/fo", "csv", "/nh"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
    })
    .await
    .map_err(std::io::Error::other)??;
    if !output.status.success() {
        return Err(std::io::Error::other("whoami /user failed"));
    }
    let sid = parse_whoami_sid(&output.stdout)
        .ok_or_else(|| std::io::Error::other("could not parse current SID"))?;
    Ok(SID.get_or_init(|| sid).clone())
}

/// 从 `whoami /user /fo csv /nh` 的原始输出取 SID。
///
/// 输出按控制台 OEM 代码页编码（简体中文系统为 GBK），计算机名 / 用户名含非 ASCII 字符时不是
/// 合法 UTF-8。SID 是末尾字段且纯 ASCII，`,` 也不会出现在任何多字节编码的尾字节里，所以按字节
/// 切出末字段再解码，与代码页无关。
#[cfg(any(windows, test))]
fn parse_whoami_sid(output: &[u8]) -> Option<String> {
    let field = output.rsplit(|&byte| byte == b',').next()?;
    let sid = std::str::from_utf8(field).ok()?.trim().trim_matches('"');
    (sid.starts_with("S-1-")
        && sid
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'))
    .then(|| sid.to_owned())
}

#[cfg(test)]
mod tests {
    use super::parse_whoami_sid;
    #[cfg(windows)]
    #[tokio::test]
    async fn restricted_directory_is_private_and_new_files_inherit_it() {
        let dir = std::env::temp_dir().join(format!("fluxdown-acl-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        super::restrict_to_current_user(&dir, true).await.unwrap();
        let file = dir.join("token");
        std::fs::write(&file, b"secret").unwrap();
        let inherited = sddl(&file);
        super::restrict_to_current_user(&file, false).await.unwrap();
        let own = sddl(&file);
        let sid = super::current_user_sid().await.unwrap();
        for (text, kind) in [(sddl(&dir), "OICI"), (inherited, "ID"), (own, "")] {
            assert_eq!(text.matches("(A;").count(), 3, "{text}");
            // 内置 Administrator 账户的 SID 在 SDDL 里写作 LA。
            let user = [sid.as_str(), "LA"]
                .iter()
                .any(|user| text.contains(&format!("(A;{kind};FA;;;{user})")));
            assert!(user, "{text}");
            for group in ["SY", "BA"] {
                assert!(text.contains(&format!("(A;{kind};FA;;;{group})")), "{text}");
            }
        }
        assert!(sddl(&dir).contains("D:P"));
        assert_eq!(std::fs::read(&file).unwrap(), b"secret");
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(super::restrict_to_current_user(&dir, true).await.is_err());
    }

    #[cfg(windows)]
    fn sddl(path: &std::path::Path) -> String {
        let output = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "(Get-Acl -LiteralPath $env:ACL_PATH).Sddl",
            ])
            .env("ACL_PATH", path)
            // 从 PowerShell 7 启动时会继承它的模块路径，5.1 因此加载不了 Get-Acl 所在模块。
            .env_remove("PSModulePath")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        assert!(
            !text.is_empty(),
            "Get-Acl printed nothing: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        text
    }

    #[test]
    fn parses_sid_from_whoami_csv() {
        assert_eq!(
            parse_whoami_sid(b"\"pc\\user\",\"S-1-5-21-1-2-3-1001\"\r\n").as_deref(),
            Some("S-1-5-21-1-2-3-1001")
        );
        // 简体中文系统的 OEM 代码页（GBK）输出，计算机名与用户名为「张三」：整行不是合法 UTF-8。
        assert_eq!(
            parse_whoami_sid(
                b"\"\xd5\xc5\xc8\xfd-PC\\\xd5\xc5\xc8\xfd\",\"S-1-5-21-1-2-3-1001\"\r\n"
            )
            .as_deref(),
            Some("S-1-5-21-1-2-3-1001")
        );
        assert_eq!(parse_whoami_sid(b"garbage"), None);
    }
}
