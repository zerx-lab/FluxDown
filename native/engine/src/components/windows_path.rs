use std::ffi::OsString;
use std::io;
use std::path::PathBuf;

use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RegType};
use winreg::types::FromRegValue;
use winreg::{RegKey, RegValue};

// WinGet writes either its Links directory or the portable install directory to
// the registry PATH. A running daemon can still be using an older PATH (#814).
pub(super) fn find(binary_name: &str) -> Option<PathBuf> {
    [
        (
            HKEY_LOCAL_MACHINE,
            r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
            "read_machine_path",
        ),
        (HKEY_CURRENT_USER, "Environment", "read_user_path"),
    ]
    .into_iter()
    .find_map(|(root, subkey, operation)| {
        let result = RegKey::predef(root)
            .open_subkey(subkey)
            .and_then(|key| key.get_raw_value("Path"))
            .and_then(|value| {
                find_in_registry_value(&value, binary_name, |name| std::env::var_os(name))
            });
        match result {
            Ok(found) => found,
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => {
                crate::logger::report_warning("components", operation, &error);
                None
            }
        }
    })
}

fn find_in_registry_value(
    value: &RegValue,
    binary_name: &str,
    lookup: impl Fn(&str) -> Option<OsString>,
) -> io::Result<Option<PathBuf>> {
    if !matches!(value.vtype, RegType::REG_SZ | RegType::REG_EXPAND_SZ) {
        return Ok(None);
    }
    let path = OsString::from_reg_value(value)?;
    let expanded;
    let path = if value.vtype == RegType::REG_EXPAND_SZ
        && let Some(raw) = path.to_str().filter(|raw| raw.contains('%'))
    {
        expanded = expand_path(raw, lookup);
        expanded.as_os_str()
    } else {
        path.as_os_str()
    };
    // Registry fallback must not introduce a lookup relative to the daemon's cwd.
    let dirs = std::env::split_paths(path).filter(|dir| dir.is_absolute());
    Ok(super::find_in_dirs(dirs, binary_name))
}

fn expand_path(raw: &str, lookup: impl Fn(&str) -> Option<OsString>) -> OsString {
    let mut expanded = OsString::with_capacity(raw.len());
    let mut rest = raw;
    while let Some((prefix, after)) = rest.split_once('%') {
        expanded.push(prefix);
        if let Some((name, suffix)) = after.split_once('%')
            && !name.is_empty()
            && let Some(value) = lookup(name)
        {
            expanded.push(value);
            rest = suffix;
        } else {
            expanded.push("%");
            rest = after;
        }
    }
    expanded.push(rest);
    expanded
}

#[cfg(test)]
mod tests {
    use super::{RegType, expand_path, find_in_registry_value};
    use std::ffi::OsString;
    use std::path::PathBuf;
    use winreg::types::ToRegValue;

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            if let Err(error) = std::fs::remove_dir_all(&self.0) {
                eprintln!("cleanup {}: {error}", self.0.display());
            }
        }
    }

    #[test]
    fn registry_path_finds_winget_yt_dlp() {
        let root = std::env::temp_dir().join(format!("fluxdown-winget-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).expect("create fixture");
        let root = TempDir(root);
        let local_app_data = root.0.join("Local 数据");
        let links = local_app_data.join(r"Microsoft\WinGet\Links");
        let package = local_app_data.join(r"Microsoft\WinGet\Packages\yt-dlp.yt-dlp_test");
        const NAME: &str = "yt-dlp.exe";
        for dir in [&links, &package] {
            std::fs::create_dir_all(dir).expect("create WinGet directory");
            std::fs::write(dir.join(NAME), b"").expect("create executable fixture");
        }

        let lookup = |name: &str| {
            name.eq_ignore_ascii_case("LOCALAPPDATA")
                .then(|| local_app_data.as_os_str().to_owned())
        };
        let mut value = r#";"%LocalAppData%\Microsoft\WinGet\Links";"#.to_reg_value();
        assert_eq!(find_in_registry_value(&value, NAME, lookup).unwrap(), None);
        value.vtype = RegType::REG_EXPAND_SZ;
        assert_eq!(
            find_in_registry_value(&value, NAME, lookup).unwrap(),
            Some(links.join(NAME))
        );

        let mut value = package.as_os_str().to_reg_value();
        value.vtype = RegType::REG_EXPAND_SZ;
        assert_eq!(
            find_in_registry_value(&value, NAME, |_| None).unwrap(),
            Some(package.join(NAME))
        );
    }

    #[test]
    fn registry_path_expands_known_variables_without_recursion() {
        let lookup = |name: &str| match name {
            "LOCALAPPDATA" => Some(OsString::from(r"C:\Users\Test\AppData\Local")),
            "NESTED" => Some(OsString::from("%LOCALAPPDATA%")),
            _ => None,
        };
        assert_eq!(
            expand_path(r"%UNKNOWN%;%LOCALAPPDATA%\WinGet;%NESTED%;100%", lookup),
            r"%UNKNOWN%;C:\Users\Test\AppData\Local\WinGet;%LOCALAPPDATA%;100%"
        );
    }
}
