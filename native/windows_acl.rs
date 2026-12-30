//! 私有文件与目录的 Windows ACL（agent 与 daemon 共用，各自以 `#[path]` 引入）。
//!
//! 直接调用系统接口而不启动 `icacls`：杀毒软件可能把 `icacls.exe` 整个拦下，后台服务随之无法启动
//! （#1522）。

use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::Foundation::{ERROR_SUCCESS, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1, SE_FILE_OBJECT,
    SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR,
};

/// 去掉 `path` 的继承权限，只授予 `user_sid`、SYSTEM 与本机 Administrators 组完全控制。保留后两者，
/// 管理员在账户 SID 变化（重装系统、换账户）后仍能接管（#1222）。`inheritable` 为真时目录内新建的
/// 项目自动继承。同步阻塞，异步调用方须放入 `spawn_blocking`。
///
/// # Errors
/// SID 无效、路径不存在或当前账户无权修改权限。
pub fn restrict_to_user(path: &Path, user_sid: &str, inheritable: bool) -> io::Result<()> {
    let flags = if inheritable { "OICI" } else { "" };
    let sddl = format!("D:P(A;{flags};FA;;;{user_sid})(A;{flags};FA;;;SY)(A;{flags};FA;;;BA)");
    let descriptor = Descriptor::parse(&sddl)?;
    let dacl = descriptor.dacl()?;
    let name = wide(path.as_os_str().encode_wide())?;
    // SAFETY: name 是以 NUL 结尾、中间无 NUL 的 UTF-16 串；dacl 指向 descriptor 守卫持有的有效 ACL；
    // 两者都存活到调用返回，系统只在调用期间读取。securityinfo 只含 DACL 标志，属主、组与 SACL
    // 按约定传空指针。
    let status = unsafe {
        SetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            dacl,
            std::ptr::null(),
        )
    };
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        // 返回值就是 Win32 错误码，不经 GetLastError；同一位模式转换。
        Err(io::Error::from_raw_os_error(status.cast_signed()))
    }
}

fn wide(units: impl Iterator<Item = u16>) -> io::Result<Vec<u16>> {
    let mut text: Vec<u16> = units.collect();
    if text.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path contains a NUL character",
        ));
    }
    text.push(0);
    Ok(text)
}

/// 由 SDDL 解析出的自相对安全描述符，独占其 `LocalAlloc` 内存。含裸指针，天然 `!Send` / `!Sync`，
/// 只在同步函数内使用。
struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    fn parse(sddl: &str) -> io::Result<Self> {
        let sddl = wide(sddl.encode_utf16())?;
        let mut raw: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: sddl 是以 NUL 结尾、存活到调用返回的 UTF-16 串；raw 是有效的输出槽，成功后其中的
        // LocalAlloc 内存立即交给守卫；不需要描述符长度，最后一个参数允许为空。
        let converted = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut raw,
                std::ptr::null_mut(),
            )
        };
        if converted == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(raw))
    }

    /// 描述符内的 DACL；返回的指针只在 `self` 存活期间有效。
    fn dacl(&self) -> io::Result<*const ACL> {
        let mut present = 0;
        let mut defaulted = 0;
        let mut dacl: *mut ACL = std::ptr::null_mut();
        // SAFETY: self.0 是守卫持有的有效安全描述符；三个输出变量都有效且存活到调用返回。
        let read =
            unsafe { GetSecurityDescriptorDacl(self.0, &mut present, &mut dacl, &mut defaulted) };
        if read == 0 {
            return Err(io::Error::last_os_error());
        }
        // 空 DACL 等于对所有人开放，绝不能写进文件。
        if present == 0 || dacl.is_null() {
            return Err(io::Error::other("security descriptor has no DACL"));
        }
        Ok(dacl)
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        let memory: *mut c_void = self.0;
        // SAFETY: memory 由成功的转换调用以 LocalAlloc 分配、仅此守卫拥有，只在这里释放一次。
        let leaked = unsafe { LocalFree(memory) };
        if !leaked.is_null() {
            tracing::debug!("LocalFree did not release the security descriptor");
        }
    }
}
