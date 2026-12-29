//! 组件的 Android 构建：取自 Maven Central 上 `youtubedl-android` 的 AAR（FFmpeg、Python 与
//! QuickJS）。每个架构的文件在 AAR 里连续存放，只下载本机架构那一段；版本与 SHA-256 写死在
//! 这里，所以镜像也可以放心用。换版本时同时更新全部偏移与哈希。
//!
//! FFmpeg 有两份：内存页 4 KB 的设备用自成一套、体积小一半的 7.0.1；它的库没有按 16 KB 对齐，
//! 16 KB 页的设备用 7.1.1（另需 Python 包里的几个库，并去掉没对齐的 WebP，见 [`super::elf`]）。

use std::io::BufRead as _;
use std::path::{Component, Path, PathBuf};

use super::super::ComponentError;
use super::super::segmented::ByteWindow;
use super::{FFMPEG_LIB_DIR, PYTHON_BINARY, PYTHON_DIR, QUICKJS_BINARY};

/// 内容相同的 Maven 仓库，依次尝试。
#[cfg(target_os = "android")]
const REPOSITORIES: [&str; 3] = [
    "https://repo1.maven.org/maven2",
    "https://maven.aliyun.com/repository/central",
    "https://repo.huaweicloud.com/repository/maven",
];

/// AAR 里一个架构的全部文件。
struct Slice {
    start: u64,
    len: u64,
    sha256: &'static str,
}

struct Package {
    /// 仓库内路径。
    path: &'static str,
    /// AAR 的字节数。
    len: u64,
    arm64: Slice,
    arm: Slice,
    x86_64: Slice,
}

const FFMPEG_7_0: Package = Package {
    path: "io/github/junkfood02/youtubedl-android/ffmpeg/0.17.4/ffmpeg-0.17.4.aar",
    len: 72_642_520,
    arm64: Slice {
        start: 15_279,
        len: 17_233_779,
        sha256: "c93fbdc2c8c890095aedc45a29092e78ea1d0f4c1e17b564ce8ad9aa8d82315c",
    },
    arm: Slice {
        start: 17_249_106,
        len: 16_643_020,
        sha256: "9ea4525ac5f82d1bfc5c5c39c4ada298ac913f6effc545b5d489bd670b1fee2d",
    },
    x86_64: Slice {
        start: 53_033_911,
        len: 19_606_991,
        sha256: "4ed8860a8e8cf6d227c924db031331ba7ab0adbc8a935242b0c0b74fa9323625",
    },
};

const FFMPEG_7_1: Package = Package {
    path: "io/github/junkfood02/youtubedl-android/ffmpeg/0.18.1/ffmpeg-0.18.1.aar",
    len: 139_371_444,
    arm64: Slice {
        start: 3_137,
        len: 35_658_667,
        sha256: "bac7d888cb4315a152da78d40d4e119350d9832eabf18970131c509cc58d62f7",
    },
    arm: Slice {
        start: 35_661_852,
        len: 30_527_421,
        sha256: "ad0df1cfbc0a10a45a6244fd3a8e94b3290a42fc4759410c821a24588d2591b3",
    },
    x86_64: Slice {
        start: 100_747_024,
        len: 38_622_802,
        sha256: "36e5b3274ff06df97f2d81d2ca5bcefdc71a8fdd335de855aabbf76e0e5e6228",
    },
};

/// Python 3.12 与 QuickJS。
const PYTHON: Package = Package {
    path: "io/github/junkfood02/youtubedl-android/library/0.18.1/library-0.18.1.aar",
    len: 59_213_110,
    arm64: Slice {
        start: 3_060_712,
        len: 14_488_917,
        sha256: "9c7f30ef9196efcdf8ee75be58dbd6c6add8d894174a2577600d566a0f9e45b0",
    },
    arm: Slice {
        start: 17_549_677,
        len: 12_967_336,
        sha256: "544c56b5fcd5f19a5707e6301a0e8f781068e0c4dff2791ecddab5da90c7f46a",
    },
    x86_64: Slice {
        start: 44_694_818,
        len: 14_516_577,
        sha256: "6ad2474dcd5cb85d22f896e5afc3b1062082a359c69be733702155dcbd26d0f3",
    },
};

