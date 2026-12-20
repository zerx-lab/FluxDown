//! The settings store owns the request across window teardown. Only a visible row opens the
//! read gate; a reconnect invalidates both the previous snapshot and late replies.

use std::collections::BTreeSet;
use std::future::poll_fn;
use std::pin::pin;
use std::time::Duration;

use fluxdown_protocol::{
    ApplicationErrorCode, DropFolderConfigure, DropFolderQuery, DropFolderRetry, DropFolderStatus,
    RpcErrorData, method,
};
use gpui::Context;
use serde_json::{Value, json};

use super::SettingsStore;

pub(crate) const LOAD: &str = "dropFolder";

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
    pub paged: bool,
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

    fn accept_status(&mut self, status: DropFolderStatus, paged: bool) {
        // A successful reconciliation proves connectivity, not the outcome of the lost write.
        if self.error == Some(Failure::Rpc(ApplicationErrorCode::Unavailable)) {
            self.error = Some(Failure::Interrupted);
        }
        self.status = Some(status);
        self.paged = paged;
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
            Self::Page(before) => (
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
        let mutation = matches!(
            action,
            Action::Configure(_) | Action::Rescan | Action::Retry(_)
        );
        let paged = matches!(action, Action::Page(Some(_)));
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
            .map_err(|error| error.code)
            .and_then(|value| {
                serde_json::from_value(value).map_err(|_| ApplicationErrorCode::Internal)
            });
            let Ok(()) = this.update(cx, |store, cx| {
                if request != store.drop_folder.request {
                    return;
                }
                store.busy.remove(LOAD);
                match result {
                    Ok(status) => store.drop_folder.accept_status(status, paged),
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
            false,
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
        state.accept_status(DropFolderStatus::default(), false);
        assert_eq!(state.error, Some(Failure::Interrupted));
        assert_eq!(state.operation, Operation::Retry("original-task".into()));
        state.start(Action::Refresh);
        assert_eq!(state.operation, Operation::Refresh);
        assert!(state.error.is_none());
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
