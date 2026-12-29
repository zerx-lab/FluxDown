//! Read an existing task's torrent artifact on the owning host, never a client-supplied path.

use std::path::{Component, Path, PathBuf};

use fluxdown_protocol::{ApplicationErrorCode, RpcErrorData, RpcErrorObject, TaskDto};
use tokio::io::AsyncReadExt;

const MAX_TORRENT_BYTES: u64 = 4 * 1024 * 1024;

fn invalid(message: impl Into<String>) -> RpcErrorObject {
    invalid_field("taskId", message)
}

fn invalid_field(field: &str, message: impl Into<String>) -> RpcErrorObject {
    let mut data = RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false);
    data.field = Some(field.to_owned());
    RpcErrorObject::application(message, data)
}

fn artifact_path(task: &TaskDto) -> Result<PathBuf, RpcErrorObject> {
    let name = Path::new(&task.file_name);
    let mut components = name.components();
    if task.status != 3
        || task.file_missing
        || task.url.split_once(':').is_some_and(|(scheme, _)| {
            ["magnet", "torrent-file"]
                .iter()
                .any(|bt| scheme.eq_ignore_ascii_case(bt))
        })
        || task.file_name.contains(['/', '\\', '\0'])
        || !matches!(components.next(), Some(Component::Normal(_)))
        || components.next().is_some()
        || !name
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("torrent"))
    {
        return Err(invalid("the task must have a completed .torrent file"));
    }
    Ok(Path::new(&task.save_dir).join(name))
}

async fn open_artifact(path: &Path) -> std::io::Result<tokio::fs::File> {
    let mut options = tokio::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    #[cfg(windows)]
    options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    options.open(path).await
}

pub(crate) async fn read_completed_torrent(task: &TaskDto) -> Result<Vec<u8>, RpcErrorObject> {
    let path = artifact_path(task)?;
    let metadata = tokio::fs::symlink_metadata(&path)
        .await
        .map_err(|error| invalid(format!("torrent file is unavailable: {error:#}")))?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_TORRENT_BYTES {
        return Err(invalid(
            "the torrent artifact must be a nonempty regular file no larger than 4 MiB",
        ));
    }
    let file = open_artifact(&path)
        .await
        .map_err(|error| invalid(format!("could not open torrent artifact: {error:#}")))?;
    let opened = file
        .metadata()
        .await
        .map_err(|error| invalid(format!("could not inspect torrent artifact: {error:#}")))?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if opened.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(invalid("the torrent artifact must not be a reparse point"));
        }
    }
    if !opened.is_file() || opened.len() > MAX_TORRENT_BYTES {
        return Err(invalid(
            "the torrent artifact is not a bounded regular file",
        ));
    }
    let mut bytes = Vec::with_capacity(
        usize::try_from(opened.len()).map_err(|_| invalid("torrent artifact is too large"))?,
    );
    file.take(MAX_TORRENT_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|error| invalid(format!("could not read torrent artifact: {error:#}")))?;
    if bytes.is_empty()
        || u64::try_from(bytes.len()).map_err(|_| invalid("torrent artifact is too large"))?
            > MAX_TORRENT_BYTES
    {
        return Err(invalid("the torrent artifact is empty or exceeds 4 MiB"));
    }
    validated_metainfo(bytes, "taskId").await
}

/// Return `bytes` if they are valid torrent metainfo; `field` names the parameter to blame.
pub(crate) async fn validated_metainfo(
    bytes: Vec<u8>,
    field: &str,
) -> Result<Vec<u8>, RpcErrorObject> {
    let checked = tokio::task::spawn_blocking(move || {
        fluxdown_engine::bt_downloader::valid_torrent_metainfo(&bytes).then_some(bytes)
    })
    .await
    .map_err(|error| {
        RpcErrorObject::application(
            format!("could not validate torrent artifact: {error}"),
            RpcErrorData::new(ApplicationErrorCode::Internal, false),
        )
    })?;
    checked.ok_or_else(|| invalid_field(field, "the artifact is not valid torrent metainfo"))
}

