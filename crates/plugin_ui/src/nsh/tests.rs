use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use fluxdown_protocol::{PluginDto, PluginUiFileDto, PluginUiPackageDto};
use fluxdown_ui_i18n::I18nCatalog;
use gpui::{
    AnyView, AppContext as _, Context, IntoElement, ParentElement as _, Render, Styled as _,
    TestApp, Window, div,
};
use serde_json::{Value, json};

use super::{
    app::capabilities,
    calls::{is_external_url, route},
    package::{is_installed_here, unpack},
};
use crate::{PluginUiPort, PluginWindowSpec, PortFuture, UiKind, ViewContainer, window_view};

fn plugin(permissions: &[&str], view: Value) -> PluginDto {
    serde_json::from_value(json!({
        "identity": "t@p", "name": "P", "version": "1.0.0", "enabled": true, "devMode": false,
        "disabledReason": "", "settings": [], "settingsValues": {}, "authSupported": false,
        "subscriptionProviderIds": [], "resolverUrls": [], "loadStatus": "Loaded", "loadError": "", "packageDir": "/nowhere/plugin",
        "permissions": permissions,
        "contributions": { "views": [view], "commands": [] },
    }))
    .expect("plugin dto")
}

fn spec(permissions: &[&str], view: Value) -> Option<PluginWindowSpec> {
    let plugin = plugin(permissions, view);
    PluginWindowSpec::from_view(&plugin, &plugin.contributions.views[0])
}

fn both_entries() -> Value {
    json!({
        "id": "v", "title": "V", "location": "activity", "portable": true,
        "nsh": { "entry": "ui/bundle.js", "networkHosts": ["api.example.com"] },
        "desktop": { "entry": "ui/old.js" },
    })
}

#[test]
fn nsh_entry_wins_and_does_not_need_a_local_package() {
    let spec = spec(&["desktop"], both_entries()).expect("interface");
    assert_eq!(spec.kind, UiKind::Nsh);
    assert_eq!(spec.entry.entry, "ui/bundle.js");
    assert!(spec.privileged);
    assert!(spec.is_available());
    assert!(spec.routes.contains(&"view:v".to_owned()));
}

#[test]
fn desktop_script_of_a_remote_host_is_not_available() {
    let mut view = both_entries();
    view.as_object_mut().expect("object").remove("nsh");
    let spec = spec(&["desktop"], view).expect("interface");
    assert_eq!(spec.kind, UiKind::GpuiShell);
    assert!(!spec.is_available());
}

#[test]
fn only_the_desktop_permission_opens_files_and_clipboard() {
    let plain = spec(&[], both_entries()).expect("interface");
    let plain = capabilities(&plain, false).expect("capabilities");
    assert!(plain.fs.read.is_empty() && plain.fs.write.is_empty());
    assert!(!plain.clipboard);
    assert_eq!(plain.host, ["fluxdown.*"]);

    let trusted = spec(&["desktop"], both_entries()).expect("interface");
    let trusted = capabilities(&trusted, true).expect("capabilities");
    assert!(!trusted.fs.read.is_empty() && !trusted.fs.write.is_empty());
    assert!(trusted.clipboard);
}

#[test]
fn a_plugin_that_may_not_run_offers_no_interface() {
    for (field, value) in [
        ("enabled", json!(false)),
        ("loadStatus", json!("Failed")),
        ("consentPending", json!(["desktop"])),
        ("consentPendingHosts", json!(["x.com"])),
    ] {
        let mut dto = serde_json::to_value(plugin(&["desktop"], both_entries())).expect("json");
        dto[field] = value;
        let plugin: PluginDto = serde_json::from_value(dto).expect("plugin dto");
        assert_eq!(
            PluginWindowSpec::from_view(&plugin, &plugin.contributions.views[0]),
            None,
            "{field}"
        );
    }
}

