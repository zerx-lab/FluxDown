//! Unified task property editor. Secret values are never prefilled.

use std::{collections::HashMap, rc::Rc};

use crate::{
    components::task_table::TaskMenuFacts,
    controller::{DownloadsCommand, DownloadsResult},
    model::RowKey,
    pages::task_edit::TaskEditTarget,
    strings::error_text,
};
use fluxdown_protocol::{EditTaskParams, TaskEditSnapshot};
use fluxdown_ui_components::toast;
use fluxdown_ui_components::{
    ControlExt as _, FluxIcon, IconControlExt as _, dialog_footer, dialog_title, field_hint, form,
    form_field, input_with_action,
};
use gpui::{
    Anchor, App, AppContext as _, Context, Entity, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, Styled, Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{
    Disableable as _, WindowExt as _,
    button::Button,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    scroll::ScrollableElement as _,
    v_flex,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    SaveDir,
    FileName,
    Proxy,
    Limit,
    Segments,
    UserAgent,
    Headers,
    Cookies,
    AuthRef,
    Category,
    Tags,
    Scheduled,
}

struct PropertiesForm {
    target: Rc<TaskEditTarget>,
    snapshot: Option<TaskEditSnapshot>,
    user_agent_presets: Vec<fluxdown_protocol::user_agent_presets::UserAgentPreset>,
    fields: Vec<(Field, Entity<InputState>)>,
    cookies_touched: bool,
    _watches: Vec<Subscription>,
    loading: bool,
    saving: bool,
    picking: bool,
    error: Option<SharedString>,
    loading_text: SharedString,
    saving_text: SharedString,
    retry_text: SharedString,
    save_text: SharedString,
    warning: SharedString,
    unsupported: SharedString,
    url_label: SharedString,
    cookies_configured_label: SharedString,
    scheduled_hint: SharedString,
    copy_text: SharedString,
}

fn can_pick_save_dir(key: &RowKey, storage: bool, saving: bool, picking: bool) -> bool {
    key.is_local() && storage && !saving && !picking
}

fn picked_save_dir(paths: Option<Vec<std::path::PathBuf>>) -> Result<Option<String>, &'static str> {
    let Some(path) = paths.and_then(|paths| paths.into_iter().next()) else {
        return Ok(None);
    };
    // EditTask trims the directory. Never relocate to a different path than the one picked.
    let path = path
        .into_os_string()
        .into_string()
        .map_err(|_| "progressWindowMoveUnsupportedPath")?;
    if path.is_empty() || path.trim() != path {
        return Err("progressWindowMoveUnsupportedPath");
    }
    Ok(Some(path))
}

impl PropertiesForm {
    fn new(target: Rc<TaskEditTarget>, cx: &mut Context<Self>) -> Self {
        let translator = target.translator.read(cx);
        let user_agent_presets = target.user_agent_presets.clone();
        Self {
            target,
            snapshot: None,
            user_agent_presets,
            fields: Vec::new(),
            cookies_touched: false,
            _watches: Vec::new(),
            loading: true,
            error: None,
            saving: false,
            picking: false,
            loading_text: translator.text("loading").into(),
            saving_text: translator.text("saving").into(),
            retry_text: translator.text("retry").into(),
            save_text: translator.text("taskEditSave").into(),
            warning: translator.text("taskEditConnectionWarning").into(),
            unsupported: translator.text("taskEditUnsupported").into(),
            url_label: translator.text("taskEditUrl").into(),
            cookies_configured_label: translator.text("taskEditCookiesConfigured").into(),
            scheduled_hint: translator.text("taskEditScheduledHint").into(),
            copy_text: translator.text("copy").into(),
        }
    }

