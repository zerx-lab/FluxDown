//! Publish the agent-owned category preference to the local RSS scheduler. A full,
//! possibly empty snapshot also releases the supervised daemon's startup barrier.

use std::sync::Arc;
use std::time::Duration;

use fluxdown_protocol::{AgentEvent, ApplicationErrorCode, ServiceEvent, method};
use tokio::sync::broadcast::error::RecvError;
use tokio_util::sync::CancellationToken;

use crate::category_dir::category_route;
use crate::daemon_client::DaemonClient;
use crate::event_hub::AgentEventHub;

pub(crate) const BOOTSTRAP_ENV: &str = "FLUXDOWN_RSS_CATEGORY_BOOTSTRAP";
const RETRY_MIN: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(30);

pub(crate) async fn run(
    events: AgentEventHub,
    daemon: Arc<DaemonClient>,
    cancel: CancellationToken,
) {
    tokio::select! {
        () = cancel.cancelled() => {}
        () = publish(&events, &daemon) => {}
    }
}

async fn publish(events: &AgentEventHub, daemon: &DaemonClient) {
    let mut frames = events.subscribe();
    let mut installed = None;
    let mut backoff = RETRY_MIN;
    loop {
        // Events are wakeups, not the source of the next payload: changes may have
        // accumulated while the previous RPC was in flight.
        let route = events.inspect(|snapshot| {
            snapshot
                .daemon_connected
                .then(|| category_route(&snapshot.preferences.values).unwrap_or_default())
        });
        let mut retry = None;
        let mut unsupported = false;
        if let Some(route) = route
            && installed.as_ref() != Some(&route)
        {
            let result = daemon
                .call::<_, bool>(method::DAEMON_RSS_CATEGORY_ROUTE, Some(&route))
                .await;
            if matches!(result, Ok(true)) {
                installed = Some(route);
                backoff = RETRY_MIN;
            } else if matches!(&result, Err(error) if error.code == ApplicationErrorCode::Unsupported)
            {
                // A legacy daemon cannot gain support on a preference edit or a timer.
                unsupported = true;
                tracing::debug!("daemon does not support RSS categories; waiting for reconnect");
            } else {
                // A lost acknowledgement may mean the old snapshot was replaced.
                installed = None;
                if backoff == RETRY_MIN {
                    tracing::warn!(
                        code = ?result.err().map(|error| error.code),
                        "could not publish RSS categories; will retry"
                    );
                }
                retry = Some(tokio::time::Instant::now() + backoff);
                backoff = (backoff * 2).min(RETRY_MAX);
            }
        }
        loop {
            let next = match retry {
                Some(deadline) => tokio::select! {
                    biased;
                    () = tokio::time::sleep_until(deadline) => break,
                    frame = frames.recv() => frame,
                },
                None => frames.recv().await,
            };
            match next {
                Ok(frame) => match &frame.event {
                    // Coalesce preferences during backoff, including events queued
                    // behind a failed request. A reconnect still retries immediately.
                    ServiceEvent::Agent(AgentEvent::PreferencesChanged(_))
                        if !unsupported && retry.is_none() =>
                    {
                        break;
                    }
                    ServiceEvent::Agent(AgentEvent::DaemonConnectionChanged(_)) => {}
                    _ => continue,
                },
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return,
            }
            // A reconnect may also be hidden in a gap. Discard the backlog *before*
            // reading the current projection and force delivery even if unchanged.
            frames = frames.resubscribe();
            installed = None;
            backoff = RETRY_MIN;
            break;
        }
    }
}
