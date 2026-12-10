use super::{CaptureError, CaptureOutcome, CaptureService};
use fluxdown_protocol::{
    ApplicationErrorCode, CreateTaskRequest, DownloadRequest, ErrorReason, RemoteDispatchParams,
    RpcErrorData,
};
use serde_json::{Value, json};
use std::sync::Arc;

pub(super) const RULES_PREF: &str = "download.capture_device_rules";

pub(super) struct Dispatch {
    pub remote: Arc<crate::remote::RemoteTaskService>,
    pub link: Option<Arc<crate::link::LinkService>>,
}

pub(super) enum RoutedDelivery {
    Accepted,
    Uncertain,
}

fn not_delivered(error: RpcErrorData) -> CaptureError {
    CaptureError::Daemon(error.with_reason(ErrorReason::DispatchNotDelivered))
}

fn http_url(raw: &str) -> Option<reqwest::Url> {
    let raw = raw.trim();
    if raw.contains('\\') || raw.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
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
        let (extension, target) = line.split_once('=')?;
        let extension = extension.trim();
        let extension = extension.strip_prefix('.').unwrap_or(extension);
        let target = target.trim();
        let (kind, id) = target.split_once(':')?;
        (matches!(kind, "link" | "cloud")
            && !id.is_empty()
            && !id.contains([':', '='])
            && !id.chars().any(|ch| ch.is_whitespace() || ch.is_control())
            && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
            && suffix.eq_ignore_ascii_case(extension))
        .then_some(target)
    })
}

pub(super) fn has_only_fallback_ua(request: &DownloadRequest) -> bool {
    request.browser_user_agent_fallback
        && request.headers.as_ref().is_some_and(|headers| {
            headers.len() == 1
                && headers
                    .keys()
                    .any(|name| name.eq_ignore_ascii_case("user-agent"))
        })
}

pub(super) fn portable(request: &DownloadRequest) -> bool {
    http_url(&request.url).is_some_and(|url| url.username().is_empty() && url.password().is_none())
        && request.cookies.trim().is_empty()
        && request.referrer.trim().is_empty()
        && (request
            .headers
            .as_ref()
            .is_none_or(std::collections::HashMap::is_empty)
            || has_only_fallback_ua(request))
        && request
            .method
            .as_deref()
            .is_none_or(|method| method.eq_ignore_ascii_case("GET"))
        && request.body.is_none()
        && request.audio_url.as_deref().is_none_or(str::is_empty)
}

enum DeviceRoute<'a> {
    Cloud(&'a crate::remote::RemoteTaskService, &'a str),
    Link(&'a crate::link::LinkService, &'a str),
}

impl CaptureService {
    pub(super) fn route_available(&self, target: &str) -> bool {
        self.available_route(target).is_some()
    }

    fn available_route<'a>(&'a self, target: &'a str) -> Option<DeviceRoute<'a>> {
        let dispatch = self.dispatch.as_ref()?;
        let (kind, id) = target.split_once(':')?;
        self.events.inspect(|snapshot| match kind {
            "cloud" => (!snapshot
                .session
                .as_ref()
                .is_some_and(|session| session.device.device_id == id)
                && snapshot
                    .cloud_devices
                    .iter()
                    .any(|device| !device.is_current && device.device_id == id))
            .then_some(DeviceRoute::Cloud(&dispatch.remote, id)),
            "link" => {
                let link = dispatch.link.as_deref()?;
                snapshot
                    .linked_devices
                    .iter()
                    .any(|device| !device.revoked && device.fingerprint == id)
                    .then_some(DeviceRoute::Link(link, id))
            }
            _ => None,
        })
    }

    pub(super) async fn dispatch_routed(
        &self,
        target: &str,
        request: &DownloadRequest,
        file_name: &str,
        save_dir: Option<&str>,
    ) -> Result<RoutedDelivery, CaptureError> {
        let unavailable =
            || not_delivered(RpcErrorData::new(ApplicationErrorCode::Unavailable, false));
        if !portable(request) {
            return Err(unavailable());
        }
        let route = self.available_route(target).ok_or_else(unavailable)?;
        let name = if file_name.trim().is_empty() {
            request.filename.trim()
        } else {
            file_name.trim()
        };
        let name = (!name.is_empty()).then_some(name);
        let result = match route {
            DeviceRoute::Link(link, id) => link
                .dispatch(id, request.url.trim(), name, save_dir)
                .await
                .map(|_| ())
                .map_err(|error| crate::link::rpc_error(&error, crate::link::ErrorContext::Peer)),
            DeviceRoute::Cloud(remote, id) => remote
                .dispatch(RemoteDispatchParams {
                    to_device: id.to_owned(),
                    url: request.url.trim().to_owned(),
                    file_name: name.map(str::to_owned),
                    save_dir: save_dir.map(str::to_owned),
                })
                .await
                .map(|_| ())
                .map_err(crate::remote::RemoteError::into_rpc_error),
        };
        match result {
            Ok(()) => Ok(RoutedDelivery::Accepted),
            Err(data) if data.reason == Some(ErrorReason::DispatchDeliveryUncertain) => {
                Ok(RoutedDelivery::Uncertain)
            }
            Err(data) => Err(not_delivered(data)),
        }
    }
}

