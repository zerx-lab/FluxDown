//! Only explicit desktop actions can mint or revoke a directory capability.

use fluxdown_protocol::method;
use gpui::{App, Context, SharedString, Window};
use serde_json::{Value, json};

use super::{Directory, Editor, RssPort, TemporaryLogin, rpc_error, source::Folder};

#[derive(PartialEq, Eq)]
struct FolderPaths {
    path: SharedString,
    output: SharedString,
}

impl FolderPaths {
    fn read(editor: &Editor, cx: &App) -> Self {
        Self {
            path: editor.url.read(cx).value(),
            output: editor.save_dir.read(cx).value(),
        }
    }

    fn params(&self) -> Option<Value> {
        if self.output.trim().is_empty() || self.output == self.path {
            return None;
        }
        Some(json!({"path": &*self.path, "saveDir": &*self.output}))
    }
}

// A lost save reply can arrive as an error after promotion. Never send the
// explicit revoke's `id`, even to older hosts that ignore `temporaryId`.
fn discard_params(id: &str) -> Value {
    json!({"temporaryId": id})
}

async fn discard_folder(port: &dyn RssPort, id: &str) {
    if port
        .call(method::AGENT_SUBSCRIPTION_REVOKE, discard_params(id))
        .await
        .is_err()
    {
        eprintln!("[subscriptions] failed to release temporary folder grant");
    }
}

pub(super) struct SaveAccess {
    folder: Option<String>,
    login: Option<TemporaryLogin>,
}

impl SaveAccess {
    pub(super) fn take(directory: &mut Directory, login: &mut Option<TemporaryLogin>) -> Self {
        Self {
            folder: directory.temporary.take(),
            login: login.take(),
        }
    }

    pub(super) fn restore(
        &mut self,
        directory: &mut Directory,
        login: &mut Option<TemporaryLogin>,
    ) {
        directory.temporary = self.folder.take();
        *login = self.login.take();
    }

    pub(super) async fn discard(self, port: &dyn RssPort) {
        if let Some(id) = self.folder {
            discard_folder(port, &id).await;
        }
        if let Some(login) = self.login {
            login.discard(port).await;
        }
    }
}

impl Editor {
    pub(super) fn load_folders(&mut self, cx: &mut Context<Self>) {
        if self.directory.loading
            || self.directory.temporary.is_some()
            || self.saving
            || self.validating
        {
            return;
        }
        self.directory.loading = true;
        self.error = None;
        cx.notify();
        let future = self
            .port
            .call(method::AGENT_SUBSCRIPTION_FOLDERS, json!({}));
        cx.spawn(async move |this, cx| {
            let result = future.await;
            let Ok(()) = this.update(cx, |this, cx| {
                this.directory.loading = false;
                this.directory.folders.clear();
                match result {
                    Ok(value) => {
                        if let Some(folders) = value.get("folders").and_then(Value::as_array) {
                            this.directory.folders =
                                folders.iter().filter_map(Folder::parse).collect();
                        }
                        if this.directory.folders.is_empty()
                            || (this.directory.selected.is_some()
                                && this.directory.folder().is_none())
                        {
                            this.fail("rssFolderUnavailable", cx);
                        }
                    }
                    Err(error) => this.error = Some(rpc_error(this.translator.read(cx), &error)),
                }
                cx.notify();
            }) else {
                return;
            };
        })
        .detach();
    }

