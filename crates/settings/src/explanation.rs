//! Optional explanation view. Closing or invalidating this view drops the transport future.
use crate::SettingsStore;
use fluxdown_ui_components::{
    ButtonVariant, ControlExt as _, button, dialog_scroll_body, dialog_title, form, form_field,
};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::active_theme;
use gpui::{
    App, AppContext as _, ClickEvent, Context, Entity, IntoElement, ParentElement, Render,
    SharedString, Styled, Task, Window, div, px,
};
use gpui_component::{
    WindowExt as _, h_flex,
    input::{Input, InputEvent, InputState},
};
use std::hash::{BuildHasher as _, RandomState};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
enum KeyAction {
    Save,
    Load,
    Delete,
}

type StoredKey = (String, Vec<u8>);

enum KeyTask {
    Save(Task<gpui::Result<()>>),
    Load(Task<gpui::Result<Option<StoredKey>>>),
    Delete(Task<gpui::Result<()>>),
}

const KEY_USERNAME: &str = "fluxdown-diagnostic-api-key";

fn credential_target(account: Option<&str>, endpoint: &str, model: &str) -> String {
    // Windows credential names are case-insensitive. Encode each exact UTF-8 field
    // separately so case, delimiters and an anonymous vs signed-in identity survive.
    const HEX: &[u8] = b"0123456789abcdef";
    let mut target = String::from("fluxdown:download-diagnostics:v1");
    target.push_str(if account.is_some() { ":user" } else { ":local" });
    for field in [account.unwrap_or_default(), endpoint, model] {
        target.push(':');
        for byte in field.bytes() {
            target.push(HEX[(byte >> 4) as usize] as char);
            target.push(HEX[(byte & 15) as usize] as char);
        }
    }
    target
}

// Each view owns one immutable account, report id and summary. `valid` rechecks
// them against the live store. Never retain another copy of the key in a grant.
#[derive(Clone, PartialEq, Eq)]
struct Destination {
    endpoint: SharedString,
    model: SharedString,
}

#[derive(Clone, PartialEq, Eq)]
struct Operation {
    destination: Destination,
    revision: u64,
    key_marker: u64,
}

struct Approval {
    operation: Operation,
    issued: Instant,
}

impl Approval {
    fn consume(self, current: &Operation) -> Option<Destination> {
        (self.issued.elapsed() < Duration::from_secs(60) && self.operation == *current)
            .then_some(self.operation.destination)
    }
}

impl Destination {
    fn operation(
        &self,
        current: Self,
        composing: bool,
        revision: u64,
        key_marker: u64,
    ) -> Option<Operation> {
        (!composing && *self == current).then_some(Operation {
            destination: current,
            revision,
            key_marker,
        })
    }
}

struct Explanation {
    store: Entity<SettingsStore>,
    report_id: String,
    summary: String,
    account: Option<String>,
    translator: Translator,
    endpoint: Entity<InputState>,
    model: Entity<InputState>,
    secret: Entity<InputState>,
    committed: Destination,
    // View-local equality marker for IME cancellations that alter a selection
    // without emitting Change. Never persist or log this or the key.
    markers: RandomState,
    revision: u64,
    approval: Option<Approval>,
    job: Option<Task<()>>,
    key_job: Option<Task<()>>,
    result: String,
}

pub(crate) fn open(
    report_id: String,
    summary: String,
    store: Entity<SettingsStore>,
    translator: Translator,
    window: &mut Window,
    cx: &mut App,
) {
    let title = SharedString::from(translator.text("downloadDiagExplain").to_owned());
    let view = cx.new(|cx: &mut Context<Explanation>| {
        let endpoint = cx.new(|cx| InputState::new(window, cx));
        let model = cx.new(|cx| InputState::new(window, cx));
        let secret = cx.new(|cx| InputState::new(window, cx).masked(true));
        for field in [&endpoint, &model] {
            cx.subscribe_in(field, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.clear_key(window, cx);
                    this.committed = this.destination(cx);
                }
            })
            .detach();
        }
        cx.subscribe(&secret, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.invalidate(cx);
            }
        })
        .detach();
        cx.observe_in(&store, window, |this, _, window, cx| {
            if !this.valid(cx) {
                this.clear_key(window, cx);
            }
        })
        .detach();
        let account = store.read(cx).session().map(|s| s.user.id.clone());
        Explanation {
            store,
            report_id,
            summary,
            account,
            translator,
            endpoint,
            model,
            secret,
            committed: Destination {
                endpoint: SharedString::default(),
                model: SharedString::default(),
            },
            markers: RandomState::new(),
            revision: 0,
            approval: None,
            job: None,
            key_job: None,
            result: String::new(),
        }
    });
    window.open_dialog(cx, move |dialog, _, cx| {
        let view = view.clone();
        dialog
            .title(dialog_title(title.clone(), cx))
            .w(active_theme(cx).text_extent(560.))
            .content(move |content, _, _| content.min_h_0().child(view.clone()))
    });
}

