use std::fs;
use std::path::PathBuf;

use super::{
    MAX_DEPTH, MAX_DIRECTORIES, MAX_FILES, Tree, identity, inspect, read_stable, scan, snapshot,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture {
    root: PathBuf,
    input: PathBuf,
    output: PathBuf,
    data: PathBuf,
}

impl Fixture {
    fn new() -> std::io::Result<Self> {
        // macOS's temporary directory may itself start with the /var symlink.
        let root = std::env::temp_dir()
            .canonicalize()?
            .join(format!("fluxdown-folder-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root)?;
        let fixture = Self {
            input: root.join("in"),
            output: root.join("out"),
            data: root.join("data"),
            root,
        };
        for path in [&fixture.input, &fixture.output, &fixture.data] {
            fs::create_dir(path)?;
        }
        Ok(fixture)
    }

    fn token(&self) -> Result<String, String> {
        identity(&self.input, &self.output, &self.data)
    }

    fn observe(&self) -> Result<Tree, &'static str> {
        let (root, _) = inspect(&self.input, &self.output, &self.data)?;
        snapshot(root, &self.input, true)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.root) {
            eprintln!("Could not remove subscription test directory: {error}");
        }
    }
}

#[test]
fn remount_keeps_grant_only_with_birth_time_but_changes_live_identity() {
    use std::time::{Duration, SystemTime};

    let original = super::Id {
        device: 4,
        index: 123,
        birth: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(42)),
    };
    let remounted = super::Id {
        device: 7,
        ..original
    };
    assert_eq!(original.grant_token(), remounted.grant_token());
    assert!(!original.aliases(remounted));
    assert_ne!(original.token(), remounted.token());
    let replaced = super::Id {
        birth: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(43)),
        ..remounted
    };
    assert_ne!(original.grant_token(), replaced.grant_token());
    let other_inode = super::Id {
        index: 124,
        ..remounted
    };
    assert_ne!(original.grant_token(), other_inode.grant_token());

    let unknown = super::Id {
        birth: None,
        ..original
    };
    let unknown_remount = super::Id {
        device: 7,
        ..unknown
    };
    assert_ne!(unknown.grant_token(), unknown_remount.grant_token());
    assert_ne!(original.grant_token(), unknown.grant_token());
}

#[test]
fn roots_must_be_disjoint_and_existing() -> TestResult {
    let f = Fixture::new()?;
    let nested = f.input.join("nested");
    fs::create_dir(&nested)?;
    for (input, output, data) in [
        (&f.input, &f.input, &f.data),
        (&f.input, &nested, &f.data),
        (&nested, &f.output, &f.input),
        (&f.data, &f.input, &nested),
    ] {
        assert_eq!(identity(input, output, data), Err("identity".to_owned()));
    }
    // Windows PathBuf::join normalizes `..` on canonical verbatim paths.
    // Preserve the original components until the grant validator sees them.
    let mut traversal = f.input.as_os_str().to_owned();
    traversal.push(std::path::MAIN_SEPARATOR_STR);
    traversal.push("..");
    traversal.push(std::path::MAIN_SEPARATOR_STR);
    traversal.push("out");
    assert!(identity(std::path::Path::new(&traversal), &f.input, &f.data).is_err());
    fs::remove_dir(&f.output)?;
    assert!(f.token().is_err());
    assert!(!f.output.exists());
    Ok(())
}

#[test]
fn replacing_any_root_invalidates_grant_before_listing() -> TestResult {
    let f = Fixture::new()?;
    for path in [&f.input, &f.output, &f.data] {
        let token = f.token()?;
        fs::rename(path, path.with_extension("previous"))?;
        fs::create_dir(path)?;
        assert_ne!(f.token()?, token);
        assert!(matches!(
            scan(&f.input, &f.output, &f.data, &token, true),
            Err(reason) if reason == "identity"
        ));
    }
    Ok(())
}

/// FAT 盘重新挂载后目录的编号会变；重建目录可以得到同样的效果。
#[test]
fn remounted_download_disk_needs_no_confirmation() -> TestResult {
    let f = Fixture::new()?;
    let on_fat = |path: &PathBuf, fat: bool| -> TestResult {
        let mut media = super::TEST_MEDIA.lock().map_err(|_| "media lock")?;
        if fat {
            media.insert(path.clone(), "disk:1".to_owned());
        } else {
            media.remove(path);
        }
        Ok(())
    };
    for path in [&f.output, &f.data] {
        on_fat(path, true)?;
        let token = f.token()?;
        fs::rename(path, path.with_extension("previous"))?;
        fs::create_dir(path)?;
        assert_eq!(f.token()?, token);
        // The drive is missing: what shows below its mount point is another filesystem.
        on_fat(path, false)?;
        assert_ne!(f.token()?, token);
    }
    Ok(())
}

