//! System notifications as Windows toast notifications.
//!
//! Toast calls are cross-process COM calls that can wait on the notification
//! platform. A single task on a dedicated thread in the multithreaded
//! apartment owns the notifier so those waits never block the UI thread, and so COM doesn't
//! dispatch GPUI's window messages while the app is being updated. The task
//! handles commands in order, so a dismissal never overtakes the toast it
//! dismisses.

use gpui_util::collections::FxHashMap;
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash as _, Hasher as _};
use std::rc::Rc;

use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use gpui::{
    BackgroundExecutor, ForegroundExecutor, SharedString, SystemNotification,
    SystemNotificationResponse, Task,
};
use gpui_util::ResultExt as _;
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::{
    ToastActivatedEventArgs, ToastNotification, ToastNotificationManager, ToastNotifier,
};
use windows::Win32::System::Com::COINIT_MULTITHREADED;
use windows::core::{IInspectable, Interface as _, h};

use crate::ComApartment;

type ResponseCallback = Rc<RefCell<Option<Box<dyn FnMut(SystemNotificationResponse)>>>>;

pub(crate) struct SystemNotificationState {
    background_executor: BackgroundExecutor,
    /// Started on the first command, so apps that never post a notification
    /// don't get a thread for it.
    toast_commands: Option<mpsc::UnboundedSender<ToastCommand>>,
    response_sender: mpsc::UnboundedSender<SystemNotificationResponse>,
    response_receiver: Option<mpsc::UnboundedReceiver<SystemNotificationResponse>>,
    callback: ResponseCallback,
    _response_task: Option<Task<()>>,
}

enum ToastCommand {
    Show {
        has_package_identity: bool,
        app_identity: Option<(String, String)>,
        notification: SystemNotification,
    },
    Dismiss {
        tag: SharedString,
        dismissed: oneshot::Sender<()>,
    },
}

struct Toasts {
    notifier: Option<ToastNotifier>,
    active_toasts: FxHashMap<SharedString, ToastNotification>,
    response_sender: mpsc::UnboundedSender<SystemNotificationResponse>,
}

impl SystemNotificationState {
    pub(crate) fn new(background_executor: BackgroundExecutor) -> Self {
        let (response_sender, response_receiver) = mpsc::unbounded();
        Self {
            background_executor,
            toast_commands: None,
            response_sender,
            response_receiver: Some(response_receiver),
            callback: Rc::new(RefCell::new(None)),
            _response_task: None,
        }
    }

    pub(crate) fn show(
        &mut self,
        has_package_identity: bool,
        app_identity: Option<(String, String)>,
        notification: SystemNotification,
    ) {
        self.send(ToastCommand::Show {
            has_package_identity,
            app_identity,
            notification,
        });
    }

    pub(crate) fn dismiss(&mut self, executor: &ForegroundExecutor, tag: &str) -> Task<()> {
        let (dismissed_sender, dismissed) = oneshot::channel();
        self.send(ToastCommand::Dismiss {
            tag: SharedString::from(tag.to_owned()),
            dismissed: dismissed_sender,
        });
        executor.spawn(async move {
            dismissed.await.ok();
        })
    }

    fn send(&mut self, command: ToastCommand) {
        let commands = self.toast_commands.get_or_insert_with(|| {
            let (commands, pending_commands) = mpsc::unbounded();
            let toasts = Toasts {
                notifier: None,
                active_toasts: FxHashMap::default(),
                response_sender: self.response_sender.clone(),
            };
            // The task ends once this state drops its command sender.
            self.background_executor
                .dedicated()
                .name("system-notifications")
                .spawn(move |_| toasts.run(pending_commands))
                .detach();
            commands
        });
        if let Err(error) = commands.unbounded_send(command) {
            log::error!("system notification task stopped: {error}");
        }
    }

    pub(crate) fn on_response(
        &mut self,
        executor: &ForegroundExecutor,
        callback: Box<dyn FnMut(SystemNotificationResponse)>,
    ) {
        *self.callback.borrow_mut() = Some(callback);

        if let Some(mut receiver) = self.response_receiver.take() {
            let callback = self.callback.clone();
            self._response_task = Some(executor.spawn(async move {
                while let Some(response) = receiver.next().await {
                    // Take the callback out for the call: it may re-enter the
                    // platform (e.g. to dismiss the notification it was told
                    // about) or replace itself.
                    let taken = callback.borrow_mut().take();
                    if let Some(mut taken) = taken {
                        taken(response);
                        callback.borrow_mut().get_or_insert(taken);
                    }
                }
            }));
        }
    }
}

impl Toasts {
    async fn run(mut self, mut commands: mpsc::UnboundedReceiver<ToastCommand>) {
        let _apartment = match ComApartment::new(COINIT_MULTITHREADED) {
            Ok(apartment) => apartment,
            Err(error) => {
                log::error!("failed to initialize COM for system notifications: {error}");
                return;
            }
        };
        while let Some(command) = commands.next().await {
            match command {
                ToastCommand::Show {
                    has_package_identity,
                    app_identity,
                    notification,
                } => {
                    let app_identity = app_identity
                        .as_ref()
                        .map(|(identifier, name)| (identifier.as_str(), name.as_str()));
                    self.show(has_package_identity, app_identity, notification)
                        .log_err();
                }
                ToastCommand::Dismiss { tag, dismissed } => {
                    self.dismiss(&tag);
                    dismissed.send(()).ok();
                }
            }
        }
        // Release the toasts before COM is uninitialized.
        drop(self);
    }

