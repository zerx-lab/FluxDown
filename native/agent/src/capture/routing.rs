use super::{CaptureError, CaptureOutcome, CaptureService};
use fluxdown_protocol::capture_link::{capture_device_rule, capture_extension};
use fluxdown_protocol::{
    AgentSnapshot, ApplicationErrorCode, CreateTaskRequest, DownloadRequest, RemoteDispatchParams,
    RpcErrorData,
};
use serde_json::{Value, json};
use std::sync::Arc;

pub(super) const RULES_PREF: &str = "download.capture_device_rules";

pub(super) struct Dispatch {
    pub remote: Arc<crate::remote::RemoteTaskService>,
    pub link: Option<Arc<crate::link::LinkService>>,
}

fn http_url(raw: &str) -> Option<reqwest::Url> {
    let raw = raw.trim();
    if !raw.contains("://")
        || raw.contains('\\')
        || raw.chars().any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return None;
    }
    let url = reqwest::Url::parse(raw).ok()?;
    matches!(url.scheme(), "http" | "https").then_some(url)
}

pub(super) fn target<'a>(rules: &'a str, request: &DownloadRequest) -> Option<&'a str> {
    if !request.save_dir.trim().is_empty() {
        return None;
    }
    let url = http_url(&request.url)?;
    let name = request.filename.trim();
    let decoded;
    let name = if name.is_empty() {
        decoded =
            fluxdown_protocol::capture_link::percent_decode(url.path_segments()?.next_back()?);
        decoded.as_str()
    } else {
        name
    };
    let (stem, suffix) = name.rsplit_once('.')?;
    if stem.is_empty() || suffix.is_empty() || name.contains(['/', '\\']) {
        return None;
    }
    rules.lines().find_map(|line| {
        let (extensions, target) = capture_device_rule(line)?;
        extensions
            .split(',')
            .filter_map(capture_extension)
            .any(|extension| suffix.eq_ignore_ascii_case(extension))
            .then_some(target)
    })
}

pub(super) fn is_fallback_ua(name: &str) -> bool {
    name == "User-Agent"
}

pub(super) fn portable(request: &DownloadRequest) -> bool {
    let hints = request.routing_hints.unwrap_or_default();
    !hints.context_unknown
        && http_url(&request.url).is_some_and(|url| {
            url.username().is_empty()
                && url.password().is_none()
                && (!request.hls_hint
                    || url.path().rsplit_once('.').is_some_and(|(_, suffix)| {
                        suffix.eq_ignore_ascii_case("m3u8") || suffix.eq_ignore_ascii_case("m3u")
                    }))
        })
        && request.cookies.trim().is_empty()
        && (request.referrer.trim().is_empty() || hints.page_referrer)
        && request.headers.as_ref().is_none_or(|headers| {
            headers.is_empty()
                || (hints.fallback_user_agent
                    && headers.len() == 1
                    && headers.keys().all(|name| is_fallback_ua(name)))
        })
        && request.allows_url_split()
}

pub(super) fn available(snapshot: &AgentSnapshot, target: &str) -> bool {
    if let Some(id) = target.strip_prefix("cloud:") {
        !snapshot
            .session
            .as_ref()
            .is_some_and(|session| session.device.device_id == id)
            && snapshot
                .cloud_devices
                .iter()
                .any(|device| !device.is_current && device.device_id == id)
    } else if let Some(id) = target.strip_prefix("link:") {
        snapshot
            .linked_devices
            .iter()
            .any(|device| !device.revoked && device.fingerprint == id)
    } else {
        false
    }
}

impl CaptureService {
    pub(super) fn route_available(&self, target: &str) -> bool {
        self.dispatch.as_ref().is_some_and(|dispatch| {
            (!target.starts_with("link:") || dispatch.link.is_some())
                && self.events.inspect(|snapshot| available(snapshot, target))
        })
    }

