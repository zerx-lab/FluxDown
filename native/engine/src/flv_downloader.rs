//! Explicit HTTP-FLV recording. A checkpoint represents one connection, even
//! before its first sample. A later run may seal it but never append another GET.
use std::path::Path;

use tokio_util::sync::CancellationToken;

use crate::downloader::{
    self,
    outcome::{AfterCommit, WorkerOutcome},
};
use crate::error::DownloadError;
use crate::file_exists::OverwritePolicy;
use crate::job::{DownloadParams, ProgressUpdate};
use crate::model::TaskRuntime;
use crate::path_guard::TEMP_EXT;
use crate::publication::ReusePublication;
use crate::recording::{Control, journal, store::Track};
use crate::transfer_activity::next_sample_sequence;
use crate::url_kind::ProtocolKind;

mod parser;
mod stream;
#[cfg(test)]
mod tests;

const TRACK_ID: &str = "flv:v1";

#[derive(Default)]
struct Progress {
    received: i64,
    written: i64,
}

impl Progress {
    async fn sample(&self, p: &DownloadParams, active: bool, baseline: Option<i64>) {
        send(
            p,
            ProgressUpdate {
                task_id: p.task_id.clone(),
                status: 1,
                downloaded_bytes: self.written,
                download_baseline: baseline,
                transfer_bytes: Some(self.received),
                runtime: Some(TaskRuntime {
                    task_id: p.task_id.clone(),
                    sampled_at_ms: chrono::Utc::now().timestamp_millis(),
                    sample_sequence: next_sample_sequence(),
                    active_transfers: Some(u32::from(active)),
                    parallelism_limit: Some(1),
                    recording: Some("flv"),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await;
    }
}

async fn send(p: &DownloadParams, frame: ProgressUpdate) {
    if p.progress_tx.send(frame).await.is_err() {
        tracing::debug!("FLV progress receiver closed");
    }
}

pub(crate) async fn run(mut params: DownloadParams, control: &Control) -> WorkerOutcome {
    let mut progress = Progress::default();
    match run_inner(&mut params, control, &mut progress).await {
        Ok(name) => {
            let mut outcome =
                WorkerOutcome::completed(params.task_id.clone(), progress.written, name);
            if let WorkerOutcome::Completed(completion) = &mut outcome {
                completion.frame.transfer_bytes = Some(progress.received);
                let db = params.db.clone();
                let task_id = params.task_id.clone();
                completion.after_commit = Some(AfterCommit::recording(async move {
                    if let Err(error) = journal::reconcile(&db, &task_id).await {
                        crate::logger::report_warning(
                            "flv-download",
                            "retire delivery journal",
                            &error,
                        );
                    }
                }));
            }
            outcome
        }
        Err(error) => {
            let error = match error {
                DownloadError::Request(error) => DownloadError::Request(error.without_url()),
                error => error,
            };
            if !matches!(error, DownloadError::Cancelled) {
                crate::logger::report_error("flv-download", "record stream", &error);
            }
            let mut outcome = WorkerOutcome::from_transfer_error(&error);
            if let WorkerOutcome::Failed(failure) = &mut outcome {
                failure.transfer_bytes = Some(progress.received);
            }
            outcome
        }
    }
}

async fn run_inner(
    p: &mut DownloadParams,
    control: &Control,
    progress: &mut Progress,
) -> Result<String, DownloadError> {
    let row =
        p.db.load_task_by_id(&p.task_id)
            .await?
            .ok_or(DownloadError::Cancelled)?;
    // The manager activates the row before spawning us. Never write status 1
    // here: pause can win while Track::open is awaiting durable storage.
    if !matches!(row.status, 1 | 5) || p.cancel_token.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }
    downloader::enter_run_phase(&p.db, &p.task_id, 1).await?;
    progress.written = row.downloaded_bytes;
    if p.spec.method != reqwest::Method::GET
        || p.spec.body.is_some()
        || p.spec.offline_delivery.is_some()
        || p.audio_url.is_some()
        || p.preprobed.is_some()
        || !p.checksum.is_empty()
        || !url::Url::parse(&p.url).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
    {
        return Err(DownloadError::Other(
            "HTTP-FLV requires a single direct HTTP(S) GET".into(),
        ));
    }
    let dir = Path::new(&p.save_dir);
    let temp = dir.join(format!("{}{TEMP_EXT}", p.file_name));
    let target = dir.join(&p.file_name);
    let key = format!("hls_resume_{}", p.task_id);
    let existing = p.db.get_config(&key).await?.is_some();
    if !existing && progress.written != 0 {
        return Err(DownloadError::Other("missing HTTP-FLV checkpoint".into()));
    }
    // Queued first runs may also carry is_resume. Never grant a new connection
    // permission to open a checkpoint created between this read and the claim.
    let mut track = Track::open(
        &p.db,
        control,
        &temp,
        &key,
        existing && p.is_resume,
        TRACK_ID,
    )
    .await?;
    progress.written = track.bytes();
    progress.sample(p, false, Some(progress.written)).await;
    if !existing {
        let result = stream::record(p, &mut track, progress).await;
        p.db.update_task_progress(&p.task_id, progress.written)
            .await?;
        progress.sample(p, false, None).await;
        match result {
            Err(DownloadError::Cancelled) if control.is_saving() => {}
            other => other?,
        }
    }
    let has_media = track.units() > 0;
    drop(track);
    if p.cancel_token.is_cancelled() && !control.is_saving() {
        return Err(DownloadError::Cancelled);
    }
    let seal = control.seal(has_media)?;
    p.cancel_token = CancellationToken::new();
    let delivery = journal::begin(&p.db, &p.task_id, seal, &temp, None, &target).await?;
    let avoid = crate::media_output::sibling_avoid(p).await;
    let lease = {
        let publication = ReusePublication::lock(&p.db).await;
        let name = crate::output::claim_output_name_locked(
            &publication,
            &temp,
            dir,
            &p.file_name,
            &OverwritePolicy::Never,
            &avoid,
            false,
        )
        .await?;
        let path = dir.join(&name);
        p.db.update_task_file_info(&p.task_id, &name, progress.written)
            .await?;
        p.file_name = name;
        publication.protect_intermediate(path)
    };
    send(
        p,
        ProgressUpdate {
            task_id: p.task_id.clone(),
            file_name: p.file_name.clone(),
            status: 1,
            downloaded_bytes: progress.written,
            total_bytes: progress.written,
            transfer_bytes: Some(progress.received),
            ..Default::default()
        },
    )
    .await;
    let replacement = crate::category_route::finalize_output(p, ProtocolKind::Http, Some(lease))
        .await
        .map_err(|error| match error {
            DownloadError::Cancelled => {
                DownloadError::Other("HTTP-FLV delivery interrupted".into())
            }
            other => other,
        })?;
    if let Some((_, bytes)) = replacement {
        progress.written = bytes;
    }
    let row =
        p.db.load_task_by_id(&p.task_id).await?.ok_or_else(|| {
            DownloadError::Other("HTTP-FLV task disappeared during delivery".into())
        })?;
    let path = Path::new(&row.save_dir).join(&row.file_name);
    journal::landed(&p.db, &p.task_id, delivery, &path).await?;
    p.db.update_task_progress(&p.task_id, progress.written)
        .await?;
    Ok(row.file_name)
}
