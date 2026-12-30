//! The settings store owns the request across window teardown. Only a visible row opens the
//! read gate; a reconnect invalidates both the previous snapshot and late replies.

use std::collections::BTreeSet;
use std::future::poll_fn;
use std::pin::pin;
use std::time::Duration;

use fluxdown_protocol::{
    ApplicationErrorCode, DaemonConfigSnapshot, DropFolderConfigure, DropFolderQuery,
    DropFolderRetry, DropFolderStatus, RpcErrorData, method,
};
use gpui::Context;
use serde_json::{Value, json};

use super::SettingsStore;

pub(crate) const LOAD: &str = "dropFolder";
pub(crate) const RULE_KEY: &str = "bt_file_rule_policy";

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Detail {
    Paths,
    Publish,
    Routine,
}

// Display state only: never retain a command that could replay a consent or retry.
#[derive(Default, PartialEq, Eq, Debug)]
pub(crate) enum Operation {
    #[default]
    Refresh,
    First,
    Next,
    Enable(bool),
    Bt(bool),
    Rules,
    Rescan,
    Retry(String),
}

impl Operation {
    pub fn mutation(&self) -> bool {
        !matches!(self, Self::Refresh | Self::First | Self::Next)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Rpc(ApplicationErrorCode),
    Interrupted,
}

#[derive(Default)]
pub(crate) struct State {
    pub status: Option<DropFolderStatus>,
    pub error: Option<Failure>,
    pub operation: Operation,
    pub before: Option<i64>,
    pub request: u64,
    pub expanded: BTreeSet<Detail>,
}

impl State {
    fn invalidate(&mut self, pending: bool) {
        // Reopening a read gate must not turn a lost response into a success message.
        if self.error == Some(Failure::Interrupted)
            || (pending && self.operation.mutation() && self.error.is_none())
        {
            self.error = Some(Failure::Rpc(ApplicationErrorCode::Unavailable));
        }
        self.status = None;
        self.request = self.request.wrapping_add(1);
        self.expanded.clear();
    }

    fn accept_status(&mut self, status: DropFolderStatus, before: Option<i64>) {
        // A successful reconciliation proves connectivity, not the outcome of the lost write.
        if self.error == Some(Failure::Rpc(ApplicationErrorCode::Unavailable)) {
            self.error = Some(Failure::Interrupted);
        }
        self.status = Some(status);
        self.before = before;
    }

    fn start(&mut self, action: Action) {
        if matches!(action, Action::Open) && self.operation.mutation() && self.error.is_some() {
            return;
        }
        self.error = None;
        self.operation = match action {
            Action::Open | Action::Refresh => Operation::Refresh,
            Action::Page(None) => Operation::First,
            Action::Page(Some(_)) => Operation::Next,
            Action::Rules { .. } | Action::AfterRules(_) => Operation::Rules,
            Action::Configure(params)
                if params.enabled && self.status.as_ref().is_some_and(|s| s.enabled) =>
            {
                Operation::Bt(params.bt_enabled)
            }
            Action::Configure(params) => Operation::Enable(params.enabled),
            Action::Rescan => Operation::Rescan,
            Action::Retry(params) => Operation::Retry(params.task_id),
        };
    }
}

pub(crate) enum Action {
    Open,
    Refresh,
    Page(Option<i64>),
    Rules { revision: u64, policy: String },
    AfterRules(Option<i64>),
    Configure(DropFolderConfigure),
    Rescan,
    Retry(DropFolderRetry),
}

impl Action {
    fn rpc(&self) -> serde_json::Result<(&'static str, Value)> {
        Ok(match self {
            Self::Open | Self::Refresh | Self::Page(None) => {
                (method::DAEMON_DROP_FOLDER_STATUS, json!({}))
            }
            Self::Rules { revision, policy } => (
                method::DAEMON_CONFIG_PATCH,
                json!({"expectedRevision": revision, "values": { (RULE_KEY): policy }}),
            ),
            Self::Page(before) | Self::AfterRules(before) => (
                method::DAEMON_DROP_FOLDER_STATUS,
                serde_json::to_value(DropFolderQuery { before: *before })?,
            ),
            Self::Configure(params) => (
                method::DAEMON_DROP_FOLDER_CONFIGURE,
                serde_json::to_value(params)?,
            ),
            Self::Rescan => (method::DAEMON_DROP_FOLDER_RESCAN, json!({})),
            Self::Retry(params) => (
                method::DAEMON_DROP_FOLDER_RETRY,
                serde_json::to_value(params)?,
            ),
        })
    }
}

impl SettingsStore {
    pub(crate) fn drop_rule_revision(&self) -> u64 {
        self.daemon.revision
    }