impl Package {
    #[cfg(target_os = "android")]
    /// 本机架构那一段；没有对应构建时为 `None`。
    fn slice(&self) -> Option<&Slice> {
        if cfg!(target_arch = "aarch64") {
            Some(&self.arm64)
        } else if cfg!(target_arch = "arm") {
            Some(&self.arm)
        } else if cfg!(target_arch = "x86_64") {
            Some(&self.x86_64)
        } else {
            None
        }
    }

    fn window(&self, slice: &Slice) -> ByteWindow {
        ByteWindow {
            start: slice.start,
            len: slice.len,
            resource_len: self.len,
        }
    }
}

/// 某个版本的 FFmpeg 要解开的包。
struct FfmpegBuild {
    version: &'static str,
    parts: &'static [(&'static Package, Layout)],
    /// 要去掉 WebP 依赖的库。
    #[cfg_attr(not(target_os = "android"), expect(dead_code))]
    without_webp: Option<&'static str>,
}

/// 按内存页大小选用 FFmpeg。
fn ffmpeg_build(page_size: u64) -> FfmpegBuild {
    if page_size > 4096 {
        FfmpegBuild {
            version: "7.1.1",
            parts: &[
                (&FFMPEG_7_1, Layout::Ffmpeg),
                (&PYTHON, Layout::FfmpegExtraLibraries),
            ],
            without_webp: Some("libavcodec.so.61.19.101"),
        }
    } else {
        FfmpegBuild {
            version: "7.0.1",
            parts: &[(&FFMPEG_7_0, Layout::Ffmpeg)],
            without_webp: None,
        }
    }
}

/// 从包里取哪些文件、放在哪里。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    Ffmpeg,
    /// FFmpeg 7.1.1 引用、但只在 Python 包里有的库。
    FfmpegExtraLibraries,
    Python,
}

impl Layout {
    /// AAR 直接包含的可执行文件的去处。
    fn binary(self, name: &str) -> Option<PathBuf> {
        match (self, name) {
            (Self::Ffmpeg, "libffmpeg.so") => Some("ffmpeg".into()),
            (Self::Ffmpeg, "libffprobe.so") => Some("ffprobe".into()),
            (Self::Python, "libpython.so") => Some(Path::new(PYTHON_DIR).join(PYTHON_BINARY)),
            (Self::Python, "libqjs.so") => Some(Path::new(PYTHON_DIR).join(QUICKJS_BINARY)),
            _ => None,
        }
    }

    /// 内层压缩包中 `path` 的去处。
    fn library(self, path: &Path) -> Option<PathBuf> {
        const EXTRA: [&str; 5] = [
            "libandroid-posix-semaphore.so",
            "libandroid-support.so",
            "libc++_shared.so",
            "libcrypto.so.3",
            "libexpat.so.1",
        ];
        if self == Self::Python {
            // 静态库只在编译时有用。
            let wanted = path.starts_with("usr") && path.extension().is_none_or(|ext| ext != "a");
            return wanted.then(|| Path::new(PYTHON_DIR).join(path));
        }
        let name = path.strip_prefix("usr/lib").ok()?.to_str()?;
        let wanted = !name.contains('/')
            && name.contains(".so")
            && !name.starts_with("libwebp")
            && !name.starts_with("libsharpyuv")
            && (self == Self::Ffmpeg || EXTRA.iter().any(|extra| name.starts_with(extra)));
        wanted.then(|| Path::new(FFMPEG_LIB_DIR).join(name))
    }
}

fn io_error(error: std::io::Error) -> ComponentError {
    ComponentError::Io(error.to_string())
}

fn archive_error(error: impl std::fmt::Display) -> ComponentError {
    ComponentError::Archive(error.to_string())
}

/// 去掉 `library` 对 WebP 库的依赖。阻塞。
#[cfg(target_os = "android")]
fn remove_webp(library: &Path) -> Result<(), ComponentError> {
    let mut bytes = std::fs::read(library).map_err(io_error)?;
    super::elf::detach(&mut bytes, "libwebp", "WebP")
        .ok_or_else(|| archive_error("libavcodec has an unexpected format"))?;
    std::fs::write(library, bytes).map_err(io_error)
}