    fn load(&mut self, snapshot: TaskEditSnapshot, window: &mut Window, cx: &mut Context<Self>) {
        let headers = match serde_json::to_string_pretty(&snapshot.headers) {
            Ok(headers) => headers,
            Err(error) => {
                eprintln!("cannot format task property headers: {error:#}");
                self.loading = false;
                self.error = Some(
                    self.target
                        .translator
                        .read(cx)
                        .text("taskEditHeadersInvalid")
                        .into(),
                );
                cx.notify();
                return;
            }
        };
        let values = [
            (Field::SaveDir, snapshot.save_dir.clone()),
            (Field::FileName, snapshot.file_name.clone()),
            (Field::Proxy, snapshot.proxy_url.clone()),
            (
                Field::Limit,
                (snapshot
                    .properties
                    .download_limit_bps
                    .max(0)
                    .saturating_add(1023)
                    / 1024)
                    .to_string(),
            ),
            (Field::Segments, snapshot.segments.to_string()),
            (Field::UserAgent, snapshot.properties.user_agent.clone()),
            (Field::Headers, headers),
            (Field::Cookies, String::new()),
            (Field::AuthRef, snapshot.properties.auth_ref.clone()),
            (Field::Category, snapshot.properties.category.clone()),
            (Field::Tags, snapshot.properties.tags.join(", ")),
            (
                Field::Scheduled,
                snapshot.properties.scheduled_at.to_string(),
            ),
        ];
        self.fields = values
            .into_iter()
            .map(|(field, value)| {
                (
                    field,
                    cx.new(|cx| {
                        InputState::new(window, cx)
                            .masked(field == Field::Cookies)
                            .default_value(value)
                    }),
                )
            })
            .collect();
        if let Some((_, cookies)) = self
            .fields
            .iter()
            .find(|(field, _)| *field == Field::Cookies)
        {
            self._watches
                .push(cx.subscribe(cookies, |this, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.cookies_touched = true;
                        cx.notify();
                    }
                }));
        }
        if let Some((_, category)) = self
            .fields
            .iter()
            .find(|(field, _)| *field == Field::Category)
        {
            self._watches
                .push(cx.observe(category, |_, _, cx| cx.notify()));
        }
        if let Some((_, user_agent)) = self
            .fields
            .iter()
            .find(|(field, _)| *field == Field::UserAgent)
        {
            self._watches
                .push(cx.observe(user_agent, |_, _, cx| cx.notify()));
        }
        self.snapshot = Some(snapshot);
        self.loading = false;
        self.error = None;
        cx.notify();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.target.allows(TaskMenuFacts::can_edit) {
            self.error = Some(
                self.target
                    .translator
                    .read(cx)
                    .text("errReasonTaskStateConflict")
                    .into(),
            );
            cx.notify();
            return;
        }
        let Some(snapshot) = self.snapshot.as_ref() else {
            return;
        };
        let mut params = EditTaskParams {
            task_id: snapshot.task_id.clone(),
            expected_revision: snapshot.revision.clone(),
            ..Default::default()
        };
        let values = self
            .fields
            .iter()
            .map(|(field, input)| (*field, input.read(cx).value()))
            .collect::<Vec<_>>();
        let value = |field| {
            values
                .iter()
                .find(|(kind, _)| *kind == field)
                .map_or("", |(_, value)| value.as_ref())
        };
        let capabilities = &snapshot.capabilities;
        let save_dir = value(Field::SaveDir);
        if capabilities.storage && save_dir != snapshot.save_dir {
            params.save_dir = Some(save_dir.to_owned());
        }
        let file_name = value(Field::FileName);
        if capabilities.rename && file_name != snapshot.file_name {
            params.file_name = Some(file_name.to_owned());
        }
        let proxy = value(Field::Proxy);
        if capabilities.proxy && proxy != snapshot.proxy_url {
            params.proxy_url = Some(proxy.to_owned());
        }
        {
            let raw_limit = value(Field::Limit);
            if raw_limit
                != (snapshot
                    .properties
                    .download_limit_bps
                    .max(0)
                    .saturating_add(1023)
                    / 1024)
                    .to_string()
            {
                let limit =
                    raw_limit.trim().parse::<i64>().ok().and_then(|value| {
                        (value >= 0).then_some(value.checked_mul(1024)).flatten()
                    });
                let Some(limit) = limit else {
                    self.error = Some(
                        self.target
                            .translator
                            .read(cx)
                            .text("taskEditInvalidNumber")
                            .into(),
                    );
                    cx.notify();
                    return;
                };
                params.download_limit_bps = Some(limit);
            }
        }
        if capabilities.request {
            let ua = value(Field::UserAgent);
            if ua != snapshot.properties.user_agent {
                params.user_agent = Some(ua.to_owned());
            }
            let headers_text = value(Field::Headers);
            let headers = match serde_json::from_str::<HashMap<String, String>>(headers_text) {
                Ok(headers) => headers,
                Err(_) => {
                    self.error = Some(
                        self.target
                            .translator
                            .read(cx)
                            .text("taskEditHeadersInvalid")
                            .into(),
                    );
                    cx.notify();
                    return;
                }
            };
            if headers != snapshot.headers {
                params.headers = Some(headers);
            }
            let cookies = value(Field::Cookies);
            if self.cookies_touched {
                params.cookies = Some(cookies.to_owned());
            }
            let auth = value(Field::AuthRef);
            if auth != snapshot.properties.auth_ref {
                params.auth_ref = Some(auth.to_owned());
            }
        }
        let segments = value(Field::Segments).trim().parse::<i32>().ok();
        if capabilities.segments
            && segments
                .is_none_or(|value| !(0..=fluxdown_protocol::MAX_TASK_SEGMENTS).contains(&value))
        {
            self.error = Some(
                self.target
                    .translator
                    .read(cx)
                    .text("taskEditInvalidNumber")
                    .into(),
            );
            cx.notify();
            return;
        }
        if capabilities.segments
            && let Some(segments) = segments.filter(|value| *value != snapshot.segments)
        {
            params.segments = Some(segments);
        }
        let category = value(Field::Category);
        if category != snapshot.properties.category {
            params.category = Some(category.to_owned());
        }
        let tags = value(Field::Tags)
            .split([',', '\n'])
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if tags != snapshot.properties.tags {
            params.tags = Some(tags);
        }
        if capabilities.schedule {
            let scheduled = value(Field::Scheduled)
                .trim()
                .parse::<i64>()
                .ok()
                .filter(|value| *value >= 0);
            if scheduled.is_none() {
                self.error = Some(
                    self.target
                        .translator
                        .read(cx)
                        .text("taskEditInvalidNumber")
                        .into(),
                );
                cx.notify();
                return;
            }
            if let Some(scheduled) =
                scheduled.filter(|value| *value != snapshot.properties.scheduled_at)
            {
                params.scheduled_at = Some(scheduled);
            }
        }
        if [
            params.save_dir.is_some(),
            params.file_name.is_some(),
            params.proxy_url.is_some(),
            params.download_limit_bps.is_some(),
            params.segments.is_some(),
            params.user_agent.is_some(),
            params.headers.is_some(),
            params.cookies.is_some(),
            params.auth_ref.is_some(),
            params.category.is_some(),
            params.tags.is_some(),
            params.scheduled_at.is_some(),
        ]
        .iter()
        .all(|changed| !changed)
        {
            window.close_dialog(cx);
            return;
        }
        if self.saving {
            return;
        }
        self.saving = true;
        self.error = None;
        cx.notify();
        let port = self.target.port.clone();
        let entity = cx.entity();
        let handle = window.window_handle();
        let save = port.execute(DownloadsCommand::EditTask(Box::new(params)));
        cx.spawn(async move |_, cx| {
            let result = save.await;
            if let Err(error) = handle.update(cx, |_, window, cx| {
                entity.update(cx, |form, cx| {
                    form.saving = false;
                    match result {
                        Ok(DownloadsResult::Unit) => {
                            form.error = None;
                            window.push_notification(
                                toast::success(
                                    form.target.translator.read(cx).text("taskEditSaved"),
                                ),
                                cx,
                            );
                            window.close_dialog(cx);
                        }
                        Ok(_) => {
                            let message = form
                                .target
                                .translator
                                .read(cx)
                                .text("taskEditUnexpectedResult");
                            form.error = Some(message.into());
                            window.push_notification(toast::error(message), cx);
                        }
                        Err(error) => {
                            let message = form.target.translator.read(cx).text_with(
                                "taskEditSaveFailed",
                                &[(
                                    "error",
                                    &error_text(form.target.translator.read(cx), &error),
                                )],
                            );
                            form.error = Some(message.clone().into());
                            window.push_notification(toast::error(message), cx);
                        }
                    }
                    cx.notify();
                });
            }) {
                eprintln!("window closed before task property save result: {error:#}");
            }
        })
        .detach();
    }

    fn label(&self, field: Field, cx: &Context<Self>) -> SharedString {
        let key = match field {
            Field::SaveDir => "saveDir",
            Field::FileName => "colFileName",
            Field::Proxy => "taskProxy",
            Field::Limit => "taskEditDownloadLimit",
            Field::Segments => "configuredThreads",
            Field::UserAgent => "taskEditUserAgent",
            Field::Headers => "taskEditHeaders",
            Field::Cookies => "taskEditCookies",
            Field::AuthRef => "taskEditAuthRef",
            Field::Category => "taskEditCategory",
            Field::Tags => "taskEditTags",
            Field::Scheduled => "taskEditScheduledAt",
        };
        self.target.translator.read(cx).text(key).into()
    }

    fn save_dir_input(&self) -> Option<Entity<InputState>> {
        self.fields
            .iter()
            .find(|(field, _)| *field == Field::SaveDir)
            .map(|(_, input)| input.clone())
    }

    fn pick_save_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        if !can_pick_save_dir(
            &self.target.key,
            snapshot.capabilities.storage,
            self.saving,
            self.picking,
        ) {
            return;
        }
        self.picking = true;
        cx.notify();
        let prompt = self.target.translator.read(cx).text("selectSaveDir").into();
        let receiver = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(prompt),
        });
        cx.spawn_in(window, async move |this, cx| {
            let picked = match receiver.await {
                Ok(Ok(paths)) => picked_save_dir(paths),
                Ok(Err(_)) | Err(_) => Err("filePickerErrorNative"),
            };
            let Ok(()) = this.update_in(cx, |form, window, cx| {
                form.picking = false;
                match picked {
                    Ok(Some(path)) if !form.saving => {
                        if let Some(input) = form.save_dir_input() {
                            input.update(cx, |input, cx| input.set_value(path, window, cx));
                        }
                    }
                    Err(key) => {
                        let message = form.target.translator.read(cx).text(key);
                        window.push_notification(toast::error(message), cx);
                    }
                    Ok(_) => {}
                }
                cx.notify();
            }) else {
                // The editor or its window was dismissed.
                return;
            };
        })
        .detach();
    }

    fn user_agent_control(
        &self,
        input: Entity<InputState>,
        supported: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let translator = self.target.translator.read(cx).clone();
        let current = input.read(cx).value().to_string();
        let mut options: Vec<(String, SharedString)> = vec![(
            String::new(),
            translator.text("queueUaInheritGlobal").into(),
        )];
        options.extend(
            crate::model::new_download::UA_PRESETS
                .iter()
                .map(|(key, value)| {
                    let label_key = match *key {
                        "chrome" => "userAgentPresetChrome",
                        "firefox" => "userAgentPresetFirefox",
                        "edge" => "userAgentPresetEdge",
                        _ => "userAgentPresetSafari",
                    };
                    ((*value).to_owned(), translator.text(label_key).into())
                }),
        );
        options.extend(
            self.user_agent_presets
                .iter()
                .map(|preset| (preset.value.clone(), preset.name.clone().into())),
        );
        let label = options
            .iter()
            .find(|(value, _)| value == &current)
            .map_or_else(
                || translator.text("userAgentPresetCustom").into(),
                |(_, label)| label.clone(),
            );
        let menu_current = current.clone();
        let menu_options = options.clone();
        let menu_input = input.clone();
        let picker = Button::new("task-properties-ua-presets")
            .outline()
            .control(cx)
            .label(label)
            .dropdown_caret(true)
            .disabled(!supported || self.saving)
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                menu_options.iter().fold(menu, |menu, (value, label)| {
                    let value = value.clone();
                    let input = menu_input.clone();
                    menu.item(
                        PopupMenuItem::new(label.clone())
                            .checked(value == menu_current)
                            .on_click(move |_, window, cx| {
                                input.update(cx, |input, cx| {
                                    input.set_value(value.clone(), window, cx)
                                });
                            }),
                    )
                })
            });
        let value = current.trim().to_owned();
        let known = value.is_empty()
            || self
                .user_agent_presets
                .iter()
                .any(|preset| preset.value == value)
            || crate::model::new_download::UA_PRESETS
                .iter()
                .any(|(_, builtin)| *builtin == value);
        let mut control = gpui::div()
            .flex()
            .w_full()
            .gap(fluxdown_ui_theme::active_theme(cx).tokens().spacing.sm)
            .child(picker)
            .child(
                gpui::div().flex_1().min_w_0().child(
                    Input::new(&input)
                        .control(cx)
                        .disabled(!supported || self.saving)
                        .w_full(),
                ),
            );
        if !known {
            let port = self.target.port.clone();
            let presets = self.user_agent_presets.clone();
            let translator_for_dialog = translator.clone();
            let input_for_save = input.clone();
            let weak = cx.weak_entity();
            control = control.child(
                Button::new("task-properties-save-ua-preset")
                    .label(translator.text("userAgentSavePreset"))
                    .control(cx)
                    .disabled(!supported || self.saving)
                    .on_click(move |_, window, cx| {
                        let input = input_for_save.clone();
                        let weak = weak.clone();
                        crate::pages::user_agent_presets::open_save_dialog(
                            value.clone(),
                            presets.clone(),
                            translator_for_dialog.clone(),
                            port.clone(),
                            Rc::new(move |preset, window, cx| {
                                let value = preset.value.clone();
                                let Ok(()) = weak.update(cx, |this, cx| {
                                    this.user_agent_presets.push(preset);
                                    cx.notify();
                                }) else {
                                    return;
                                };
                                input.update(cx, |input, cx| input.set_value(value, window, cx));
                            }),
                            window,
                            cx,
                        );
                    }),
            );
        }
        control
    }
}

