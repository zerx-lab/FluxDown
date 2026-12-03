//! Read an existing task's torrent artifact on the owning host, never a client-supplied path.

use std::path::{Component, Path, PathBuf};

use fluxdown_protocol::{ApplicationErrorCode, RpcErrorData, RpcErrorObject, TaskDto};
use tokio::io::AsyncReadExt;

const MAX_TORRENT_BYTES: u64 = 4 * 1024 * 1024;

fn invalid(message: impl Into<String>) -> RpcErrorObject {
    let mut data = RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false);
    data.field = Some("taskId".to_owned());
    RpcErrorObject::application(message, data)
}

fn artifact_path(task: &TaskDto) -> Result<PathBuf, RpcErrorObject> {
    let name = Path::new(&task.file_name);
    let mut components = name.components();
    if task.status != 3
        || task.file_missing
        || task.is_directory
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
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|error| invalid(format!("could not open torrent artifact: {error:#}")))?;
    let opened = file
        .metadata()
        .await
        .map_err(|error| invalid(format!("could not inspect torrent artifact: {error:#}")))?;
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
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::{MAX_TORRENT_BYTES, artifact_path, read_completed_torrent};
    use fluxdown_protocol::TaskDto;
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
        tokio::fs::write(fixture.0.join(&task.file_name), b"torrent bytes")
            .await
            .unwrap();
        assert_eq!(
            read_completed_torrent(&task).await.unwrap(),
            b"torrent bytes"
        );
    }

    #[test]
    fn rejects_unfinished_missing_directory_non_torrent_and_non_component_names() {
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
        task.is_directory = true;
        assert!(artifact_path(&task).is_err());
        task.is_directory = false;
        for name in ["", "course.zip", "../course.torrent", "dir/course.torrent"] {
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
            read_completed_torrent(&fixture.task("course.torrent"))
                .await
                .is_err()
        );
    }
}