#[test]
fn read_only_snapshot_ignores_unsafe_unrelated_and_oversized_entries() -> TestResult {
    let f = Fixture::new()?;
    let token = f.token()?;
    let text = b"https://example.org/file\n";
    fs::write(f.input.join("links.TXT"), text)?;
    fs::write(f.input.join("seed.torrent"), b"torrent bytes")?;
    fs::write(f.input.join("links.TXT.ready"), b"not a digest")?;
    fs::write(f.input.join("partial.txt.tmp"), text)?;
    fs::write(f.input.join("many.txt"), text.repeat(257))?;
    fs::File::create(f.input.join("large.txt"))?.set_len(256 * 1024 + 1)?;
    fs::create_dir(f.input.join("nested.txt"))?;
    fs::write(f.input.join("nested.txt/child.txt"), text)?;
    let secret = f.data.join("secret");
    fs::write(&secret, b"outside")?;
    fs::hard_link(&secret, f.input.join("alias.txt"))?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&secret, f.input.join("link.txt"))?;
    let (files, directories) = scan(&f.input, &f.output, &f.data, &token, false)?;
    assert_eq!(directories.as_slice(), std::slice::from_ref(&f.input));
    let [links, seed] = files.as_slice() else {
        return Err("unexpected set of accepted files".into());
    };
    assert_eq!(links.name, "links.TXT");
    assert_eq!(links.bytes, text);
    assert!(!links.torrent);
    assert_eq!(seed.name, "seed.torrent");
    assert_eq!(seed.bytes, b"torrent bytes");
    assert!(seed.torrent);
    assert_eq!(fs::read(f.input.join("links.TXT"))?, text);
    assert_eq!(fs::read(secret)?, b"outside");
    assert_eq!(fs::read_dir(&f.output)?.count(), 0);
    Ok(())
}

#[test]
fn changed_or_replaced_between_observations_is_not_published() -> TestResult {
    let f = Fixture::new()?;
    let path = f.input.join("links.txt");
    fs::write(&path, b"first")?;
    let root = &f.observe()?;
    let candidate = || f.observe()?.snapshot.files.pop().ok_or("missing candidate");
    let original = read_stable(root, candidate()?)?.ok_or("missing original")?;
    let pending = candidate()?;
    fs::write(&path, b"longer")?;
    assert!(read_stable(root, pending)?.is_none());
    let changed = read_stable(root, candidate()?)?.ok_or("missing changed file")?;
    assert_eq!(original.identity, changed.identity);
    assert_ne!(original.revision, changed.revision);
    let pending = candidate()?;
    fs::rename(&path, f.input.join("previous"))?;
    fs::write(&path, b"second")?;
    assert!(read_stable(root, pending)?.is_none());
    let replaced = read_stable(root, candidate()?)?.ok_or("missing replacement")?;
    assert_ne!(changed.identity, replaced.identity);
    Ok(())
}