impl Render for PropertiesForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.loading {
            return v_flex()
                .p_4()
                .child(self.loading_text.clone())
                .into_any_element();
        }
        let Some(snapshot) = self.snapshot.as_ref() else {
            let target = self.target.clone();
            let form = cx.entity();
            return v_flex()
                .p_4()
                .gap_2()
                .child(
                    self.error
                        .clone()
                        .unwrap_or_else(|| self.loading_text.clone()),
                )
                .child(
                    Button::new("task-properties-retry")
                        .control(cx)
                        .label(self.retry_text.clone())
                        .on_click(cx.listener(move |_, _, window, cx| {
                            request_snapshot(target.clone(), form.clone(), window, cx)
                        })),
                )
                .into_any_element();
        };
        let mut body = form(cx).child(form_field(
            self.url_label.clone(),
            h_url(&snapshot.url, &self.copy_text, cx),
            None,
            cx,
        ));
        for (field, input) in &self.fields {
            let supported = match field {
                Field::SaveDir => snapshot.capabilities.storage,
                Field::FileName => snapshot.capabilities.rename,
                Field::Proxy => snapshot.capabilities.proxy,
                Field::Segments => snapshot.capabilities.segments,
                Field::Scheduled => snapshot.capabilities.schedule,
                Field::Limit => true,
                Field::UserAgent | Field::Headers | Field::Cookies | Field::AuthRef => {
                    snapshot.capabilities.request
                }
                Field::Category | Field::Tags => true,
            };
            if *field == Field::SaveDir {
                let enabled =
                    can_pick_save_dir(&self.target.key, supported, self.saving, self.picking);
                let browse = Button::new("task-edit-browse")
                    .outline()
                    .icon(FluxIcon::FolderOpen)
                    .control_icon(cx)
                    .tooltip(self.target.translator.read(cx).text("browse").to_owned())
                    .disabled(!enabled)
                    .on_click(cx.listener(|form, _, window, cx| form.pick_save_dir(window, cx)));
                let input = Input::new(input)
                    .control(cx)
                    .disabled(!supported || self.saving)
                    .w_full();
                body = body.child(form_field(
                    self.label(*field, cx),
                    input_with_action(input, browse, cx),
                    (!supported).then_some(self.unsupported.clone()),
                    cx,
                ));
            } else if *field == Field::Category {
                let current = input.read(cx).value().to_string();
                body = body.child(form_field(
                    self.label(*field, cx),
                    category_picker(
                        input.clone(),
                        self.save_dir_input(),
                        current,
                        self.target.categories.clone(),
                        self.target
                            .translator
                            .read(cx)
                            .text("taskEditAutoCategory")
                            .into(),
                        cx,
                    ),
                    None,
                    cx,
                ));
            } else if *field == Field::UserAgent {
                body = body.child(form_field(
                    self.label(*field, cx),
                    self.user_agent_control(input.clone(), supported, cx),
                    (!supported).then_some(self.unsupported.clone()),
                    cx,
                ));
            } else {
                body = body.child(form_field(
                    self.label(*field, cx),
                    Input::new(input)
                        .control(cx)
                        .disabled(!supported || self.saving)
                        .w_full(),
                    (!supported).then_some(self.unsupported.clone()),
                    cx,
                ));
            }
            if *field == Field::Cookies && snapshot.cookies_configured {
                if !self.cookies_touched || !input.read(cx).value().is_empty() {
                    body = body.child(field_hint(self.cookies_configured_label.clone(), cx));
                }
                if snapshot.capabilities.request {
                    let cookies = input.clone();
                    body = body.child(
                        Button::new("task-edit-clear-cookies")
                            .control(cx)
                            .label(
                                self.target
                                    .translator
                                    .read(cx)
                                    .text("taskEditClearCookies")
                                    .to_owned(),
                            )
                            .disabled(
                                self.saving
                                    || (self.cookies_touched && input.read(cx).value().is_empty()),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cookies.update(cx, |input, cx| {
                                    input.set_value(String::new(), window, cx)
                                });
                                this.cookies_touched = true;
                                cx.notify();
                            })),
                    );
                }
            }
            if *field == Field::Scheduled {
                body = body.child(field_hint(self.scheduled_hint.clone(), cx));
            }
        }
        body = body.child(field_hint(self.warning.clone(), cx));
        if self.saving {
            body = body.child(field_hint(self.saving_text.clone(), cx));
        }
        let destructive = fluxdown_ui_theme::active_theme(cx)
            .tokens()
            .colors
            .destructive;
        v_flex()
            .w_full()
            .min_h_0()
            .max_h(px(620.))
            .gap_2()
            .child(
                div()
                    .id("task-properties-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .child(body),
            )
            .when_some(self.error.clone(), |this, error| {
                this.child(div().text_sm().text_color(destructive).child(error))
            })
            .into_any_element()
    }
}