    fn show(
        &mut self,
        has_package_identity: bool,
        app_identity: Option<(&str, &str)>,
        notification: SystemNotification,
    ) -> windows::core::Result<()> {
        let Some(notifier) = self.notifier(has_package_identity, app_identity)? else {
            return Ok(());
        };

        let document = toast_document(&notification)?;
        let toast = ToastNotification::CreateToastNotification(&document)?;
        // Windows caps toast tags at 64 characters (post-Creators Update),
        // so hash the arbitrary GPUI tag down to a fixed-width value.
        let tag = {
            let mut hasher = DefaultHasher::new();
            notification.tag.hash(&mut hasher);
            format!("{:016x}", hasher.finish())
        };
        toast.SetTag(&tag.into())?;

        let sender = self.response_sender.clone();
        let response_tag = notification.tag.clone();
        toast.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(
            move |_sender, arguments| {
                let action_id = arguments
                    .as_ref()
                    .and_then(|arguments| arguments.cast::<ToastActivatedEventArgs>().ok())
                    .and_then(|arguments| arguments.Arguments().ok())
                    .filter(|arguments| !arguments.is_empty())
                    .map(|arguments| SharedString::from(arguments.to_string()));
                sender
                    .unbounded_send(SystemNotificationResponse {
                        tag: response_tag.clone(),
                        action_id,
                    })
                    .ok();
                Ok(())
            },
        ))?;

        if let Some(previous) = self.active_toasts.remove(&notification.tag) {
            notifier.Hide(&previous)?;
        }
        notifier.Show(&toast)?;
        self.active_toasts.insert(notification.tag, toast);
        Ok(())
    }

    fn dismiss(&mut self, tag: &str) {
        let Some(toast) = self.active_toasts.remove(tag) else {
            return;
        };
        let Some(notifier) = &self.notifier else {
            return;
        };
        if let Err(error) = notifier.Hide(&toast) {
            log::warn!("failed to dismiss system notification: {error}");
        }
    }

    fn notifier(
        &mut self,
        has_package_identity: bool,
        app_identity: Option<(&str, &str)>,
    ) -> windows::core::Result<Option<ToastNotifier>> {
        if let Some(notifier) = &self.notifier {
            return Ok(Some(notifier.clone()));
        }

        let notifier = if has_package_identity {
            ToastNotificationManager::CreateToastNotifier()?
        } else {
            let Some((app_identifier, app_name)) = app_identity else {
                log::warn!(
                    "cannot show a system notification without an app identity; \
                     call `App::set_app_identity` during startup"
                );
                return Ok(None);
            };
            register_app_user_model_id(app_identifier, app_name);
            ToastNotificationManager::CreateToastNotifierWithId(&app_identifier.into())?
        };

        self.notifier = Some(notifier.clone());
        Ok(Some(notifier))
    }
}

fn toast_document(notification: &SystemNotification) -> windows::core::Result<XmlDocument> {
    let document = XmlDocument::new()?;
    let toast = document.CreateElement(h!("toast"))?;
    document.AppendChild(&toast)?;

    let visual = document.CreateElement(h!("visual"))?;
    toast.AppendChild(&visual)?;
    let binding = document.CreateElement(h!("binding"))?;
    binding.SetAttribute(h!("template"), h!("ToastGeneric"))?;
    visual.AppendChild(&binding)?;
    for text in [&notification.title, &notification.body] {
        let element = document.CreateElement(h!("text"))?;
        element.SetInnerText(&text.as_ref().into())?;
        binding.AppendChild(&element)?;
    }

    if !notification.actions.is_empty() {
        let actions = document.CreateElement(h!("actions"))?;
        toast.AppendChild(&actions)?;
        for action in &notification.actions {
            let action_element = document.CreateElement(h!("action"))?;
            action_element.SetAttribute(h!("content"), &action.label.as_ref().into())?;
            action_element.SetAttribute(h!("arguments"), &action.id.as_ref().into())?;
            actions.AppendChild(&action_element)?;
        }
    }

    let audio = document.CreateElement(h!("audio"))?;
    audio.SetAttribute(h!("silent"), h!("true"))?;
    toast.AppendChild(&audio)?;
    Ok(document)
}

/// Registers the app's AUMID so toasts display correctly for an unpackaged app without a Start Menu shortcut.
fn register_app_user_model_id(app_identifier: &str, app_name: &str) {
    let result = windows_registry::CURRENT_USER
        .create(format!(r"Software\Classes\AppUserModelId\{app_identifier}"))
        .and_then(|key| key.set_string("DisplayName", app_name));
    if let Err(error) = result {
        log::warn!("failed to register AppUserModelID; notifications may not display: {error}");
    }
}
