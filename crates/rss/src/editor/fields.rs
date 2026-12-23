//! Source-specific fields for the shared subscription form.

use fluxdown_ui_components::{
    BusyExt as _, ControlExt as _, FluxIcon, field_hint, form, form_field, form_row,
    input_with_action, option_group, tooltip_view,
};
use fluxdown_ui_theme::active_theme;
use gpui::{
    App, ClickEvent, Context, Div, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _,
};
use gpui_component::{
    Disableable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::Input,
    radio::Radio,
    v_flex,
};
use serde_json::{Value, json};

use super::{Auth, BUILTIN_PROVIDER_ID, Editor, Kind, ValidatedFeed, parse_size};

fn path(id: &'static str, value: &str) -> impl gpui::IntoElement + use<> {
    let full = SharedString::from(value.to_owned());
    div()
        .id(id)
        .w_full()
        .min_w_0()
        .truncate()
        .text_ellipsis_middle()
        .child(full.clone())
        .tooltip(move |window, cx| tooltip_view(full.clone(), window, cx))
}

impl Editor {
    fn preview_button(&self, filter: bool, cx: &mut Context<Self>) -> Button {
        let kind = self.kind(cx);
        let disabled = self.validating
            || self.saving
            || self.directory.loading
            || self.preview.needs_choice()
            || kind == Kind::Invalid
            || (kind.local() && self.directory.folder().is_none());
        Button::new("rss-editor-validate")
            .outline()
            .label(self.t(
                if filter {
                    "rssDesktopFilterPreview"
                } else if kind.optional_test() {
                    "rssRemoteTest"
                } else {
                    "rssSourcePreview"
                },
                cx,
            ))
            .control(cx)
            .busy(self.validating)
            .disabled(disabled)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.validate(window, cx)))
    }

    pub(super) fn output_field(&self, cx: &mut Context<Self>) -> Div {
        form_field(
            self.t("rssSaveDirLabel", cx),
            input_with_action(
                Input::new(&self.save_dir)
                    .control(cx)
                    .w_full()
                    .disabled(self.validating || self.saving),
                Button::new("rss-editor-pick-dir")
                    .outline()
                    .icon(FluxIcon::FolderOpen)
                    .label(self.t("browse", cx))
                    .control(cx)
                    .disabled(self.picking_dir || self.validating || self.saving)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.pick_dir(false, window, cx)
                    })),
                cx,
            ),
            Some(self.t(
                if self.kind(cx).local() {
                    "rssDesktopOutputRequired"
                } else {
                    "rssSaveDirHint"
                },
                cx,
            )),
            cx,
        )
    }

    pub(super) fn source_fields(&self, kind: Kind, cx: &mut Context<Self>) -> Div {
        let mut body = form(cx);
        if self.directory.revoked {
            body = body.child(self.hint("rssDesktopRevoked", cx));
        }
        let builtin = self.provider_id == BUILTIN_PROVIDER_ID;
        let bound = self.directory.selected.is_some();
        let busy = self.saving || self.validating || self.directory.loading;
        if !bound {
            if let Some(provider) = self.render_provider_field(cx) {
                body = body.child(provider);
            }
            let address = self.url.read(cx).value();
            let hint = if !builtin && address.trim().is_empty() {
                "rssProviderPluginHint"
            } else if kind != Kind::Invalid {
                kind.label()
            } else if cfg!(target_os = "macos") {
                if address.trim().split_once(':').is_some_and(|(scheme, _)| {
                    ["ftp", "ftps", "sftp", "dav", "davs"]
                        .iter()
                        .any(|s| scheme.eq_ignore_ascii_case(s))
                }) {
                    "rssRemoteUrlInvalid"
                } else {
                    "rssRemoteSourceHint"
                }
            } else if address.trim().is_empty() {
                "rssUrlHint"
            } else {
                "webChangeUrlErrInvalidUrl"
            };
            let input = Input::new(&self.url).control(cx).w_full().disabled(busy);
            let action = if cfg!(target_os = "macos")
                && builtin
                && (kind.local() || kind == Kind::Invalid)
            {
                Button::new("rss-pick-input")
                    .outline()
                    .icon(FluxIcon::FolderOpen)
                    .control(cx)
                    .label(self.t("browse", cx))
                    .disabled(busy || self.picking_dir)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.pick_dir(true, window, cx)
                    }))
            } else {
                self.preview_button(false, cx)
            };
            body = body.child(form_field(
                self.t(
                    if !builtin {
                        "rssProviderUrlLabel"
                    } else if cfg!(target_os = "macos") {
                        "rssSourceAddress"
                    } else {
                        "rssUrlLabel"
                    },
                    cx,
                ),
                input_with_action(input, action, cx),
                Some(self.t(hint, cx)),
                cx,
            ));
        }
        if cfg!(target_os = "macos")
            && let Some(selection) = &self.preview.selection
        {
            body = body.child(self.hint("rss_feedChoose", cx));
            for (index, candidate) in selection.candidates.iter().enumerate() {
                let url = SharedString::from(candidate.url.clone());
                let label = if candidate.title.is_empty() {
                    url.clone()
                } else {
                    SharedString::from(format!("{} · {}", candidate.title, url))
                };
                body = body.child(
                    Radio::new(("rss-feed-choice", index))
                        .w_full()
                        .min_w_0()
                        .checked(selection.selected == Some(index))
                        .disabled(busy)
                        .accessibility_label(label.clone())
                        .tooltip(label)
                        .when(!candidate.title.is_empty(), |radio| {
                            radio.child(div().truncate().child(candidate.title.clone()))
                        })
                        .child(field_hint(url, cx).truncate().text_ellipsis_middle())
                        .on_click(cx.listener(move |this, _: &bool, window, cx| {
                            this.choose_feed(index, window, cx);
                        })),
                );
            }
        }
        if !builtin {
            return body.child(form_field(
                self.t("rssProviderConfigLabel", cx),
                Input::new(&self.provider_config).control(cx).w_full(),
                Some(self.t("rssProviderConfigHint", cx)),
                cx,
            ));
        }
        if cfg!(target_os = "macos") && !bound && (kind == Kind::Invalid || kind.local()) {
            body = body.child(self.folder_choices(cx));
        }
        if kind.directory() {
            body = body.child(self.hint("rssSourceLocalOnly", cx));
        }
        if kind.local() {
            if !bound {
                return body
                    .child(self.output_field(cx))
                    .child(self.hint("rssFolderReadOnly", cx))
                    .child(
                        Button::new("rss-authorize")
                            .primary()
                            .control(cx)
                            .label(self.t("rssDesktopAuthorize", cx))
                            .busy(self.validating)
                            .disabled(
                                busy || self.picking_dir
                                    || Self::value(&self.save_dir, cx).is_empty(),
                            )
                            .on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| this.authorize(cx)),
                            ),
                    );
            }
            body = body.child(self.bound_folder(cx));
            if self.directory.folder().is_none() {
                return body;
            }
        } else if kind.remote() {
            body = body.child(self.remote_fields(kind, cx));
            if kind.optional_test() {
                body = body.child(self.hint("rssRemoteTestHint", cx));
                if kind == Kind::Sftp && self.preview.validated.is_none() && self.pending_key() {
                    body = body.child(self.hint("rssSftpPendingHint", cx));
                }
                if let Some(challenge) = &self.challenge {
                    body = body.child(self.host_key(challenge, cx));
                }
            }
        }
        if kind.directory() {
            body = body.child(self.detection(kind, cx));
        }
        body
    }

    fn folder_choices(&self, cx: &mut Context<Self>) -> Div {
        let mut row = h_flex()
            .gap(active_theme(cx).tokens().spacing.sm)
            .min_w_0()
            .w_full();
        let label = self.t("rssFolderAuthorized", cx);
        let empty = self.directory.folders.is_empty();
        if !empty {
            let choices = self
                .directory
                .folders
                .iter()
                .map(|f| {
                    (
                        f.id.clone(),
                        SharedString::from(format!("{} → {}", f.path, f.output)),
                    )
                })
                .collect();
            row = row.child(div().min_w_0().flex_1().child(self.menu(
                "rss-folders",
                label.clone(),
                choices,
                |this, id, window, cx| this.select_folder(Some(id), window, cx),
                cx,
            )));
        }
        row.child(
            Button::new("rss-list-folders")
                .outline()
                .control(cx)
                .label(if empty {
                    label
                } else {
                    self.t("rssFoldersRefresh", cx)
                })
                .busy(self.directory.loading)
                .disabled(self.directory.loading || self.saving || self.validating)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.load_folders(cx))),
        )
    }

    fn bound_folder(&self, cx: &mut Context<Self>) -> Div {
        let busy = self.validating || self.saving || self.directory.loading;
        let mut body = form(cx);
        let mut actions = h_flex()
            .flex_wrap()
            .gap(active_theme(cx).tokens().spacing.sm);
        if let Some(folder) = self.directory.folder() {
            body = body
                .child(form_field(
                    self.t("rssFolderAuthorized", cx),
                    path("rss-folder-input", &folder.path),
                    Some(self.t("rssFolderReadOnly", cx)),
                    cx,
                ))
                .child(form_field(
                    self.t("rssSaveDirLabel", cx),
                    path("rss-folder-output", &folder.output),
                    Some(self.t("rssFolderBoundOutput", cx)),
                    cx,
                ));
            actions = actions.child(self.preview_button(false, cx));
        } else {
            actions = actions.child(
                Button::new("rss-reload-folders")
                    .outline()
                    .control(cx)
                    .label(self.t("rssEmptyRetry", cx))
                    .busy(self.directory.loading)
                    .disabled(busy)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.load_folders(cx))),
            );
        }
        actions = actions.child(
            Button::new("rss-change-folder")
                .outline()
                .control(cx)
                .label(self.t("rssChangeAddress", cx))
                .disabled(busy)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.select_folder(None, window, cx)
                })),
        );
        if self.directory.temporary.is_none() {
            actions = actions.child(
                Button::new("rss-revoke-folder")
                    .outline()
                    .control(cx)
                    .label(self.t(
                        if self.directory.confirming_revoke {
                            "rssDesktopConfirmRevoke"
                        } else {
                            "rssDesktopRevoke"
                        },
                        cx,
                    ))
                    .disabled(busy)
                    .on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| this.revoke(window, cx)),
                    ),
            );
        }
        body.child(actions)
            .when(self.directory.confirming_revoke, |body| {
                body.child(self.hint("rssDesktopRevokeHint", cx)).child(
                    Button::new("rss-cancel-revoke")
                        .outline()
                        .control(cx)
                        .label(self.t("cancel", cx))
                        .disabled(busy)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.directory.confirming_revoke = false;
                            cx.notify();
                        })),
                )
            })
    }

    fn host_key(&self, challenge: &super::Challenge, cx: &mut Context<Self>) -> Div {
        let mut body = form(cx).child(self.hint(
            if challenge.previous.is_some() {
                "rssSftpChangedKey"
            } else {
                "rssSftpFirstKey"
            },
            cx,
        ));
        for (key, value) in [
            ("rssSftpHost", challenge.host.as_str()),
            ("rssSftpPort", &challenge.port.to_string()),
            ("rssSftpAlgorithm", challenge.algorithm.as_str()),
        ] {
            body = body.child(form_field(self.t(key, cx), path(key, value), None, cx));
        }
        for (key, value) in [
            ("rssSftpPreviousFingerprint", challenge.previous.as_ref()),
            ("rssSftpFingerprint", Some(&challenge.fingerprint)),
        ] {
            let Some(value) = value else { continue };
            let copy = value.clone();
            body = body.child(form_field(
                self.t(key, cx),
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(SharedString::from(value.clone()))
                    .child(
                        Button::new(key)
                            .outline()
                            .control(cx)
                            .icon(FluxIcon::Copy)
                            .label(self.t("rssSftpCopy", cx))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    copy.clone(),
                                ));
                            }),
                    ),
                None,
                cx,
            ));
        }
        let displayed_id = challenge.id.clone();
        body.child(
            Button::new("rss-confirm-host-key")
                .outline()
                .control(cx)
                .label(self.t("rssSftpConfirm", cx))
                .disabled(self.saving || self.validating)
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.confirm_key(&displayed_id, window, cx);
                })),
        )
    }

    fn remote_fields(&self, kind: Kind, cx: &mut Context<Self>) -> Div {
        let auth = self.directory.auth;
        let choices = [Auth::Anonymous, Auth::Stored, Auth::Account]
            .into_iter()
            .filter(|choice| *choice != Auth::Stored || self.directory.credential.is_some())
            .filter(|choice| *choice != Auth::Anonymous || kind != Kind::Sftp)
            .map(|choice| (choice.label().to_owned(), self.t(choice.label(), cx)))
            .collect();
        form(cx)
            .child(form_field(
                self.t(
                    if kind.optional_test() {
                        "rssRemoteAuth"
                    } else {
                        "rssFtpAuth"
                    },
                    cx,
                ),
                self.menu(
                    "rss-ftp-auth",
                    self.t(auth.label(), cx),
                    choices,
                    |this, value, window, cx| {
                        let auth = match value.as_str() {
                            "rssFtpAccount" => Auth::Account,
                            "rssFtpStored" => Auth::Stored,
                            _ => Auth::Anonymous,
                        };
                        if this.directory.auth == auth {
                            return;
                        }
                        if this.kind(cx).optional_test() {
                            this.reset_auth(window, cx);
                            this.directory.recursive = false;
                        } else {
                            this.clear_login(window, cx);
                        }
                        this.directory.auth = auth;
                        this.invalidate();
                    },
                    cx,
                ),
                Some(self.t(
                    if kind == Kind::Ftp {
                        "rssFtpAuthHint"
                    } else if kind == Kind::Sftp && auth == Auth::Account {
                        "rssRemoteAccountRequired"
                    } else {
                        "rssRemoteAuthHint"
                    },
                    cx,
                )),
                cx,
            ))
            .when(auth == Auth::Account, |body| {
                body.child(form_row(
                    [
                        self.field("rssFtpUsername", &self.username, cx)
                            .into_any_element(),
                        self.field("rssFtpPassword", &self.password, cx)
                            .into_any_element(),
                    ],
                    cx,
                ))
            })
    }

    fn detection(&self, kind: Kind, cx: &mut Context<Self>) -> Div {
        let mut body = form(cx);
        let recursive = Checkbox::new("rss-recursive")
            .label(self.t("rssIncludeSubfolders", cx))
            .checked(self.directory.recursive)
            .disabled(self.saving || self.validating || self.directory.loading)
            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                this.directory.recursive = *checked;
                this.invalidate();
                cx.notify();
            }));
        let row = h_flex()
            .w_full()
            .min_w_0()
            .flex_wrap()
            .gap(active_theme(cx).tokens().spacing.sm);
        if kind == Kind::Folder {
            let watch = div()
                .flex_grow(1.)
                .flex_basis(active_theme(cx).text_extent(180.))
                .min_w_0()
                .child(self.menu(
                    "rss-watch",
                    self.t(
                        if self.directory.watch {
                            "rssWatch"
                        } else {
                            "rssPoll"
                        },
                        cx,
                    ),
                    vec![
                        ("watch".into(), self.t("rssWatch", cx)),
                        ("poll".into(), self.t("rssPoll", cx)),
                    ],
                    |this, selected, _, _| {
                        this.directory.watch = selected == "watch";
                        this.invalidate();
                    },
                    cx,
                ));
            body = body.child(form_field(
                self.t("rssDetection", cx),
                row.child(watch).child(recursive),
                None,
                cx,
            ));
        } else {
            body = body.child(row.child(self.hint("rssPoll", cx)).child(recursive));
        }
        if kind.local() {
            body = body.child(option_group(
                [self.toggle(
                    "rss-allow-bt",
                    "rssAllowBt",
                    "rssAllowBtHint",
                    self.directory.allow_bt,
                    |this, value| {
                        this.directory.allow_bt = value;
                        this.invalidate();
                    },
                    cx,
                )],
                cx,
            ));
        }
        body
    }

    pub(super) fn scope_field(&self, kind: Kind, cx: &mut Context<Self>) -> Div {
        let request = self.request(cx);
        if self
            .existing
            .as_ref()
            .is_some_and(|s| s.seeded && super::source::same_history(s, &request))
        {
            return self.hint("rssScopeDone", cx);
        }
        let (new, all) = if kind.directory() {
            ("rssScopeNewFiles", "rssScopeExistingFiles")
        } else {
            ("rssScopeNew", "rssScopeExisting")
        };
        form_field(
            self.t("rssScope", cx),
            self.menu(
                "rss-scope",
                self.t(if self.include_existing { all } else { new }, cx),
                vec![
                    ("new".into(), self.t(new, cx)),
                    ("all".into(), self.t(all, cx)),
                ],
                |this, selected, _, _| this.include_existing = selected == "all",
                cx,
            ),
            Some(self.t("rssScopeHint", cx)),
            cx,
        )
    }

    pub(super) fn filter(&self, cx: &App) -> Option<Value> {
        let min = parse_size(&Self::value(&self.size_min, cx))?;
        let max = parse_size(&Self::value(&self.size_max, cx))?;
        (max == 0 || min <= max).then(|| json!({
            "includePattern":Self::value(&self.include, cx), "excludePattern":Self::value(&self.exclude, cx),
            "useRegex":self.use_regex, "smartEpisode":self.smart_episode, "sizeMinBytes":min, "sizeMaxBytes":max,
        }))
    }

    pub(super) fn filter_preview(&self, cx: &mut Context<Self>) -> Div {
        let mut body = form(cx).child(self.preview_button(true, cx));
        if let Some(challenge) = &self.challenge {
            body = body
                .child(self.hint("rssSftpPendingHint", cx))
                .child(self.host_key(challenge, cx));
        }
        if let Some(feed) = &self.preview.validated
            && feed.filter.is_some()
            && feed.filter == self.filter(cx)
        {
            body = body.child(self.preview_entries(feed, cx));
        }
        body
    }

    pub(super) fn preview_entries(&self, feed: &ValidatedFeed, cx: &App) -> Div {
        let mut entries = v_flex()
            .w_full()
            .min_w_0()
            .gap(active_theme(cx).tokens().spacing.xs);
        if feed.items.is_empty() {
            return entries.child(self.hint(
                if self.kind(cx).optional_test() {
                    if feed.filter.is_some() {
                        "rssRemoteNoMatch"
                    } else {
                        "rssRemoteEmpty"
                    }
                } else if feed.filter.is_some() {
                    "rssDesktopNoMatches"
                } else {
                    "rssSourceEmpty"
                },
                cx,
            ));
        }
        for (index, item) in feed.items.iter().enumerate() {
            let text = SharedString::from(if item.enclosure_length > 0 {
                format!(
                    "{} · {}",
                    item.title,
                    fluxdown_ui_components::size_units::format_bytes(
                        item.enclosure_length as u64,
                        4
                    )
                )
            } else {
                item.title.clone()
            });
            entries = entries.child(
                field_hint(text.clone(), cx)
                    .id(("rss-preview-entry", index))
                    .min_w_0()
                    .truncate()
                    .text_ellipsis_middle()
                    .tooltip(move |window, cx| tooltip_view(text.clone(), window, cx)),
            );
        }
        entries.when(feed.filter.is_none(), |entries| {
            entries.child(self.hint("rssSourceFilterHint", cx))
        })
    }
}