#[cfg(test)]
mod tests {
    use super::{MAX_TORRENT_BYTES, artifact_path, read_completed_torrent};
    use fluxdown_protocol::{ApplicationErrorCode, TaskDto};
    use serde_json::json;

    struct Fixture(std::path::PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .join(format!("fluxdown-torrent-import-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn task(&self, name: &str) -> TaskDto {
            serde_json::from_value(json!({
                "taskId":"source", "url":"https://example.test/seed", "fileName":name,
                "saveDir":self.0, "status":3, "downloadedBytes":12, "totalBytes":12,
                "createdAt":"1"
            }))
            .unwrap()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            if let Err(error) = std::fs::remove_dir_all(&self.0) {
                eprintln!("torrent import fixture cleanup failed: {error:#}");
            }
        }
    }

    #[tokio::test]
    async fn reads_completed_case_insensitive_artifact_from_host_directory() {
        let fixture = Fixture::new();
        let task = fixture.task("课程.TORRENT");
        let bytes =
            b"d4:infod6:lengthi5e4:name1:t12:piece lengthi16384e6:pieces20:AAAAAAAAAAAAAAAAAAAAee";
        tokio::fs::write(fixture.0.join(&task.file_name), bytes)
            .await
            .unwrap();
        assert_eq!(read_completed_torrent(&task).await.unwrap(), bytes);
    }

    #[tokio::test]
    async fn rejects_invalid_torrent_metainfo_in_a_completed_artifact() {
        let fixture = Fixture::new();
        let task = fixture.task("course.torrent");
        for bytes in [
            b"<html>Download authorization expired</html>".as_slice(),
            b"d4:infod4:name1:t12:piece lengthi16384e6:pieces20:AAAAAAAAAAAAAAAAAAAAee",
        ] {
            tokio::fs::write(fixture.0.join(&task.file_name), bytes)
                .await
                .unwrap();
            let data = read_completed_torrent(&task)
                .await
                .unwrap_err()
                .data
                .unwrap();
            assert_eq!(data.code, ApplicationErrorCode::InvalidArgument);
            assert_eq!(data.field.as_deref(), Some("taskId"));
        }
    }

    #[test]
    fn rejects_unfinished_missing_bt_non_torrent_and_non_component_names() {
        let fixture = Fixture::new();
        let mut task = fixture.task("course.torrent");
        for status in [0, 1, 2, 4, 5] {
            task.status = status;
            assert!(artifact_path(&task).is_err());
        }
        task.status = 3;
        task.file_missing = true;
        assert!(artifact_path(&task).is_err());
        task.file_missing = false;
        task.url = "magnet:?xt=fixture".into();
        assert!(artifact_path(&task).is_err());
        task.url.clear();
        for name in [
            "",
            "course.zip",
            "../course.torrent",
            "dir/course.torrent",
            "course.torrent/",
            "dir\\course.torrent",
        ] {
            task.file_name = name.into();
            assert!(artifact_path(&task).is_err(), "{name}");
        }
    }

    #[tokio::test]
    async fn rejects_missing_directory_empty_and_oversized_artifacts() {
        let fixture = Fixture::new();
        let task = fixture.task("course.torrent");
        assert!(read_completed_torrent(&task).await.is_err());
        let path = fixture.0.join(&task.file_name);
        tokio::fs::create_dir(&path).await.unwrap();
        assert!(read_completed_torrent(&task).await.is_err());
        tokio::fs::remove_dir(&path).await.unwrap();
        let file = tokio::fs::File::create(&path).await.unwrap();
        assert!(read_completed_torrent(&task).await.is_err());
        file.set_len(MAX_TORRENT_BYTES + 1).await.unwrap();
        drop(file);
        assert!(read_completed_torrent(&task).await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rejects_symlink_artifacts() {
        let fixture = Fixture::new();
        tokio::fs::write(fixture.0.join("target"), b"torrent bytes")
            .await
            .unwrap();
        std::os::unix::fs::symlink("target", fixture.0.join("course.torrent")).unwrap();
        assert!(
            super::open_artifact(&fixture.0.join("course.torrent"))
                .await
                .is_err()
        );
        assert!(
            read_completed_torrent(&fixture.task("course.torrent"))
                .await
                .is_err()
        );
    }
}