impl Explanation {
    fn t(&self, key: &str) -> SharedString {
        self.translator.text(key).to_owned().into()
    }

    fn valid(&self, cx: &App) -> bool {
        let store = self.store.read(cx);
        store.download_diagnostics_current(&self.report_id, &self.summary)
            && store.session().map(|s| &s.user.id) == self.account.as_ref()
            && store.confirmed_direct_connection()
    }

    fn clear_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.secret
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.invalidate(cx);
    }

    fn invalidate(&mut self, cx: &mut Context<Self>) {
        self.revision = self.revision.wrapping_add(1);
        self.job = None;
        self.key_job = None;
        self.approval = None;
        self.result.clear();
        cx.notify();
    }

    fn destination(&self, cx: &App) -> Destination {
        Destination {
            endpoint: self.endpoint.read(cx).value(),
            model: self.model.read(cx).value(),
        }
    }

    fn operation(&self, cx: &App) -> Option<Operation> {
        let composing = [&self.endpoint, &self.model, &self.secret]
            .iter()
            .any(|input| input.read(cx).is_composing());
        self.committed.operation(
            self.destination(cx),
            composing,
            self.revision,
            self.markers
                .hash_one(self.secret.read(cx).value().as_bytes()),
        )
    }

    fn key_action(&mut self, action: KeyAction, window: &mut Window, cx: &mut Context<Self>) {
        if self.job.is_some() || self.key_job.is_some() || !self.valid(cx) {
            return;
        }
        self.invalidate(cx);
        let Some(operation) = self.operation(cx) else {
            return;
        };
        let Destination { endpoint, model } = &operation.destination;
        if endpoint.trim().is_empty() || model.trim().is_empty() {
            self.result = self.t("diagAiKeyScopeMissing").to_string();
            return;
        }
        let target = credential_target(self.account.as_deref(), endpoint, model);
        let task = match action {
            KeyAction::Save => {
                let key = self.secret.read(cx).value();
                if key.trim().is_empty() {
                    self.result = self.t("diagAiMissing").to_string();
                    return;
                }
                KeyTask::Save(cx.write_credentials(&target, KEY_USERNAME, key.as_bytes()))
            }
            KeyAction::Load => KeyTask::Load(cx.read_credentials(&target)),
            KeyAction::Delete => KeyTask::Delete(cx.delete_credentials(&target)),
        };
        self.key_job = Some(cx.spawn_in(window, async move |this, cx| {
            // Do not pass credential values, targets or OS error text to logs or UI.
            let (message, replacement) = match task {
                KeyTask::Save(task) => match task.await {
                    Ok(()) => ("diagAiKeySaved", None),
                    Err(_) => ("diagAiKeyFailed", None),
                },
                KeyTask::Load(task) => match task.await {
                    Ok(Some((username, bytes))) if username == KEY_USERNAME => {
                        match String::from_utf8(bytes) {
                            Ok(key) if !key.trim().is_empty() && !key.contains(['\r', '\n']) => {
                                ("diagAiKeyLoaded", Some(key))
                            }
                            _ => ("diagAiKeyFailed", None),
                        }
                    }
                    Ok(None) => ("diagAiKeyNotFound", None),
                    Ok(Some(_)) | Err(_) => ("diagAiKeyFailed", None),
                },
                KeyTask::Delete(task) => match task.await {
                    Ok(()) => ("diagAiKeyDeleted", Some(String::new())),
                    Err(_) => ("diagAiKeyFailed", None),
                },
            };
            let Ok(()) = this.update_in(cx, |this, window, cx| {
                if this.revision != operation.revision {
                    return;
                }
                this.key_job = None;
                if this.valid(cx) && this.operation(cx).as_ref() == Some(&operation) {
                    if let Some(value) = replacement {
                        this.invalidate(cx);
                        this.secret
                            .update(cx, |input, cx| input.set_value(value, window, cx));
                    }
                    this.result = this.t(message).to_string();
                }
                cx.notify();
            }) else {
                return;
            };
        }));
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.job.is_some() || self.key_job.is_some() || !self.valid(cx) {
            return;
        }
        let Some(operation) = self.operation(cx) else {
            self.invalidate(cx);
            return;
        };
        let Destination { endpoint, model } = &operation.destination;
        if endpoint.trim().is_empty()
            || model.trim().is_empty()
            || self.secret.read(cx).value().is_empty()
        {
            self.result = self.t("diagAiMissing").to_string();
        } else if let Some(approved) = self.approval.take().and_then(|a| a.consume(&operation)) {
            let key = self.secret.read(cx).value().as_bytes().to_vec();
            let future = self.store.read(cx).port.explain_download(
                approved.endpoint.to_string(),
                approved.model.to_string(),
                self.summary.clone(),
                key,
            );
            self.result.clear();
            self.job = Some(cx.spawn(async move |this, cx| {
                let answer = match future {
                    Some(future) => future.await.ok(),
                    None => None,
                };
                let Ok(()) = this.update(cx, |this, cx| {
                    if this.revision != operation.revision {
                        return;
                    }
                    this.job = None;
                    if this.valid(cx) && this.operation(cx).as_ref() == Some(&operation) {
                        this.result = answer.unwrap_or_else(|| this.t("diagAiFailed").to_string());
                    }
                    cx.notify();
                }) else {
                    return;
                };
            }));
        } else {
            self.approval = Some(Approval {
                operation: operation.clone(),
                issued: Instant::now(),
            });
            self.result = format!(
                "{}\n{}\n{}\n{}",
                self.t("diagAiConfirm"),
                endpoint,
                model,
                self.summary
            );
        }
        cx.notify();
    }
}