    pub(crate) fn should_open_drop_folder(&self) -> bool {
        self.daemon_connected() && !self.load_attempted(LOAD) && !self.in_flight(LOAD)
    }

    pub(super) fn invalidate_drop_folder(&mut self) {
        let pending = self.busy.remove(LOAD);
        self.drop_folder.invalidate(pending);
    }

    pub(crate) fn request_drop_folder(
        &mut self,
        action: Action,
        expected: u64,
        cx: &mut Context<Self>,
    ) {
        if !self.daemon_connected() || self.in_flight(LOAD) {
            return;
        }
        // A confirmation dialog can outlive a connection, even if the server generation repeats.
        if expected != self.drop_folder.request {
            self.drop_folder.start(action);
            self.drop_folder.error = Some(Failure::Rpc(ApplicationErrorCode::Conflict));
            cx.notify();
            return;
        }
        self.begin_load(LOAD);
        self.send_drop_folder(action, cx);
    }

    fn send_drop_folder(&mut self, action: Action, cx: &mut Context<Self>) {
        let rules = matches!(action, Action::Rules { .. });
        let mutation = rules
            || matches!(
                action,
                Action::Configure(_) | Action::Rescan | Action::Retry(_)
            );
        let before = match &action {
            Action::Page(cursor) | Action::AfterRules(cursor) => *cursor,
            _ => None,
        };
        let rpc = action.rpc();
        self.drop_folder.start(action);
        let Ok((method, params)) = rpc else {
            self.drop_folder.error = Some(Failure::Rpc(ApplicationErrorCode::Internal));
            cx.notify();
            return;
        };
        self.begin_busy(LOAD, cx);
        let request = self.drop_folder.request.wrapping_add(1);
        self.drop_folder.request = request;
        let mut reply = self.raw_call(method, params);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let mut deadline = pin!(cx.background_executor().timer(Duration::from_secs(30)));
            let result = poll_fn(|cx| {
                let response = reply.as_mut().poll(cx);
                if response.is_ready() {
                    return response;
                }
                deadline
                    .as_mut()
                    .poll(cx)
                    .map(|_| Err(RpcErrorData::new(ApplicationErrorCode::Timeout, true)))
            })
            .await
            .map_err(|error| error.code);
            let Ok(()) = this.update(cx, |store, cx| {
                if request != store.drop_folder.request {
                    return;
                }
                store.busy.remove(LOAD);
                let result = result.and_then(|value| {
                    if rules {
                        let config = serde_json::from_value::<DaemonConfigSnapshot>(value)
                            .map_err(|_| ApplicationErrorCode::Internal)?;
                        store.absorb_daemon_snapshot(config, cx);
                        // Only a fresh status may unlock consent/retry. Keep the rejection page.
                        store.send_drop_folder(Action::AfterRules(store.drop_folder.before), cx);
                        Ok(None)
                    } else {
                        serde_json::from_value(value)
                            .map(Some)
                            .map_err(|_| ApplicationErrorCode::Internal)
                    }
                });
                match result {
                    Ok(None) => return,
                    Ok(Some(status)) => store.drop_folder.accept_status(status, before),
                    Err(code) => {
                        store.drop_folder.status = None;
                        store.drop_folder.error = Some(Failure::Rpc(code));
                        // Reconcile an uncertain write once. Never replay the mutation or loop
                        // after a failed read, even when the server still reports scanning.
                        if mutation
                            && !matches!(
                                code,
                                ApplicationErrorCode::Unsupported
                                    | ApplicationErrorCode::Unauthorized
                            )
                        {
                            store.send_drop_folder(Action::Open, cx);
                            return;
                        }
                    }
                }
                cx.notify();
            }) else {
                // The app released its settings store.
                return;
            };
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::{Action, Failure, Operation, State};
    use fluxdown_protocol::{
        ApplicationErrorCode, DropFolderConfigure, DropFolderRetry, DropFolderStatus, method,
    };

    #[test]
    fn reopening_refreshes_cached_scan_once_without_overlapping_an_active_request() {
        use super::{LOAD, SettingsStore};
        use crate::store::tests::NullPort;
        use std::sync::Arc;

        let mut store = SettingsStore::new(Arc::new(NullPort));
        store.daemon_connected = true;
        store.reopen_load_gates();
        store.begin_load(LOAD);
        store.drop_folder.accept_status(
            DropFolderStatus {
                available: true,
                scanning: true,
                ..Default::default()
            },
            None,
        );
        assert!(!store.should_open_drop_folder());

        store.reset_load(LOAD);
        assert!(store.should_open_drop_folder());
        store.busy.insert(LOAD);
        assert!(!store.should_open_drop_folder());
        store.busy.remove(LOAD);
        assert!(store.should_open_drop_folder());
        store.begin_load(LOAD);
        assert!(!store.should_open_drop_folder());
    }

    #[test]
    fn reconnect_after_lost_retry_reconciles_once_without_replaying_the_write() {
        let mut state = State::default();
        state.start(Action::Retry(DropFolderRetry {
            generation: 27,
            task_id: "original-task".into(),
            revision: 4,
        }));
        let prior = state.request;
        state.invalidate(true);
        state.invalidate(false);
        assert_ne!(prior, state.request);
        let read = Action::Open;
        let (method, params) = read.rpc().unwrap();
        assert_eq!(method, method::DAEMON_DROP_FOLDER_STATUS);
        assert_eq!(params, serde_json::json!({}));
        state.start(read);
        assert_eq!(
            state.error,
            Some(Failure::Rpc(ApplicationErrorCode::Unavailable))
        );
        state.accept_status(DropFolderStatus::default(), None);
        assert_eq!(state.error, Some(Failure::Interrupted));
        assert_eq!(state.operation, Operation::Retry("original-task".into()));
        state.start(Action::Refresh);
        assert_eq!(state.operation, Operation::Refresh);
        assert!(state.error.is_none());
    }

    #[test]
    fn rule_patch_preserves_the_rejection_page_and_never_grants_or_retries() {
        let mut state = State::default();
        let mut status = DropFolderStatus {
            enabled: true,
            available: true,
            generation: 10,
            ..Default::default()
        };
        state.accept_status(status.clone(), None);
        let save = |revision, include| Action::Rules {
            revision,
            policy: serde_json::json!({
                "formatVersion": 1, "enabled": true, "includeExtensions": include,
                "excludeExtensions": [], "minSizeMiB": 0, "keepSubtitles": false,
            })
            .to_string(),
        };
        let first = save(1, vec!["mkv"]);
        let (method, params) = first.rpc().unwrap();
        assert_eq!(method, method::DAEMON_CONFIG_PATCH);
        let patch: fluxdown_protocol::DaemonConfigPatch = serde_json::from_value(params).unwrap();
        assert_eq!(patch.expected_revision, 1);
        assert_eq!(patch.values.len(), 1);
        assert!(patch.values.contains_key(super::RULE_KEY));
        state.start(first);
        status.rules_enabled = true;
        state.accept_status(status.clone(), None);
        assert!(!state.status.as_ref().unwrap().bt_enabled);
        state.start(Action::Configure(DropFolderConfigure {
            generation: status.generation,
            enabled: true,
            bt_enabled: true,
            confirm_bt: true,
        }));
        assert_eq!(state.operation, Operation::Bt(true));
        status.bt_enabled = true;
        status.generation += 1;
        status
            .rejections
            .push(fluxdown_protocol::DropFolderRejection {
                task_id: "mp4-only".into(),
                code: "bt_rule_no_match".into(),
                revision: 5,
                file: "source".into(),
                line: 0,
            });
        state.accept_status(status, Some(51));
        state.start(save(2, vec!["mkv", "mp4"]));
        let read = Action::AfterRules(state.before);
        assert_eq!(
            read.rpc().unwrap(),
            (
                method::DAEMON_DROP_FOLDER_STATUS,
                serde_json::json!({"before": 51})
            )
        );
        state.start(read);
        assert_eq!(state.operation, Operation::Rules);
        let status = state.status.unwrap();
        let receipt = &status.rejections[0];
        let retry = Action::Retry(DropFolderRetry {
            generation: status.generation,
            task_id: receipt.task_id.clone(),
            revision: receipt.revision,
        });
        assert_eq!(
            retry.rpc().unwrap(),
            (
                method::DAEMON_DROP_FOLDER_RETRY,
                serde_json::json!({"generation": 11, "taskId": "mp4-only", "revision": 5})
            )
        );
    }

    #[test]
    fn bt_revocation_is_not_reported_as_enabling_a_scan() {
        let mut state = State {
            status: Some(DropFolderStatus {
                enabled: true,
                bt_enabled: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut params = DropFolderConfigure {
            generation: 42,
            enabled: true,
            bt_enabled: false,
            confirm_bt: false,
        };
        state.start(Action::Configure(params.clone()));
        assert_eq!(state.operation, Operation::Bt(false));
        params.enabled = false;
        state.start(Action::Configure(params));
        assert_eq!(state.operation, Operation::Enable(false));
    }
}