/// 把下载的一段 AAR 按 `layout` 解到 `dest`。阻塞。
fn unpack(slice: &Path, dest: &Path, layout: Layout) -> Result<(), ComponentError> {
    let mut reader = std::io::BufReader::new(std::fs::File::open(slice).map_err(io_error)?);
    // 这一段只有逐个相接的文件，没有压缩包末尾的目录：读完即止。
    while !reader.fill_buf().map_err(io_error)?.is_empty() {
        let Some(mut entry) =
            zip::read::read_zipfile_from_stream(&mut reader).map_err(archive_error)?
        else {
            break;
        };
        let name = entry
            .name()
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_owned();
        if name.ends_with(".zip.so") {
            let inner = dest.join("libraries.zip");
            write_file(&mut entry, &inner)?;
            unpack_libraries(&inner, dest, layout)?;
            std::fs::remove_file(&inner).map_err(io_error)?;
        } else if let Some(target) = layout.binary(&name) {
            let target = dest.join(target);
            write_file(&mut entry, &target)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))
                    .map_err(io_error)?;
            }
        }
    }
    Ok(())
}

fn unpack_libraries(archive: &Path, dest: &Path, layout: Layout) -> Result<(), ComponentError> {
    let file = std::fs::File::open(archive).map_err(io_error)?;
    let mut zip = zip::ZipArchive::new(file).map_err(archive_error)?;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).map_err(archive_error)?;
        if entry.is_dir() {
            continue;
        }
        let path = entry
            .enclosed_name()
            .ok_or_else(|| archive_error(format!("unsafe path {}", entry.name())))?;
        let Some(target) = layout.library(&path) else {
            continue;
        };
        let target = dest.join(target);
        if entry.is_symlink() {
            link_file(&mut entry, &target)?;
        } else {
            write_file(&mut entry, &target)?;
        }
    }
    Ok(())
}

fn create_parent(target: &Path) -> Result<(), ComponentError> {
    match target.parent() {
        Some(parent) => std::fs::create_dir_all(parent).map_err(io_error),
        None => Ok(()),
    }
}

fn write_file(source: &mut impl std::io::Read, target: &Path) -> Result<(), ComponentError> {
    create_parent(target)?;
    let mut file = std::fs::File::create(target).map_err(io_error)?;
    std::io::copy(source, &mut file).map_err(io_error)?;
    Ok(())
}

/// 库的版本别名是符号链接，内容为同目录下的文件名。
fn link_file(source: &mut impl std::io::Read, target: &Path) -> Result<(), ComponentError> {
    let mut original = String::new();
    source.read_to_string(&mut original).map_err(io_error)?;
    let inside = Path::new(&original)
        .components()
        .all(|part| matches!(part, Component::Normal(_)));
    if original.is_empty() || !inside {
        return Err(archive_error(format!("unsafe link target {original}")));
    }
    create_parent(target)?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&original, target).map_err(io_error)?;
    Ok(())
}

#[cfg(target_os = "android")]
pub use device::*;

/// 只在设备上运行的下载与落位。
#[cfg(target_os = "android")]
mod device {
    use super::*;
    use crate::components::ffmpeg::{
        CONFIG_FFMPEG_MANAGED_VERSION, FfmpegStatus, FfmpegVersions, ffmpeg_status, probe_version,
    };
    use crate::db::Db;
    use crate::egress::{Egress, RoutedClients};

    /// 记录已安装的 Python 运行时来自哪个包。
    const RUNTIME_MARKER: &str = "package";

    type Progress<'a> = &'a (dyn Fn(u64, u64) + Send + Sync);

    /// 内存页大小；应用读不到自己的 `/proc/self/auxv`，问系统自带的命令。
    async fn page_size() -> u64 {
        let output = tokio::process::Command::new("/system/bin/getconf")
            .arg("PAGE_SIZE")
            .stdin(std::process::Stdio::null())
            .output()
            .await;
        let size = match &output {
            Ok(output) => String::from_utf8_lossy(&output.stdout).trim().parse().ok(),
            Err(error) => {
                crate::logger::report_warning("components", "read_page_size", error);
                None
            }
        };
        size.unwrap_or(4096)
    }

    async fn remove_dir(path: &Path) -> Result<(), ComponentError> {
        match tokio::fs::remove_dir_all(path).await {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(io_error(error)),
            _ => Ok(()),
        }
    }