#[test]
fn recursive_files_are_root_first_and_scoped_to_their_parent() -> TestResult {
    let f = Fixture::new()?;
    let child = f.input.join("a.txt");
    let grandchild = child.join("b");
    let sibling = f.input.join("c");
    fs::create_dir_all(&grandchild)?;
    fs::create_dir(&sibling)?;
    fs::write(f.input.join("z.txt"), b"root")?;
    fs::write(grandchild.join("links.txt"), b"deep")?;
    fs::write(sibling.join("links.txt"), b"shallow")?;
    fs::write(f.data.join("private.txt"), b"outside")?;
    fs::hard_link(f.data.join("private.txt"), child.join("hard.txt"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(&f.data, child.join("escape"))?;
        symlink(&f.input, grandchild.join("loop"))?;
        symlink(f.data.join("private.txt"), sibling.join("link.txt"))?;
    }
    let (files, directories) = scan(&f.input, &f.output, &f.data, &f.token()?, true)?;
    assert_eq!(directories, [f.input.clone(), child, sibling, grandchild]);
    let [root, shallow, deep] = files.as_slice() else {
        return Err("unexpected recursive file set".into());
    };
    assert!(!root.nested);
    assert_eq!(root.bytes, b"root");
    assert!(shallow.nested && deep.nested);
    assert_eq!(shallow.name, "links.txt");
    assert_eq!(deep.name, "links.txt");
    assert_ne!(shallow.identity, deep.identity);
    assert_eq!(shallow.bytes, b"shallow");
    assert_eq!(deep.bytes, b"deep");
    Ok(())
}

#[test]
fn replaced_empty_child_and_new_candidates_invalidate_snapshot() -> TestResult {
    let f = Fixture::new()?;
    let child = f.input.join("child");
    fs::create_dir(&child)?;
    let first = f.observe()?.snapshot;
    fs::rename(&child, f.root.join("previous"))?;
    fs::create_dir(&child)?;
    let second = f.observe()?.snapshot;
    assert!(first != second);
    fs::write(child.join("late.txt"), b"new")?;
    assert!(second != f.observe()?.snapshot);
    Ok(())
}

#[test]
fn depth_and_directory_bounds_include_empty_directories() -> TestResult {
    let f = Fixture::new()?;
    let mut path = f.input.clone();
    for _ in 0..MAX_DEPTH {
        path.push("d");
        fs::create_dir(&path)?;
    }
    assert_eq!(f.observe()?.snapshot.directories.len(), MAX_DEPTH + 1);
    let too_deep = path.join("extra");
    fs::create_dir(&too_deep)?;
    assert!(matches!(f.observe(), Err("limit")));
    fs::remove_dir(too_deep)?;
    for n in MAX_DEPTH + 1..MAX_DIRECTORIES {
        fs::create_dir(f.input.join(n.to_string()))?;
    }
    assert_eq!(f.observe()?.snapshot.directories.len(), MAX_DIRECTORIES);
    fs::create_dir(f.input.join("overflow"))?;
    assert!(matches!(f.observe(), Err("limit")));
    Ok(())
}

#[test]
fn byte_budget_is_shared_by_root_and_children() -> TestResult {
    let f = Fixture::new()?;
    let child = f.input.join("child");
    fs::create_dir(&child)?;
    for n in 0..8 {
        fs::File::create(child.join(format!("{n}.torrent")))?.set_len(4 * 1024 * 1024)?;
    }
    fs::write(f.input.join("extra.txt"), b"x")?;
    assert!(matches!(f.observe(), Err("limit")));
    Ok(())
}

#[test]
fn link_budget_overflow_in_child_rejects_root_results() -> TestResult {
    let f = Fixture::new()?;
    let child = f.input.join("child");
    fs::create_dir(&child)?;
    let full = b"https://example.org/file\n".repeat(256);
    for n in 0..16 {
        fs::write(f.input.join(format!("{n}.txt")), &full)?;
    }
    fs::write(child.join("extra.txt"), b"https://example.org/extra")?;
    assert!(matches!(
        scan(&f.input, &f.output, &f.data, &f.token()?, true),
        Err(reason) if reason == "limit"
    ));
    Ok(())
}

#[test]
fn file_limit_is_not_a_partial_baseline() -> TestResult {
    let f = Fixture::new()?;
    let child = f.input.join("nested");
    fs::create_dir(&child)?;
    for n in 0..=MAX_FILES {
        let dir = if n % 2 == 0 { &f.input } else { &child };
        fs::write(dir.join(format!("{n}.txt")), b"https://example.org/")?;
    }
    assert!(matches!(
        scan(&f.input, &f.output, &f.data, &f.token()?, true),
        Err(reason) if reason == "limit"
    ));
    Ok(())
}

#[cfg(windows)]
#[test]
fn reject_device_paths_streams_and_ambiguous_windows_components() {
    use std::path::Path;

    for path in [
        r"\\server\share\folder",
        r"\\.\PhysicalDrive0",
        r"C:\input:stream",
        r"C:\input.\child",
        r"C:\input \child",
    ] {
        assert!(!super::platform::valid_path(Path::new(path)));
    }
}

#[cfg(unix)]
#[test]
fn symlink_in_any_root_component_and_read_only_output_are_rejected() -> TestResult {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let f = Fixture::new()?;
    let link = f.root.join("linked");
    let real = f.root.join("real");
    fs::create_dir(&real)?;
    symlink(&real, &link)?;
    fs::create_dir(real.join("child"))?;
    assert!(identity(&link, &f.output, &f.data).is_err());
    assert!(identity(&link.join("child"), &f.output, &f.data).is_err());
    assert!(identity(&f.input, &link, &f.data).is_err());
    assert!(identity(&f.input, &f.output, &link).is_err());
    let original = fs::metadata(&f.output)?.permissions();
    fs::set_permissions(&f.output, fs::Permissions::from_mode(0o555))?;
    let result = f.token();
    fs::set_permissions(&f.output, original)?;
    assert_eq!(result, Err("permission".to_owned()));
    Ok(())
}