fn h_url(url: &str, copy: &str, cx: &Context<PropertiesForm>) -> impl IntoElement {
    use gpui_component::h_flex;
    let value = url.to_owned();
    h_flex()
        .w_full()
        .min_w_0()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .whitespace_nowrap()
                .text_ellipsis_middle()
                .child(url.to_owned()),
        )
        .child(
            Button::new("task-edit-copy-url")
                .control(cx)
                .label(copy.to_owned())
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(value.clone()))
                }),
        )
}

fn category_picker(
    input: Entity<InputState>,
    save_dir_input: Option<Entity<InputState>>,
    current: String,
    categories: Vec<fluxdown_protocol::CustomCategoryDto>,
    auto_label: SharedString,
    cx: &Context<PropertiesForm>,
) -> impl IntoElement {
    let label = if current.is_empty() {
        auto_label.clone()
    } else {
        categories
            .iter()
            .find(|category| category.id == current)
            .map_or_else(
                || current.clone().into(),
                |category| category.name.clone().into(),
            )
    };
    Button::new("task-edit-category")
        .outline()
        .control(cx)
        .w_full()
        .dropdown_caret(true)
        .label(label)
        .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
            let auto_input = input.clone();
            let mut menu = menu
                .min_w(px(280.))
                .max_w(px(480.))
                .max_h(px(320.))
                .scrollable(true)
                .item(
                    PopupMenuItem::new(auto_label.clone())
                        .checked(current.is_empty())
                        .on_click(move |_, window, cx| {
                            auto_input
                                .update(cx, |input, cx| input.set_value(String::new(), window, cx));
                        }),
                );
            for category in &categories {
                let id = category.id.clone();
                let configured_dir = category.save_dir.trim().to_owned();
                let item_input = input.clone();
                let save_dir_input = save_dir_input.clone();
                let checked = current == id;
                menu = menu.item(
                    PopupMenuItem::new(category.name.clone())
                        .checked(checked)
                        .on_click(move |_, window, cx| {
                            item_input
                                .update(cx, |input, cx| input.set_value(id.clone(), window, cx));
                            if !configured_dir.is_empty()
                                && let Some(save_dir_input) = &save_dir_input
                            {
                                save_dir_input.update(cx, |input, cx| {
                                    input.set_value(configured_dir.clone(), window, cx)
                                });
                            }
                        }),
                );
            }
            menu
        })
}