    pub(super) fn select_folder(
        &mut self,
        id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.saving || self.validating || self.directory.loading || self.directory.selected == id
        {
            return;
        }
        self.discard_temporary(cx);
        self.directory.selected = id;
        self.preview.selection = None;
        self.clear_source_credentials(window, cx);
        self.directory.allow_bt = false;
        self.directory.recursive = false;
        self.directory.watch = true;
        self.include_existing = false;
        self.invalidate();
        self.reset_auth(window, cx);
        if !self.url.read(cx).value().is_empty() {
            self.url
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        cx.notify();
    }

    pub(super) fn authorize(&mut self, cx: &mut Context<Self>) {
        if self.saving
            || self.validating
            || self.directory.loading
            || self.directory.selected.is_some()
            || !self.kind(cx).local()
        {
            return;
        }
        let paths = FolderPaths::read(self, cx);
        let Some(params) = paths.params() else {
            self.fail("rssDesktopOutputRequired", cx);
            return;
        };
        self.validating = true;
        self.error = None;
        cx.notify();
        let port = self.port.clone();
        let future = port.call(method::AGENT_SUBSCRIPTION_AUTHORIZE, params);
        let revision = self.revision;
        cx.spawn(async move |this, cx| {
            let result = future.await;
            let mut unclaimed = result.as_ref().ok().and_then(Folder::parse);
            let accepted = this
                .update(cx, |this, cx| {
                    this.validating = false;
                    cx.notify();
                    if revision != this.revision || paths != FolderPaths::read(this, cx) {
                        return false;
                    }
                    if let Err(error) = result {
                        this.error = Some(rpc_error(this.translator.read(cx), &error));
                        return false;
                    }
                    let Some(grant) = unclaimed.take() else {
                        this.fail("localServiceActionFailed", cx);
                        return false;
                    };
                    this.invalidate();
                    this.directory.selected = Some(grant.id.clone());
                    this.directory.temporary = Some(grant.id.clone());
                    this.directory.folders.push(grant);
                    true
                })
                .unwrap_or(false);
            // Dialog dismissal or edited paths while authorization was in flight.
            if !accepted && let Some(grant) = unclaimed {
                discard_folder(&*port, &grant.id).await;
            }
        })
        .detach();
    }

    pub(super) fn cancel(&mut self, cx: &mut App) -> bool {
        if self.saving {
            return false;
        }
        // Dialog exit animations can keep the view alive after dismiss. Reject late replies now.
        self.invalidate();
        self.discard_temporary(cx);
        true
    }

    pub(super) fn discard_temporary(&mut self, cx: &mut App) {
        self.discard_login(cx);
        let Some(id) = self.directory.take_temporary() else {
            return;
        };
        let port = self.port.clone();
        cx.spawn(async move |_| discard_folder(&*port, &id).await)
            .detach();
    }

    pub(super) fn revoke(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.directory.selected.clone() else {
            return;
        };
        if self.saving || self.validating || self.directory.loading {
            return;
        }
        if !self.directory.confirming_revoke {
            self.directory.confirming_revoke = true;
            cx.notify();
            return;
        }
        self.saving = true;
        cx.notify();
        let future = self
            .port
            .call(method::AGENT_SUBSCRIPTION_REVOKE, json!({"id":id}));
        cx.spawn_in(window, async move |this, cx| {
            let result = future.await;
            let Ok(()) = this.update_in(cx, |this, window, cx| {
                this.saving = false;
                match result {
                    Ok(_) => {
                        this.directory.temporary = None;
                        this.directory.folders.retain(|f| f.id != id);
                        this.select_folder(None, window, cx);
                        this.directory.revoked = true;
                    }
                    Err(error) => this.error = Some(rpc_error(this.translator.read(cx), &error)),
                }
                cx.notify();
            }) else {
                return;
            };
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authorization_and_late_reply_checks_preserve_path_whitespace() {
        let mut paths = FolderPaths {
            path: "/data/inbox ".into(),
            output: "/data/inbox  ".into(),
        };
        let params = paths.params().expect("distinct directories");
        assert_eq!(params["path"], "/data/inbox ");
        assert_eq!(params["saveDir"], "/data/inbox  ");
        let changed = FolderPaths {
            path: paths.path.clone(),
            output: "/data/inbox".into(),
        };
        assert!(paths != changed);
        paths.output = paths.path.clone();
        assert!(paths.params().is_none());
    }

    #[test]
    fn window_release_during_save_cannot_revoke_the_pending_grant() {
        let mut directory = Directory::new(None);
        directory.selected = Some("draft".into());
        directory.temporary = directory.selected.clone();
        directory.folders.push(Folder {
            id: "draft".into(),
            path: "/in".into(),
            output: "/out".into(),
        });
        let mut login = None;
        let mut save = SaveAccess::take(&mut directory, &mut login);
        assert_eq!(directory.take_temporary(), None);
        assert_eq!(directory.folder().map(|f| f.output.as_str()), Some("/out"));

        // A failed save returns ownership for retry or cancellation.
        save.restore(&mut directory, &mut login);
        let retry = SaveAccess::take(&mut directory, &mut login);
        assert_eq!(directory.take_temporary(), None);
        drop(directory);
        let id = retry
            .folder
            .expect("save still owns the grant after teardown");
        assert_eq!(id, "draft");
        let cleanup = discard_params(&id);
        assert_eq!(cleanup["temporaryId"], "draft");
        assert!(cleanup.get("id").is_none());
    }
}