    /// Keep the capture available only when the transport proves it was not delivered.
    async fn dispatch_routed(
        &self,
        target: &str,
        request: &DownloadRequest,
        (file_name, file_name_explicit): (&str, bool),
        save_dir: Option<&str>,
        may_have_sent: &mut bool,
    ) -> Result<bool, CaptureError> {
        let unavailable = || {
            CaptureError::Daemon(
                RpcErrorData::new(ApplicationErrorCode::Conflict, false)
                    .with_reason(fluxdown_protocol::ErrorReason::TargetDeviceOffline)
                    .confirm_dispatch_rejection(),
            )
        };
        let dispatch = self.dispatch.as_ref().ok_or_else(unavailable)?;
        if !self.events.inspect(|snapshot| available(snapshot, target)) {
            return Err(unavailable());
        }
        let captured_name = request.filename.trim();
        let file_name = file_name.trim();
        let name_is_hint =
            file_name.is_empty() || (!file_name_explicit && file_name == captured_name);
        let name = if file_name.is_empty() {
            captured_name
        } else {
            file_name
        };
        let name = (!name.is_empty()).then_some(name);
        let delivered = if let Some(id) = target.strip_prefix("link:") {
            let link = dispatch.link.as_ref().ok_or_else(unavailable)?;
            match link
                .dispatch_with_delivery(
                    id,
                    request.url.trim(),
                    name,
                    save_dir,
                    name_is_hint,
                    Some(&mut *may_have_sent),
                )
                .await
            {
                Ok(_) => true,
                Err(error) => {
                    let error = crate::link::rpc_error(&error, crate::link::ErrorContext::Peer)
                        .confirm_dispatch_rejection();
                    if !error.is_dispatch_delivery_uncertain() {
                        return Err(CaptureError::Daemon(error));
                    }
                    false
                }
            }
        } else if let Some(id) = target.strip_prefix("cloud:") {
            match dispatch
                .remote
                .dispatch_with_delivery(
                    RemoteDispatchParams {
                        to_device: id.to_owned(),
                        url: request.url.trim().to_owned(),
                        file_name: name.map(str::to_owned),
                        name_is_hint,
                        save_dir: save_dir.map(str::to_owned),
                    },
                    Some(&mut *may_have_sent),
                )
                .await
            {
                Ok(_) => true,
                Err(error) => {
                    let error = error.into_dispatch_rpc_error();
                    if !error.is_dispatch_delivery_uncertain() {
                        return Err(CaptureError::Daemon(error));
                    }
                    false
                }
            }
        } else {
            return Err(unavailable());
        };
        Ok(delivered)
    }
}

pub(super) enum RouteOutcome {
    Dispatched,
    Uncertain,
    Offered(CaptureError),
}

impl CaptureService {
    pub(crate) async fn resolve_routed(
        self: &Arc<Self>,
        transaction_id: &str,
        target: String,
        form: Option<CreateTaskRequest>,
        file_name_explicit: bool,
    ) -> Result<Value, CaptureError> {
        match self
            .resolve_route(transaction_id, target, form, file_name_explicit, None)
            .await?
        {
            RouteOutcome::Dispatched => Ok(json!({"accepted": true})),
            RouteOutcome::Uncertain => Ok(json!({"accepted": true, "deliveryStatus": "uncertain"})),
            RouteOutcome::Offered(error) => Err(error),
        }
    }

    pub(super) async fn resolve_route(
        self: &Arc<Self>,
        transaction_id: &str,
        target: String,
        form: Option<CreateTaskRequest>,
        file_name_explicit: bool,
        silent_deadline: Option<tokio::time::Instant>,
    ) -> Result<RouteOutcome, CaptureError> {
        // A silent route already owns its batch's guard. Only manual confirmation
        // acquires a new one, and that guard moves into the detached worker.
        let work = if silent_deadline.is_none() {
            Some(self.events.begin_capture().ok_or(CaptureError::Stopping)?)
        } else {
            None
        };
        let deadline = silent_deadline.unwrap_or_else(super::capture_deadline);
        let invalid = || {
            CaptureError::Daemon(RpcErrorData::new(
                ApplicationErrorCode::InvalidArgument,
                false,
            ))
        };
        if form.as_ref().is_some_and(|form| {
            !form.cookies.trim().is_empty()
                || !form.referrer.trim().is_empty()
                || !form.user_agent.trim().is_empty()
                || !form.http_user.is_empty()
                || !form.http_password.is_empty()
                || form
                    .headers
                    .as_ref()
                    .is_some_and(|headers| !headers.is_empty())
                || !form.proxy_url.trim().is_empty()
                || !form.checksum.trim().is_empty()
                || form.segments != 0
                || !form.queue_id.is_empty()
                || form.start_paused
                || form.ignore_tls_errors
                || form.save_site_auth
                || form.method.is_some()
                || form.body.is_some()
                || form.audio_url.is_some()
                || form.torrent_b64.is_some()
        }) {
            return Err(invalid());
        }
        let (request, claim) = {
            let mut pending = self.pending.lock().await;
            let transaction = pending
                .iter_mut()
                .find(|tx| {
                    tx.settling_silently == silent_deadline.is_some()
                        && tx.public.transaction_id == transaction_id
                })
                .ok_or(CaptureError::NotFound)?;
            if transaction.public.suggested_target.is_none()
                || transaction.public.routing_error.as_deref() == Some(super::CONTEXT_REQUIRED)
                || !portable(&transaction.request)
            {
                return Err(invalid());
            }
            let claim = transaction
                .group_creation
                .get_or_insert_with(Default::default)
                .clone()
                .try_lock_owned()
                .map_err(|_| CaptureError::Busy)?;
            (transaction.request.clone(), claim)
        };
        let service = Arc::clone(self);
        let id = transaction_id.to_owned();
        tokio::spawn(async move {
            let _work = work;
            let name = form.as_ref().map_or("", |form| form.file_name.as_str());
            let dir = form
                .as_ref()
                .map(|form| form.save_dir.trim())
                .filter(|dir| !dir.is_empty());
            let mut may_have_sent = false;
            let result = if tokio::time::Instant::now() >= deadline {
                Err(CaptureError::NotDelivered)
            } else {
                match tokio::time::timeout_at(
                    deadline,
                    service.dispatch_routed(
                        &target,
                        &request,
                        (name, file_name_explicit),
                        dir,
                        &mut may_have_sent,
                    ),
                )
                .await
                {
                    Ok(result) => result,
                    Err(_) if may_have_sent => Ok(false),
                    Err(_) => Err(CaptureError::NotDelivered),
                }
            };
            let mut pending = service.pending.lock().await;
            let delivered = match result {
                Ok(delivered) => delivered,
                Err(error) => {
                    drop(claim);
                    if let Some(row) = pending
                        .iter_mut()
                        .find(|row| row.public.transaction_id == id)
                    {
                        let mut changed = row.settling_silently;
                        row.settling_silently = false;
                        if !matches!(error, CaptureError::NotDelivered)
                            && row.public.routing_error.as_deref()
                                != Some("captureRoutingDispatchFailed")
                        {
                            row.public.routing_error =
                                Some("captureRoutingDispatchFailed".to_owned());
                            changed = true;
                        }
                        if changed {
                            service.publish_pending(&pending);
                        }
                    }
                    return Ok(RouteOutcome::Offered(error));
                }
            };
            pending.retain(|tx| tx.public.transaction_id != id);
            drop(claim);
            // Silent rows have never issued a confirmation ID to a client.
            if silent_deadline.is_none() {
                service.record_outcome(
                    &id,
                    Some(if delivered {
                        CaptureOutcome::Accepted
                    } else {
                        CaptureOutcome::Uncertain
                    }),
                );
                service.publish_pending(&pending);
            }
            Ok(if delivered {
                RouteOutcome::Dispatched
            } else {
                RouteOutcome::Uncertain
            })
        })
        .await
        .map_err(|_| {
            CaptureError::Daemon(RpcErrorData::new(ApplicationErrorCode::Internal, false))
        })?
    }
}