#[test]
fn ipv6_hosts_are_granted_in_url_form() {
    let mut view = both_entries();
    view["nsh"]["networkHosts"] = json!(["::1", "nas.local"]);
    let spec = spec(&[], view).expect("interface");
    let granted = capabilities(&spec, false).expect("capabilities");
    let reaches = |host: &str| granted.network.hosts.iter().any(|h| h.matches(host));
    assert!(reaches("[::1]"));
    assert!(reaches("nas.local"));
    assert!(!reaches("[::2]"));
}

#[test]
fn navigation_targets_and_external_urls_are_limited() {
    assert_eq!(route("t@p", "downloads").as_deref(), Some("downloads"));
    assert_eq!(
        route("t@p", "view:home"),
        Some(fluxdown_protocol::plugin_route_id("t@p", "home"))
    );
    for target in ["settings", "view:", "plugin:x@y:home", ""] {
        assert_eq!(route("t@p", target), None, "{target}");
    }
    assert!(is_external_url("HTTPS://example.com"));
    for url in ["file:///etc/passwd", "javascript:alert(1)", "example.com"] {
        assert!(!is_external_url(url), "{url}");
    }
}

fn package(entry: &str, files: &[(&str, &str, &str)]) -> PluginUiPackageDto {
    serde_json::from_value(json!({
        "mode": "app", "entry": entry, "networkHosts": [], "privileged": false, "revision": 1,
        "files": files.iter().map(|(path, encoding, data)| PluginUiFileDto {
            path: (*path).to_owned(),
            encoding: (*encoding).to_owned(),
            data: (*data).to_owned(),
        }).collect::<Vec<_>>(),
    }))
    .expect("package dto")
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("fluxdown-nsh-{name}-{}", std::process::id()))
}

#[test]
fn remote_package_replaces_the_cached_files() {
    let dir = temp_dir("unpack");
    let first = package(
        "bundle.js",
        &[("bundle.js", "utf8", "1"), ("old.txt", "utf8", "x")],
    );
    unpack(&first, &dir).expect("first");
    let second = package(
        "bundle.js",
        &[
            ("bundle.js", "utf8", "2"),
            ("assets/a.bin", "base64", "AP8="),
        ],
    );
    let entry = unpack(&second, &dir).expect("second");
    assert_eq!(std::fs::read_to_string(entry).expect("entry"), "2");
    assert_eq!(
        std::fs::read(dir.join("assets/a.bin")).expect("asset"),
        [0, 255]
    );
    assert!(!dir.join("old.txt").exists());
    std::fs::remove_dir_all(dir).expect("clean up");
}

#[test]
fn a_different_local_copy_is_not_taken_for_the_served_one() {
    let dir = temp_dir("installed");
    std::fs::create_dir_all(&dir).expect("dir");
    let installed = dir.join("bundle.js");
    let served = package("bundle.js", &[("bundle.js", "utf8", "served")]);
    assert!(!is_installed_here(&served, &installed), "missing");
    std::fs::write(&installed, "other version").expect("write");
    assert!(!is_installed_here(&served, &installed), "different");
    std::fs::write(&installed, "served").expect("write");
    assert!(is_installed_here(&served, &installed));
    std::fs::remove_dir_all(dir).expect("clean up");
}

#[test]
fn remote_package_cannot_write_outside_its_directory() {
    let dir = temp_dir("escape");
    for path in [
        "../evil.js",
        "/tmp/evil.js",
        "a/../../evil.js",
        "C:evil.js",
        "a\\b.js",
        "",
    ] {
        let package = package(
            "bundle.js",
            &[("bundle.js", "utf8", ""), (path, "utf8", "x")],
        );
        assert!(unpack(&package, &dir).is_err(), "{path}");
        assert!(unpack(&self::package(path, &[]), &dir).is_err(), "{path}");
    }
    assert!(!dir.exists(), "nothing is written when any path is refused");
}

/// 记录全部调用；`daemon.plugin.ui.package` 返回给定的应用。
struct RemotePort {
    code: String,
    calls: Mutex<Vec<(String, Value)>>,
}

