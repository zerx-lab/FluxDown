//! 用 NSH 运行插件界面：GPUI 里的一个 `AppView`，经 NSH 的 host 通道与本进程通信。
//!
//! 契约见 `packages/plugin-ui/src/protocol.ts`（Web 端实现同一份）。两种用法：
//! - [`app::AppHost`]：插件自带的 NSH 应用（`contributes.views[].nsh`）；
//! - `portable::PluginViewHost`：旧的可移植视图，由随程序内置的渲染应用显示。
//!
//! NSH 引擎跑在自己的线程上，host 函数也在那里被调用；全部请求经一条通道回到 UI 线程处理。

pub(crate) mod app;
mod calls;
mod package;
#[cfg(test)]
mod tests;

use std::{path::PathBuf, rc::Rc};

use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::{FluxThemeState, ThemeMode, active_theme};
use futures_channel::mpsc;
use gpui::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    Task, Window, div,
};
use nsh_engine::{Capabilities, HostCall, HostChannel, Policy};
use nsh_platform_gpui::{
    AppOptions, AppView, Appearance, AssetBase, Bundle, CacheLocation, CacheOptions,
};
use serde_json::{Map, Value, json};

pub(crate) use calls::HostContext;

use crate::PluginScriptHost;

/// 应用能调用的宿主函数；逐个登记，未登记的名字在应用里立即失败。
const HOST_CALLS: &[&str] = &[
    "fluxdown.call",
    "fluxdown.invoke",
    "fluxdown.toast",
    "fluxdown.close",
    "fluxdown.navigate",
    "fluxdown.copy",
    "fluxdown.openUrl",
    "portable.event",
    "portable.image",
];

/// 界面应用发来的消息，在 UI 线程上处理。
pub(crate) enum SurfaceEvent {
    Call(HostCall),
    /// 应用没能启动或已被停止，不会再有画面更新。
    Failed(String),
}

/// 一个待运行的 NSH 应用。
pub(crate) struct SurfaceSpec {
    pub app_id: String,
    pub code: String,
    /// `asset:/` 的根目录。
    pub assets: Option<PathBuf>,
    /// 应用存储与缓存所在目录；`None` 时不缓存。
    pub data_dir: Option<PathBuf>,
    pub capabilities: Capabilities,
    /// `PluginParams` 里除 `locale` / `theme` 之外的字段。
    pub params: Map<String, Value>,
}

/// 宿主对应用事件的处理。
type OnSurfaceEvent = Rc<dyn Fn(SurfaceEvent, &mut App)>;

/// 正在运行的 NSH 应用。主题与语言变化在这里统一推给应用。
pub(crate) struct NshSurface {
    view: Entity<AppView>,
    channel: HostChannel,
    _events: Task<()>,
}

impl NshSurface {
    pub(crate) fn new(
        spec: SurfaceSpec,
        translator: Option<Entity<Translator>>,
        on_event: OnSurfaceEvent,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        nsh_platform_gpui::set_ui_sets(vec![nsh_base::registry()]);
        let channel = HostChannel::new();
        let (sender, mut receiver) = mpsc::unbounded();
        for name in HOST_CALLS {
            let sender = sender.clone();
            channel.handle(*name, move |call| {
                if let Err(error) = sender.unbounded_send(SurfaceEvent::Call(call))
                    && let SurfaceEvent::Call(call) = error.into_inner()
                {
                    call.reject("the plugin view was closed");
                }
            });
        }
        let mut params = spec.params;
        params.insert("locale".to_owned(), locale(translator.as_ref(), cx).into());
        params.insert("theme".to_owned(), theme_snapshot(cx));
        channel.set_params(params);

        let options = AppOptions {
            app_id: spec.app_id,
            asset_base: spec.assets.map(AssetBase::Directory),
            cache: CacheOptions::at(spec.data_dir.as_ref().map_or(CacheLocation::Off, |dir| {
                CacheLocation::Dir(dir.join("cache"))
            })),
            data_dir: spec.data_dir,
            appearance: appearance(cx),
            // 应用的根画在本视图里，而不是另开系统窗口。
            inline_root: true,
            // 不画 NSH 默认的窗口底色，露出宿主页面的底色。
            transparent: true,
            host: channel.clone(),
            ..AppOptions::default()
        };
        let view = cx.new(|cx| AppView::new(options, window, cx));
        view.update(cx, |view, cx| {
            view.set_appearance(appearance(cx), cx);
            view.on_app_error(move |error| {
                log::warn!("plugin view error: {error}");
                if error.is_fatal()
                    && sender
                        .unbounded_send(SurfaceEvent::Failed(error.message.clone()))
                        .is_err()
                {
                    log::debug!("plugin view released before its failure was shown");
                }
            });
            view.load(nsh_platform_gpui::App::Js(
                Bundle::source(spec.code).with_policy(Policy {
                    declared: Some(spec.capabilities),
                    ..Policy::default()
                }),
            ));
        });

        cx.new(|cx| {
            cx.observe_global::<FluxThemeState>(|this: &mut Self, cx| {
                let appearance = appearance(cx);
                this.view
                    .update(cx, |view, cx| view.set_appearance(appearance, cx));
                this.send("fluxdown.theme", theme_snapshot(cx));
            })
            .detach();
            if let Some(translator) = &translator {
                cx.observe(translator, |this: &mut Self, translator, cx| {
                    this.send("fluxdown.locale", translator.read(cx).locale().into());
                })
                .detach();
            }
            let events = cx.spawn(async move |_, cx| {
                use futures_util::StreamExt as _;
                while let Some(event) = receiver.next().await {
                    let on_event = on_event.clone();
                    cx.update(|cx| on_event(event, cx));
                }
            });
            Self {
                view,
                channel,
                _events: events,
            }
        })
    }

    /// 给应用发事件（`host.on`）；应用尚未订阅时由 NSH 排队。
    pub(crate) fn send(&self, name: &str, data: Value) {
        if let Err(error) = self.channel.send(name, data) {
            log::warn!("plugin view event {name} rejected: {error}");
        }
    }
}

impl Render for NshSurface {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.view.clone())
    }
}

fn locale(translator: Option<&Entity<Translator>>, cx: &App) -> String {
    translator.map_or_else(fluxdown_ui_i18n::system_locale, |translator| {
        translator.read(cx).locale().to_owned()
    })
}

fn appearance(cx: &App) -> Appearance {
    if is_dark(cx) {
        Appearance::Dark
    } else {
        Appearance::Light
    }
}

fn is_dark(cx: &App) -> bool {
    cx.has_global::<FluxThemeState>() && matches!(active_theme(cx).mode(), ThemeMode::Dark)
}

/// `ThemeSnapshot`：`tokens` 与桌面脚本的 `fluxdown.theme().tokens` 同源。
fn theme_snapshot(cx: &App) -> Value {
    let tokens: Map<String, Value> = if cx.has_global::<FluxThemeState>() {
        fluxdown_ui_theme::resolved_token_map(cx)
            .into_iter()
            .collect()
    } else {
        Map::new()
    };
    let revision = cx
        .try_global::<PluginScriptHost>()
        .map_or(0, |host| host.theme_revision);
    json!({ "revision": revision, "dark": is_dark(cx), "tokens": tokens })
}