impl Render for Explanation {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = form(cx).child(self.t("diagAiHint"));
        for (label, input) in [
            ("diagAiEndpoint", &self.endpoint),
            ("diagAiModel", &self.model),
            ("diagAiKey", &self.secret),
        ] {
            body = body.child(form_field(
                self.t(label),
                Input::new(input).control(cx).w_full(),
                None,
                cx,
            ));
        }
        if !self.valid(cx) {
            body = body.child(self.t("diagAiInvalid"));
        } else if self.job.is_some() {
            body = body.child(self.t("diagAiRunning"));
        } else if self.key_job.is_some() {
            body = body.child(self.t("diagAiKeyWorking"));
        } else {
            let mut actions = h_flex().flex_wrap().gap_2();
            for (label, action) in [
                ("diagAiKeySave", KeyAction::Save),
                ("diagAiKeyLoad", KeyAction::Load),
                ("diagAiKeyDelete", KeyAction::Delete),
            ] {
                actions = actions.child(
                    button(label, self.t(label), ButtonVariant::Secondary, cx).on_click(
                        cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.key_action(action, window, cx);
                        }),
                    ),
                );
            }
            body = body.child(actions);
            let label = self.t(if self.approval.is_some() {
                "diagAiSend"
            } else {
                "diagAiPreview"
            });
            body = body
                .child(div().min_w_0().child(self.result.clone()))
                .child(
                    h_flex().child(
                        button("diag-ai-submit", label, ButtonVariant::Primary, cx)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.submit(cx))),
                    ),
                );
        }
        dialog_scroll_body("diagnostic-explanation", Some(px(460.)), body, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::{Approval, Destination, Duration, Instant, credential_target};

    #[test]
    fn preview_and_credential_operations_require_the_committed_destination_and_revision() {
        let a = Destination {
            endpoint: "https://a.example/api".into(),
            model: "m".into(),
        };
        let b = Destination {
            endpoint: "https://b.example/api".into(),
            model: "m".into(),
        };
        use std::hash::{BuildHasher as _, RandomState};
        let markers = RandomState::new();
        let key = markers.hash_one(b"before-selection-after".as_slice());
        assert!(a.operation(b.clone(), true, 1, key).is_none());
        assert!(a.operation(b.clone(), false, 1, key).is_none());
        assert!(a.operation(a.clone(), true, 1, key).is_none());
        let original = a.operation(a.clone(), false, 1, key).expect("committed");
        let grant = || Approval {
            operation: original.clone(),
            issued: Instant::now(),
        };
        let cancelled = a
            .operation(
                a.clone(),
                false,
                1,
                markers.hash_one(b"before--after".as_slice()),
            )
            .expect("composition ended without Change");
        assert!(grant().consume(&cancelled).is_none());
        let changed = b
            .operation(b.clone(), false, 1, key)
            .expect("other destination");
        assert!(grant().consume(&changed).is_none());
        let reloaded = a.operation(a.clone(), false, 3, key).expect("back to A");
        assert!(grant().consume(&reloaded).is_none());
        let mut expired = grant();
        expired.issued -= Duration::from_secs(60);
        assert!(expired.consume(&original).is_none());
        assert!(grant().consume(&original).as_ref() == Some(&a));
    }

    #[test]
    fn credential_scopes_remain_distinct_on_case_insensitive_stores() {
        let endpoint = "https://example.org/v1/A";
        let base = credential_target(Some("local"), endpoint, "模型:1");
        for other in [
            credential_target(None, endpoint, "模型:1"),
            credential_target(Some("Local"), endpoint, "模型:1"),
            credential_target(Some("local"), "https://example.org/v1/a", "模型:1"),
            credential_target(Some("local"), "https://example.org/v1/A:模型", "1"),
            credential_target(Some("local"), endpoint, "模型:2"),
        ] {
            assert!(!base.eq_ignore_ascii_case(&other));
        }
    }
}