impl PluginUiPort for RemotePort {
    fn call(&self, method: String, params: Value) -> PortFuture<Value> {
        let reply = if method == fluxdown_protocol::method::DAEMON_PLUGIN_UI_PACKAGE {
            serde_json::to_value(package("bundle.js", &[("bundle.js", "utf8", &self.code)]))
                .expect("package")
        } else {
            json!({ "result": 7 })
        };
        self.calls.lock().expect("calls").push((method, params));
        Box::pin(async move { Ok(reply) })
    }
}

struct Holder(AnyView);

impl Render for Holder {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.0.clone())
    }
}

/// 在真实 NSH 引擎里运行 `code`，直到端口收到名为 `done` 的 invoke，返回它的参数与全部方法名。
fn run_app(name: &str, permissions: &[&str], code: &str) -> (Value, Vec<String>) {
    let port = Arc::new(RemotePort {
        code: code.to_owned(),
        calls: Mutex::default(),
    });
    let data_root = temp_dir(name);
    let mut app = TestApp::new();
    let view_port: Arc<dyn PluginUiPort> = port.clone();
    let root: &Path = &data_root;
    app.update(|cx| {
        gpui_component::init(cx);
        fluxdown_ui_theme::init(cx);
        crate::init(cx, view_port, root.to_path_buf()).expect("plugin host");
        let translator = I18nCatalog::load_embedded()
            .expect("translations")
            .translator("zh");
        let translator = cx.new(|_| translator);
        crate::set_translator(cx, translator);
    });
    let spec = spec(permissions, both_entries()).expect("interface");
    let mut window = app.open_window(move |window, cx| {
        Holder(window_view(&spec, ViewContainer::default(), window, cx))
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    let result = loop {
        app.run_until_parked();
        window.draw();
        let calls = port.calls.lock().expect("calls").clone();
        let done = calls
            .iter()
            .find(|(_, params)| params["name"] == "done")
            .map(|(_, params)| params["args"].clone());
        if let Some(args) = done {
            break (args, calls.into_iter().map(|(method, _)| method).collect());
        }
        assert!(Instant::now() < deadline, "app never finished: {calls:?}");
        std::thread::sleep(Duration::from_millis(10));
    };
    drop(window);
    drop(app);
    std::fs::remove_dir_all(&data_root).expect("clean up");
    result
}

const PROBE: &str = r#"
import { host, mount, Text } from "nsh";
import { element } from "nsh:rt";
mount(() => element("text"));
const settle = (promise) => promise.then((value) => ({ value }), (error) => ({ error: String(error.message ?? error) }));
const { theme, ...params } = host.params;
const invoked = await settle(host.call("fluxdown.invoke", { name: "sum", args: { a: 1 } }));
const called = await settle(host.call("fluxdown.call", { method: "daemon.task.list", params: {} }));
const foreign = await settle(host.call("fluxdown.call", { method: "system.exit", params: {} }));
await host.call("fluxdown.invoke", { name: "done", args: {
  params, invoked, called, foreign, tokens: Object.keys(theme.tokens).length > 0,
} });
"#;

#[test]
fn plugin_app_runs_from_a_remote_package_and_reaches_the_host() {
    let (seen, methods) = run_app("trusted", &["desktop"], PROBE);
    assert_eq!(seen["params"]["identity"], "t@p");
    assert_eq!(seen["params"]["mode"], "app");
    assert_eq!(seen["params"]["locale"], "zh");
    assert_eq!(seen["params"]["closable"], false);
    assert_eq!(seen["tokens"], true);
    assert_eq!(seen["invoked"]["value"]["result"], 7);
    assert_eq!(seen["called"]["value"]["result"], 7);
    assert!(seen["foreign"]["error"].is_string(), "{seen}");
    assert_eq!(
        methods[0],
        fluxdown_protocol::method::DAEMON_PLUGIN_UI_PACKAGE
    );
    assert!(!methods.contains(&"system.exit".to_owned()));
}

#[test]
fn plugin_app_without_the_desktop_permission_cannot_call_the_agent() {
    let (seen, methods) = run_app("plain", &[], PROBE);
    assert_eq!(seen["invoked"]["value"]["result"], 7);
    assert!(seen["called"]["error"].is_string(), "{seen}");
    assert!(!methods.contains(&"daemon.task.list".to_owned()));
}
