//! A saved credential belongs to the source. Only a newly issued reference belongs to this dialog.

use fluxdown_protocol::{RpcErrorData, method};
use gpui::{App, Context, Window};
use serde_json::{Value, json};

use super::{Auth, Editor, Kind, RssPort, Tab, rpc_error};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Intent {
    Save,
    Test,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Store,
    Probe,
    Confirm,
}

impl Intent {
    fn prepare(self, kind: Kind, auth: Auth) -> Option<Action> {
        if auth == Auth::Account {
            Some(Action::Store)
        } else if self == Self::Test && kind == Kind::Sftp {
            Some(Action::Probe)
        } else {
            None
        }
    }
}

pub(super) struct TemporaryLogin {
    url: String,
    reference: String,
    confirmed: bool,
}

impl TemporaryLogin {
    pub(super) async fn discard(self, port: &dyn RssPort) {
        let result = port
            .call(
                method::AGENT_SUBSCRIPTION_CREDENTIAL,
                json!({
                    "action": "discard", "url": self.url, "credentialRef": self.reference,
                }),
            )
            .await;
        if result.is_err() {
            eprintln!("[subscriptions] failed to release provisional login");
        }
    }
}

pub(super) struct Challenge {
    pub(super) id: String,
    revision: u64,
    pub(super) host: String,
    pub(super) port: u16,
    pub(super) algorithm: String,
    pub(super) fingerprint: String,
    pub(super) previous: Option<String>,
}

impl Challenge {
    fn parse(value: &Value, revision: u64) -> Option<Self> {
        let text = |key| {
            value
                .get(key)?
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let previous = match value.get("previousFingerprint") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.is_empty() => None,
            Some(_) => Some(text("previousFingerprint")?),
        };
        Some(Self {
            id: text("id")?,
            revision,
            host: text("host")?,
            port: u16::try_from(value.get("port")?.as_u64()?)
                .ok()
                .filter(|p| *p != 0)?,
            algorithm: text("algorithm")?,
            fingerprint: text("fingerprint")?,
            previous,
        })
    }

    fn confirm(&self, revision: u64, url: &str, reference: &str) -> Option<Value> {
        (self.revision == revision).then(|| {
            json!({
                "action": "confirm", "url": url, "credentialRef": reference,
                "revision": revision.to_string(), "challengeId": self.id,
            })
        })
    }
}

impl Editor {
    pub(super) fn pending_key(&self) -> bool {
        self.challenge.is_some()
            || self.directory.auth != Auth::Stored
            || self.login.as_ref().map_or_else(
                || {
                    self.existing.as_ref().is_some_and(|source| {
                        matches!(
                            source.last_error.as_str(),
                            "sftpHostKeyRequired" | "sftpHostKeyChanged"
                        )
                    })
                },
                |login| !login.confirmed,
            )
    }

    pub(super) fn reset_auth(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.discard_login(cx);
        self.directory.auth = if self.kind(cx) == Kind::Sftp {
            Auth::Account
        } else {
            Auth::Anonymous
        };
        self.directory.credential = None;
        self.clear_login(window, cx);
    }

    pub(super) fn clear_login(&self, window: &mut Window, cx: &mut Context<Self>) {
        for field in [&self.username, &self.password] {
            if !field.read(cx).value().is_empty() {
                field.update(cx, |input, cx| input.set_value("", window, cx));
            }
        }
    }

    pub(super) fn discard_login(&mut self, cx: &mut App) {
        if let Some(login) = self.login.take() {
            let port = self.port.clone();
            cx.spawn(async move |_| login.discard(&*port).await)
                .detach();
        }
    }