    /// 下载 `package` 中本机架构的一段并解到 `stage`。
    async fn fetch_package(
        clients: &RoutedClients,
        egress: &Egress,
        package: &Package,
        layout: Layout,
        stage: &Path,
        progress: Progress<'_>,
    ) -> Result<(), ComponentError> {
        let slice = package.slice().ok_or(ComponentError::Unsupported)?;
        let mut attempts = Vec::new();
        for repository in REPOSITORIES {
            let url = format!("{repository}/{}", package.path);
            attempts.extend(egress.route_verified(&url).await.attempts());
        }
        let download = stage.join("package.part");
        crate::components::download_first_verified(
            clients,
            &attempts,
            Some(package.window(slice)),
            &download,
            slice.sha256,
            progress,
        )
        .await?;
        let stage = stage.to_path_buf();
        tokio::task::spawn_blocking(move || {
            unpack(&download, &stage, layout)?;
            std::fs::remove_file(&download).map_err(io_error)
        })
        .await
        .map_err(|error| ComponentError::Io(format!("join error: {error}")))?
    }

    /// 可安装的 FFmpeg 版本：每种设备只有一个。
    pub async fn list_versions(
        _db: &Db,
        _egress: &Egress,
    ) -> Result<FfmpegVersions, ComponentError> {
        let version = ffmpeg_build(page_size().await).version.to_owned();
        Ok(FfmpegVersions {
            versions: vec![version.clone()],
            latest_stable: version,
        })
    }

    const FFMPEG_STAGE: &str = "ffmpeg.stage.tmp";
    const PYTHON_STAGE: &str = "python.stage.tmp";

    /// 下载并安装 FFmpeg 与 ffprobe；新构建能运行后才替换原有的。
    pub async fn install_ffmpeg(
        db: &Db,
        data_dir: &Path,
        egress: &Egress,
        version: Option<&str>,
        progress: Progress<'_>,
    ) -> Result<FfmpegStatus, ComponentError> {
        let build = ffmpeg_build(page_size().await);
        if let Some(wanted) = version.filter(|wanted| *wanted != build.version) {
            return Err(ComponentError::NotFound(format!("ffmpeg {wanted}")));
        }
        let bin_dir = data_dir.join("bin");
        let stage = bin_dir.join(FFMPEG_STAGE);
        remove_dir(&stage).await?;
        tokio::fs::create_dir_all(&stage).await.map_err(io_error)?;
        let installed = stage_ffmpeg(egress, &build, &stage, &bin_dir, progress).await;
        if let Err(error) = remove_dir(&stage).await {
            crate::logger::report_warning("components", "remove_ffmpeg_staging", &error);
        }
        installed?;
        db.set_config(CONFIG_FFMPEG_MANAGED_VERSION, build.version)
            .await
            .map_err(|error| ComponentError::Db(error.to_string()))?;
        crate::log_info!("[components] ffmpeg {} installed", build.version);
        Ok(ffmpeg_status(db, data_dir).await)
    }

    async fn stage_ffmpeg(
        egress: &Egress,
        build: &FfmpegBuild,
        stage: &Path,
        bin_dir: &Path,
        progress: Progress<'_>,
    ) -> Result<(), ComponentError> {
        let clients = crate::components::egress_clients(egress).await?;
        let len = |package: &Package| package.slice().map_or(0, |slice| slice.len);
        let total: u64 = build.parts.iter().map(|(package, _)| len(package)).sum();
        let mut done = 0;
        for (package, layout) in build.parts {
            let report = |downloaded, _| progress(done + downloaded, total);
            fetch_package(&clients, egress, package, *layout, stage, &report).await?;
            done += len(package);
        }
        if let Some(name) = build.without_webp {
            let library = stage.join(FFMPEG_LIB_DIR).join(name);
            tokio::task::spawn_blocking(move || remove_webp(&library))
                .await
                .map_err(|error| ComponentError::Io(format!("join error: {error}")))??;
        }
        if probe_version(&stage.join("ffmpeg")).await.is_none() {
            return Err(ComponentError::Verify(
                "the downloaded ffmpeg could not run on this device".to_owned(),
            ));
        }
        remove_dir(&bin_dir.join(FFMPEG_LIB_DIR)).await?;
        for name in [FFMPEG_LIB_DIR, "ffmpeg", "ffprobe"] {
            tokio::fs::rename(stage.join(name), bin_dir.join(name))
                .await
                .map_err(io_error)?;
        }
        Ok(())
    }