impl CaptureService {
    pub(crate) async fn resolve_routed(
        self: &Arc<Self>,
        transaction_id: &str,
        target: String,
        form: Option<CreateTaskRequest>,
    ) -> Result<Value, CaptureError> {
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
                || form.start_paused
                || form.ignore_tls_errors
                || form.save_site_auth
                || form.method.is_some()
                || form.body.is_some()
                || form.audio_url.is_some()
                || form.torrent_b64.is_some()
        }) {
            return Err(not_delivered(RpcErrorData::new(
                ApplicationErrorCode::InvalidArgument,
                false,
            )));
        }
        let work = self.shell.hold_capture_work().ok_or_else(|| {
            not_delivered(RpcErrorData::new(ApplicationErrorCode::Unavailable, true))
        })?;
        let (request, claim) = {
            let mut pending = self.pending.lock().await;
            let transaction = pending
                .iter_mut()
                .find(|tx| tx.public.transaction_id == transaction_id && tx.is_visible())
                .ok_or(CaptureError::NotFound)?;
            if (transaction.public.suggested_target.is_none()
                && transaction.public.routing_error.is_none())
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
            transaction.routed_in_flight = true;
            let request = transaction.request.clone();
            self.publish_pending(&pending);
            (request, claim)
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
            let delivery = service.dispatch_routed(&target, &request, name, dir).await;
            let mut pending = service.pending.lock().await;
            drop(claim);
            let delivery = match delivery {
                Ok(delivery) => delivery,
                Err(error) => {
                    // The slot and claim prevented other resolution while the send ran.
                    // Publish the original transaction only after a definite refusal.
                    if let Some(transaction) =
                        pending.iter_mut().find(|tx| tx.public.transaction_id == id)
                    {
                        transaction.routed_in_flight = false;
                    }
                    service.publish_pending(&pending);
                    return Err(error);
                }
            };
            let uncertain = matches!(delivery, RoutedDelivery::Uncertain);
            pending.retain(|tx| tx.public.transaction_id != id);
            service.record_outcome(
                &id,
                if uncertain {
                    CaptureOutcome::Uncertain
                } else {
                    CaptureOutcome::Accepted
                },
            );
            service.publish_pending(&pending);
            Ok(if uncertain {
                json!({"accepted": true, "deliveryStatus": "uncertain"})
            } else {
                json!({"accepted": true})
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
    use super::*;

    #[test]
    fn only_a_synthesized_user_agent_is_optional_for_url_only_delivery() {
        let mut wire = json!({
            "url": "https://host.test/patch.zip",
            "headers": { "uSeR-aGeNt": "Browser/1" }
        });
        let legacy: DownloadRequest = serde_json::from_value(wire.clone()).unwrap();
        assert!(!portable(&legacy));

        wire["browserUserAgentFallback"] = json!(true);
        let mut request: DownloadRequest = serde_json::from_value(wire).unwrap();
        assert!(portable(&request));

        request.cookies = "session=secret".into();
        assert!(!portable(&request));
        request.cookies.clear();
        request.method = Some("POST".into());
        assert!(!portable(&request));
        request.method = None;

        for name in ["Authorization", "Referer", "X-Required", "User-Agent"] {
            let headers = request.headers.as_mut().unwrap();
            headers.insert(name.into(), "extra".into());
            assert!(!portable(&request), "{name}");
            request.headers.as_mut().unwrap().remove(name);
        }
        request.headers = Some([("Authorization".into(), "secret".into())].into());
        assert!(!portable(&request));
    }

    #[test]
    fn size_hints_remain_portable() {
        let mut request: DownloadRequest = serde_json::from_value(json!({
            "url": "https://host.test/patch.zip",
            "fileSize": -1,
        }))
        .unwrap();
        assert!(portable(&request));
        request.file_size = Some(1);
        assert!(portable(&request));
    }

    #[test]
    fn filename_precedes_decoded_path_and_credentials_block_delivery() {
        let mut request: DownloadRequest =
            serde_json::from_value(json!({"url": "https://host.test/patch%2EZIP?next=a.exe"}))
                .unwrap();
        let rules = "..zip=link:bad\n.ZIP=link:paired\nzip=cloud:second";
        assert_eq!(target(rules, &request), Some("link:paired"));
        request.filename = "manual.exe".into();
        assert_eq!(target(rules, &request), None);
        request.filename.clear();
        request.cookies = "session=secret".into();
        assert_eq!(target(rules, &request), Some("link:paired"));
        assert!(!portable(&request));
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