    // true means this continuation was consumed (either asynchronous or rejected locally).
    pub(super) fn prepare_remote(
        &mut self,
        intent: Intent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let kind = self.kind(cx);
        if kind == Kind::Sftp && self.directory.auth == Auth::Anonymous
            || self.directory.auth == Auth::Stored && self.directory.credential.is_none()
        {
            self.tab = Tab::Basic;
            self.fail("rssRemoteAccountRequired", cx);
            return true;
        }
        let Some(action) = intent.prepare(kind, self.directory.auth) else {
            return false;
        };
        let url = Self::value(&self.url, cx);
        let params = if action == Action::Store {
            let username = Self::value(&self.username, cx);
            let password = self.password.read(cx).value();
            if username.is_empty() || password.is_empty() {
                self.tab = Tab::Basic;
                self.fail("rssFtpCredentialsRequired", cx);
                return true;
            }
            let mut params = json!({"url": url, "username": username, "password": &*password});
            if let Some(source) = &self.existing {
                params["sourceId"] = json!(source.source_id);
            }
            params
        } else {
            json!({"action": "probe", "url": url, "credentialRef": self.directory.credential,
                   "revision": self.revision.to_string()})
        };
        self.credential_call(action, intent, params, window, cx);
        true
    }

    pub(super) fn confirm_key(
        &mut self,
        displayed_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.saving
            || self.validating
            || self.kind(cx) != Kind::Sftp
            || self
                .challenge
                .as_ref()
                .is_none_or(|challenge| challenge.id != displayed_id)
        {
            return;
        }
        let Some(challenge) = self.challenge.take() else {
            return;
        };
        let Some(params) = self.directory.credential.as_deref().and_then(|reference| {
            challenge.confirm(self.revision, &Self::value(&self.url, cx), reference)
        }) else {
            self.fail(super::remote_error_key("remoteChallengeExpired"), cx);
            return;
        };
        self.credential_call(Action::Confirm, Intent::Test, params, window, cx);
    }

    fn credential_call(
        &mut self,
        action: Action,
        intent: Intent,
        params: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let revision = self.revision;
        let url = Self::value(&self.url, cx);
        let old = self.directory.credential.clone();
        let port = self.port.clone();
        let future = port.call(method::AGENT_SUBSCRIPTION_CREDENTIAL, params);
        self.validating = true;
        self.error = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = future.await;
            let reference = result
                .as_ref()
                .ok()
                .and_then(|value| value.get("credentialRef"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            // A probe only reads an existing login. Never release a saved reference, even on a late response.
            let mut issued = reference
                .filter(|r| {
                    cfg!(target_os = "macos")
                        && action != Action::Probe
                        && Some(*r) != old.as_deref()
                })
                .map(|r| TemporaryLogin {
                    url: url.clone(),
                    reference: r.to_owned(),
                    confirmed: action == Action::Confirm,
                });
            let accepted = this
                .update_in(cx, |this, window, cx| {
                    this.validating = false;
                    cx.notify();
                    if this.revision != revision
                        || this.directory.credential != old
                        || Self::value(&this.url, cx) != url
                    {
                        return false;
                    }
                    let value = match &result {
                        Ok(value) => value,
                        Err(error) => {
                            this.request_failed(error, intent, window, cx);
                            return false;
                        }
                    };
                    let Some(reference) = reference else {
                        this.fail("localServiceActionFailed", cx);
                        return false;
                    };
                    if action == Action::Probe {
                        if Some(reference) != old.as_deref() {
                            this.fail("rssRemoteTestFailed", cx);
                            return false;
                        }
                        if let Some(value) = value.get("challenge").filter(|v| !v.is_null()) {
                            this.challenge = Challenge::parse(value, revision);
                            if this.challenge.is_none() {
                                this.fail("rssRemoteTestFailed", cx);
                            }
                            return true;
                        }
                    } else {
                        if action == Action::Confirm && issued.is_none() {
                            this.fail("rssRemoteTestFailed", cx);
                            return false;
                        }
                        this.discard_login(cx);
                        this.login = issued.take();
                        this.directory.credential = Some(reference.to_owned());
                        this.directory.auth = Auth::Stored;
                        if action == Action::Store {
                            this.clear_login(window, cx);
                        }
                    }
                    match intent {
                        Intent::Save => this.save(window, cx),
                        Intent::Test if action == Action::Store => this.validate(window, cx),
                        Intent::Test => this.fetch_preview(false, window, cx),
                    }
                    true
                })
                .unwrap_or(false);
            if !accepted && let Some(login) = issued {
                login.discard(&*port).await;
            }
        })
        .detach();
    }