#[cfg(test)]
mod tests {
    use super::{DownloadRequest, portable, target};
    use serde_json::json;

    #[test]
    fn filename_precedes_decoded_path_and_credentials_block_delivery() {
        let mut request: DownloadRequest =
            serde_json::from_value(json!({"url": "https://host.test/patch%2EZIP?next=a.exe"}))
                .unwrap();
        let rules = "..zip=link:bad\n.pdf, .ZIP=link:paired\nzip=cloud:second";
        assert_eq!(target(rules, &request), Some("link:paired"));
        request.filename = "manual.exe".into();
        assert_eq!(target(rules, &request), None);
        request.filename.clear();
        request.cookies = "session=secret".into();
        assert_eq!(target(rules, &request), Some("link:paired"));
        assert!(!portable(&request));
    }

    #[test]
    fn device_routing_requires_the_target_to_recognize_the_playlist() {
        for (path, expected) in [
            ("file?id=.m3u8", false),
            ("file.mp4", false),
            ("list.M3U8?key=1", true),
            ("list.m3u", true),
        ] {
            let request: DownloadRequest = serde_json::from_value(json!({
                "url": format!("https://host.test/{path}"), "hlsHint": true,
            }))
            .unwrap();
            assert_eq!(portable(&request), expected, "{path}");
        }
    }

    #[test]
    fn size_hints_are_portable_but_original_request_headers_are_not() {
        let wire = json!({"url": "https://host.test/file.zip", "fileSize": -1});
        let public: DownloadRequest = serde_json::from_value(wire.clone()).unwrap();
        assert!(portable(&public));
        for (field, value) in [
            ("referrer", json!("https://host.test/required")),
            ("cookies", json!("session=secret")),
            ("headers", json!({"Referer": "https://host.test/required"})),
            ("headers", json!({"Cookie": "session=secret"})),
            ("headers", json!({"User-Agent": "request-specific"})),
            (
                "routingHints",
                json!({"contextUnknown": true, "pageReferrer": true, "fallbackUserAgent": true}),
            ),
        ] {
            let mut captured = wire.clone();
            captured[field] = value;
            let captured: DownloadRequest = serde_json::from_value(captured).unwrap();
            assert!(!portable(&captured), "{field}");
        }
    }

    #[test]
    fn explicit_local_directory_and_non_http_requests_do_not_route() {
        let mut request: DownloadRequest =
            serde_json::from_value(json!({"url": "https://host.test/a.zip", "saveDir": "/local"}))
                .unwrap();
        let rules = "zip=link:paired";
        assert_eq!(target(rules, &request), None);
        request.save_dir.clear();
        request.url = "ftp://host.test/a.zip".into();
        assert_eq!(target(rules, &request), None);
    }
}