pub(crate) fn open_task_properties(target: TaskEditTarget, window: &mut Window, cx: &mut App) {
    if !target.allows(TaskMenuFacts::can_edit) {
        return;
    }
    let target = Rc::new(target);
    let form = cx.new(|cx| PropertiesForm::new(target.clone(), cx));
    let form_content = form.clone();
    let form_submit = form.clone();
    let title = target.strings.task_edit_title.clone();
    let save_label = form.read(cx).save_text.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        let form_content = form_content.clone();
        let form_submit = form_submit.clone();
        dialog
            .title(dialog_title(title.clone(), cx))
            .w(px(680.))
            .content(move |content, _, _| content.child(form_content.clone()))
            .footer(dialog_footer(
                None,
                save_label.clone(),
                fluxdown_ui_components::DialogIntent::Confirm,
                cx,
            ))
            .on_ok(move |_, window, cx| {
                form_submit.update(cx, |form, cx| form.save(window, cx));
                false
            })
    });
    request_snapshot(target, form, window, cx);
}

fn request_snapshot(
    target: Rc<TaskEditTarget>,
    form: Entity<PropertiesForm>,
    window: &mut Window,
    cx: &mut App,
) {
    if !target.allows(TaskMenuFacts::can_edit) {
        window.push_notification(
            toast::error(
                target
                    .translator
                    .read(cx)
                    .text("errReasonTaskStateConflict"),
            ),
            cx,
        );
        return;
    }
    let port = target.port.clone();
    let task_id = target.key.task_id().to_owned();
    let handle = window.window_handle();
    let load = port.execute(DownloadsCommand::TaskEditInfo { task_id });
    cx.spawn(async move |cx| {
        let result = load.await;
        if let Err(error) = handle.update(cx, |_, window, cx| {
            form.update(cx, |form, cx| match result {
                Ok(DownloadsResult::TaskEditInfo(snapshot)) => form.load(*snapshot, window, cx),
                Ok(_) => {
                    form.loading = false;
                    form.error = Some(
                        form.target
                            .translator
                            .read(cx)
                            .text("taskEditUnexpectedResult")
                            .into(),
                    );
                    cx.notify();
                }
                Err(error) => {
                    form.loading = false;
                    form.error = Some(error_text(form.target.translator.read(cx), &error).into());
                    cx.notify();
                }
            });
        }) {
            eprintln!("window closed before task property snapshot result: {error:#}");
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::{RowKey, can_pick_save_dir, picked_save_dir};

    #[test]
    fn picker_preserves_exact_directories_and_distinguishes_cancel_from_invalid_paths() {
        assert_eq!(picked_save_dir(None), Ok(None));
        assert_eq!(picked_save_dir(Some(vec![])), Ok(None));
        for path in [
            r"C:\下载  文件",
            r"\\nas\share\资料",
            "/tmp/cafe\u{301}/深层",
        ] {
            assert_eq!(
                picked_save_dir(Some(vec![path.into()])),
                Ok(Some(path.into()))
            );
        }
        assert!(picked_save_dir(Some(vec!["/tmp/downloads ".into()])).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn picker_rejects_non_utf8_instead_of_relocating_to_a_lossy_path() {
        use std::os::unix::ffi::OsStringExt as _;

        let path = std::ffi::OsString::from_vec(b"/tmp/\xff".to_vec());
        assert!(picked_save_dir(Some(vec![path.into()])).is_err());
    }

    #[test]
    fn save_dir_picker_requires_idle_local_task_with_storage_support() {
        let local = RowKey::Local("task".into());
        let remote = RowKey::Remote("task".into());
        assert!(can_pick_save_dir(&local, true, false, false));
        assert!(!can_pick_save_dir(&remote, true, false, false));
        assert!(!can_pick_save_dir(&local, false, false, false));
        assert!(!can_pick_save_dir(&local, true, true, false));
        assert!(!can_pick_save_dir(&local, true, false, true));
    }
}