    pub(super) fn request_failed(
        &mut self,
        error: &RpcErrorData,
        intent: Intent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.kind(cx).optional_test() {
            if let Some(code) = error
                .field
                .as_deref()
                .and_then(|s| s.strip_prefix("subscription."))
            {
                self.remote_failed(code, intent, window, cx);
                return;
            }
            self.fail(
                if intent == Intent::Test {
                    "rssRemoteTestFailed"
                } else {
                    "rssRemoteSaveFailed"
                },
                cx,
            );
            return;
        }
        self.error = Some(rpc_error(self.translator.read(cx), error));
    }

    pub(super) fn remote_failed(
        &mut self,
        code: &str,
        intent: Intent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if code == "remoteExpired" {
            self.reset_auth(window, cx);
            self.directory.auth = Auth::Account;
            self.invalidate();
            self.tab = Tab::Basic;
        }
        // 匿名访问被拒：直接换成账号输入框，而不是让用户检查没填过的用户名。
        if code == "remoteAuth" && self.directory.auth == Auth::Anonymous {
            self.directory.auth = Auth::Account;
            self.invalidate();
            self.tab = Tab::Basic;
            self.fail("rssRemoteLoginRequired", cx);
            return;
        }
        let detail = self.t(super::remote_error_key(code), cx);
        self.error = Some(if intent == Intent::Test && code != "remoteExpired" {
            format!("{} {detail}", self.t("rssRemoteTestFailed", cx))
        } else {
            detail.to_string()
        });
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_never_probes_even_after_preparing_sftp_credentials() {
        for kind in [
            Kind::Ftp,
            Kind::Dav,
            Kind::Davs,
            Kind::Sftp,
            Kind::Ftps,
            Kind::FtpsImplicit,
        ] {
            for intent in [Intent::Test, Intent::Save] {
                assert_eq!(intent.prepare(kind, Auth::Account), Some(Action::Store));
            }
            assert_eq!(Intent::Save.prepare(kind, Auth::Stored), None);
            if kind == Kind::Sftp {
                assert_eq!(
                    Intent::Test.prepare(kind, Auth::Stored),
                    Some(Action::Probe)
                );
            } else {
                assert_eq!(Intent::Test.prepare(kind, Auth::Stored), None);
                assert_eq!(Intent::Save.prepare(kind, Auth::Anonymous), None);
            }
        }
    }

    #[test]
    fn changed_key_displays_both_fingerprints_but_only_confirms_the_original_revision() {
        let mut reply = json!({
            "id": "challenge", "host": "2001:db8::1", "port": 2222, "algorithm": "ssh-ed25519",
            "fingerprint": "SHA256:new", "previousFingerprint": "SHA256:previous",
        });
        let challenge = Challenge::parse(&reply, 42).expect("valid challenge");
        assert_eq!(challenge.previous.as_deref(), Some("SHA256:previous"));
        assert_eq!(challenge.fingerprint, "SHA256:new");
        let root = "sftp://[2001:db8::1]:2222/共享/";
        assert!(challenge.confirm(43, root, "draft").is_none());
        assert_eq!(
            challenge.confirm(42, root, "draft"),
            Some(json!({
                "action": "confirm", "url": root, "challengeId": "challenge",
                "credentialRef": "draft", "revision": "42",
            }))
        );
        reply["previousFingerprint"] = Value::Null;
        assert!(Challenge::parse(&reply, 42).is_some_and(|challenge| challenge.previous.is_none()));
        reply["port"] = json!(65536);
        assert!(Challenge::parse(&reply, 42).is_none());
        reply["port"] = json!(22);
        reply["fingerprint"] = Value::Null;
        assert!(Challenge::parse(&reply, 42).is_none());
    }
}