    /// 删除 FFmpeg 的动态库与中断的安装留下的文件；程序本身由各平台共用的卸载处理。
    pub async fn remove_ffmpeg_libraries_and_staging(
        data_dir: &Path,
    ) -> Result<(), ComponentError> {
        let bin_dir = data_dir.join("bin");
        remove_dir(&bin_dir.join(FFMPEG_STAGE)).await?;
        remove_dir(&bin_dir.join(FFMPEG_LIB_DIR)).await
    }

    /// 删除 yt-dlp 的 Python 运行时与中断的安装留下的文件。
    pub async fn remove_python_and_staging(data_dir: &Path) -> Result<(), ComponentError> {
        let bin_dir = data_dir.join("bin");
        remove_dir(&bin_dir.join(PYTHON_STAGE)).await?;
        remove_python(&bin_dir).await
    }

    /// 先删标记：删到一半被打断时，残缺的运行时不会被当成已装好。
    async fn remove_python(bin_dir: &Path) -> Result<(), ComponentError> {
        let python = bin_dir.join(PYTHON_DIR);
        match tokio::fs::remove_file(python.join(RUNTIME_MARKER)).await {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(io_error(error));
            }
            _ => {}
        }
        remove_dir(&python).await
    }

    /// 安装 yt-dlp 还要下载多少字节的运行时；已是当前这份时为 0。
    pub async fn python_download_len(data_dir: &Path) -> u64 {
        let marker = data_dir.join("bin").join(PYTHON_DIR).join(RUNTIME_MARKER);
        match tokio::fs::read_to_string(&marker).await {
            Ok(installed) if installed == PYTHON.path => 0,
            _ => PYTHON.slice().map_or(0, |slice| slice.len),
        }
    }

    /// 没有当前这份 Python 运行时就下载并换上。
    pub async fn ensure_python(
        data_dir: &Path,
        clients: &RoutedClients,
        egress: &Egress,
        progress: Progress<'_>,
    ) -> Result<(), ComponentError> {
        if python_download_len(data_dir).await == 0 {
            return Ok(());
        }
        let bin_dir = data_dir.join("bin");
        let stage = bin_dir.join(PYTHON_STAGE);
        remove_dir(&stage).await?;
        tokio::fs::create_dir_all(&stage).await.map_err(io_error)?;
        let installed = async {
            fetch_package(clients, egress, &PYTHON, Layout::Python, &stage, progress).await?;
            let staged = stage.join(PYTHON_DIR);
            tokio::fs::write(staged.join(RUNTIME_MARKER), PYTHON.path)
                .await
                .map_err(io_error)?;
            remove_python(&bin_dir).await?;
            tokio::fs::rename(&staged, bin_dir.join(PYTHON_DIR))
                .await
                .map_err(io_error)
        }
        .await;
        if let Err(error) = remove_dir(&stage).await {
            crate::logger::report_warning("components", "remove_python_staging", &error);
        }
        installed
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write as _};

    use zip::write::SimpleFileOptions;

    use super::*;

    /// 与 AAR 中一个架构的内容同形：首尾相接的文件，去掉末尾的目录。
    fn slice(files: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data) in files {
            writer
                .start_file(*name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(data).unwrap();
        }
        let mut bytes = writer.finish().unwrap().into_inner();
        let directory = bytes
            .windows(4)
            .position(|signature| signature == b"PK\x01\x02")
            .unwrap();
        bytes.truncate(directory);
        bytes
    }

    fn libraries(files: &[&str], links: &[(&str, &str)]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for name in files {
            writer
                .start_file(*name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(name.as_bytes()).unwrap();
        }
        for (name, target) in links {
            writer
                .add_symlink(*name, *target, SimpleFileOptions::default())
                .unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn unpacked(tag: &str, bytes: &[u8], layout: Layout) -> (PathBuf, Result<(), ComponentError>) {
        let dir = std::env::temp_dir().join(format!("fluxdown-aar-{tag}-{}", std::process::id()));
        if dir.exists() {
            std::fs::remove_dir_all(&dir).unwrap();
        }
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("slice");
        std::fs::write(&source, bytes).unwrap();
        let result = unpack(&source, &dir, layout);
        (dir, result)
    }

    #[test]
    fn ffmpeg_slice_becomes_binaries_and_a_flat_library_dir() {
        let inner = libraries(
            &[
                "usr/lib/libavcodec.so.61",
                "usr/lib/x/deep.so",
                "usr/.DS_Store",
            ],
            &[("usr/lib/libavcodec.so", "libavcodec.so.61")],
        );
        let bytes = slice(&[
            ("jni/a/libffmpeg.so", b"ffmpeg".to_vec()),
            ("jni/a/libffmpeg.zip.so", inner),
            ("jni/a/libffprobe.so", b"ffprobe".to_vec()),
        ]);
        let (dir, result) = unpacked("ffmpeg", &bytes, Layout::Ffmpeg);
        result.unwrap();
        assert_eq!(std::fs::read(dir.join("ffmpeg")).unwrap(), b"ffmpeg");
        assert_eq!(std::fs::read(dir.join("ffprobe")).unwrap(), b"ffprobe");
        let mut names: Vec<_> = std::fs::read_dir(dir.join(FFMPEG_LIB_DIR))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert!(names.contains(&"libavcodec.so.61".to_owned()), "{names:?}");
        assert!(!names.contains(&"deep.so".to_owned()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::read(dir.join("ffmpeg-lib/libavcodec.so")).unwrap(),
                b"usr/lib/libavcodec.so.61"
            );
            let mode = std::fs::metadata(dir.join("ffmpeg")).unwrap().permissions();
            assert_eq!(mode.mode() & 0o777, 0o755);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn python_slice_keeps_its_tree_without_static_libraries() {
        let inner = libraries(
            &[
                "usr/lib/python3.12/os.py",
                "usr/lib/q/libq.a",
                "usr/etc/tls/cert.pem",
            ],
            &[],
        );
        let bytes = slice(&[
            ("jni/a/libpython.so", b"py".to_vec()),
            ("jni/a/libpython.zip.so", inner),
            ("jni/a/libqjs.so", b"qjs".to_vec()),
        ]);
        let (dir, result) = unpacked("python", &bytes, Layout::Python);
        result.unwrap();
        for (path, present) in [
            ("python/python3", true),
            ("python/qjs", true),
            ("python/usr/lib/python3.12/os.py", true),
            ("python/usr/etc/tls/cert.pem", true),
            ("python/usr/lib/q/libq.a", false),
        ] {
            assert_eq!(dir.join(path).is_file(), present, "{path}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn links_out_of_the_directory_are_refused() {
        for target in ["../../../etc/hosts", "/etc/hosts"] {
            let inner = libraries(&[], &[("usr/lib/libx.so", target)]);
            let bytes = slice(&[("jni/a/libffmpeg.zip.so", inner)]);
            let (dir, result) = unpacked("link", &bytes, Layout::Ffmpeg);
            assert!(
                matches!(result, Err(ComponentError::Archive(_))),
                "{target}"
            );
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn a_truncated_slice_is_an_error() {
        let bytes = slice(&[("jni/a/libffmpeg.so", vec![7; 4096])]);
        let (dir, result) = unpacked("short", &bytes[..bytes.len() - 4], Layout::Ffmpeg);
        assert!(result.is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn large_pages_get_the_aligned_build_with_its_extra_libraries() {
        assert_eq!(ffmpeg_build(4096).version, "7.0.1");
        let aligned = ffmpeg_build(16384);
        assert_eq!(aligned.version, "7.1.1");
        let layout = Layout::FfmpegExtraLibraries;
        assert!(aligned.parts.iter().any(|(_, part)| *part == layout));
        assert_eq!(
            layout.library(Path::new("usr/lib/libexpat.so.1.11.1")),
            Some("ffmpeg-lib/libexpat.so.1.11.1".into())
        );
        assert_eq!(layout.library(Path::new("usr/lib/libssl.so.3")), None);
    }

    #[test]
    fn slices_lie_inside_their_package() {
        for package in [&FFMPEG_7_0, &FFMPEG_7_1, &PYTHON] {
            for slice in [&package.arm64, &package.arm, &package.x86_64] {
                let window = package.window(slice);
                assert!(
                    window.start + window.len < window.resource_len,
                    "{}",
                    package.path
                );
                assert_eq!(slice.sha256.len(), 64);
            }
        }
    }
}
