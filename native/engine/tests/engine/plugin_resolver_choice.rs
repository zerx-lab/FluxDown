//! 多插件 resolver 冲突：首次起跑询问、记住站点默认插件、无人值守回退与取消。
//!
//! 仅 `plugins` feature 下编译运行。

#![cfg(feature = "plugins")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;

use fluxdown_engine::bt_config::BtConfig;
use fluxdown_engine::download_manager::{CreateGroupSpec, GroupCreation, GroupItemSpec};
use fluxdown_engine::download_manager::{NewTaskSpec, TaskDonePhase};
use fluxdown_engine::model::{BtFileEntry, HlsQualityOption, ResolveVariantOption};
use fluxdown_engine::proxy_config::ProxyConfig;
use fluxdown_engine::selection::{
    BtFileChoice, HostSelection, PluginChoice, PluginChoiceRequest, SelectionOutcome,
};
use fluxdown_engine::{Engine, EngineConfig, NoopSelection, NoopSink};

const FILE_BODY: &[u8] = b"fluxdown plugin choice payload\n";
const PAGE_URL: &str = "https://www.origin.test/watch?v=1";

const OK: &str = "200 OK";
const NOT_FOUND: &str = "404 Not Found";

#[derive(Default)]
struct Requests(Mutex<Vec<String>>);

impl Requests {
    fn for_path(&self, path: &str) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|req| req.split_whitespace().nth(1) == Some(path))
            .cloned()
            .collect()
    }
}

async fn serve_request(
    stream: &mut TcpStream,
    requests: &Requests,
    reply: fn(&str) -> (&'static str, &'static [u8]),
    location: Option<&str>,
) -> std::io::Result<()> {
    let mut request = Vec::new();
    let mut chunk = [0; 1024];
    while !request.ends_with(b"\r\n\r\n") {
        let count = stream.read(&mut chunk).await?;
        if count == 0 {
            return Ok(()); // A competing probe can be cancelled before sending headers.
        }
        request.extend_from_slice(&chunk[..count]);
    }
    let request = String::from_utf8(request).expect("HTTP request headers");
    let mut line = request.split_whitespace();
    let head = line.next() == Some("HEAD");
    let (status, body) = reply(line.next().expect("HTTP request target"));
    requests
        .0
        .lock()
        .unwrap()
        .push(request.to_ascii_lowercase());
    let location = location.map_or_else(String::new, |url| format!("Location: {url}\r\n"));
    let response = format!(
        "HTTP/1.1 {status}\r\n{location}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    if !head {
        stream.write_all(body).await?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Resolver<'a> {
    version: &'a str,
    pattern: &'a str,
    browser_original_url: bool,
    multi: bool,
}

impl<'a> Resolver<'a> {
    fn on(pattern: &'a str) -> Self {
        Self {
            version: "1.0.0",
            pattern,
            browser_original_url: false,
            multi: false,
        }
    }

    fn first_hop() -> Self {
        Self {
            browser_original_url: true,
            ..Self::on("https://www.origin.test/*")
        }
    }
}

struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!(
                "could not remove test directory {}: {error}",
                self.0.display()
            );
        }
    }
}

/// 记录多插件选择请求并按预设答复。
struct ChoosingSelection {
    answer: PluginChoice,
    calls: AtomicUsize,
    last: Mutex<Option<PluginChoiceRequest>>,
}

impl ChoosingSelection {
    fn new(answer: PluginChoice) -> Arc<Self> {
        Arc::new(Self {
            answer,
            calls: AtomicUsize::new(0),
            last: Mutex::new(None),
        })
    }
}

#[async_trait::async_trait]
impl HostSelection for ChoosingSelection {
    async fn select_hls_quality(
        &self,
        _: &str,
        _: &[HlsQualityOption],
        _: Duration,
    ) -> SelectionOutcome<i32> {
        SelectionOutcome::NoSelectorConfigured(0)
    }
    async fn select_bt_files(
        &self,
        _: &str,
        _: &[BtFileEntry],
        _: &str,
        _: Option<Duration>,
    ) -> SelectionOutcome<BtFileChoice> {
        SelectionOutcome::NoSelectorConfigured(BtFileChoice::default())
    }
    async fn select_resolve_variant(
        &self,
        _: &str,
        _: &[ResolveVariantOption],
        default_index: i32,
        _: Duration,
    ) -> SelectionOutcome<i32> {
        SelectionOutcome::NoSelectorConfigured(default_index)
    }
    fn provide_hls_selection(&self, _: &str, _: i32) {}
    fn provide_bt_selection(&self, _: &str, _: Vec<i32>) {}
    fn provide_variant_selection(&self, _: &str, _: i32) {}
    async fn select_resolver_plugin(
        &self,
        _: &str,
        request: &PluginChoiceRequest,
        _: Duration,
    ) -> SelectionOutcome<PluginChoice> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.last.lock().expect("lock") = Some(request.clone());
        SelectionOutcome::UserChose(self.answer.clone())
    }
}

struct Fixture {
    servers: JoinSet<()>,
    engine: Engine,
    resolve_rx:
        tokio::sync::mpsc::UnboundedReceiver<fluxdown_engine::download_manager::ResolveOutcome>,
    done_rx: tokio::sync::mpsc::Receiver<fluxdown_engine::download_manager::TaskDone>,
    work: TestDir,
}

impl Fixture {
    async fn new(selector: Arc<dyn HostSelection>) -> Self {
        let mut fx = Self::empty(selector).await;
        let (origin, _) = fx.server(|_| (OK, FILE_BODY)).await;
        for identity in ["alpha@site", "beta@site"] {
            fx.install(
                identity,
                Resolver::on("*://*.origin.test/*"),
                &format!(
                    "globalThis.resolve = async () => ({{ url: '{origin}/{identity}.bin' }});"
                ),
            )
            .await;
        }
        fx
    }

    async fn empty(selector: Arc<dyn HostSelection>) -> Self {
        let work = TestDir(std::env::temp_dir().join(format!(
            "fluxdown-plugin-choice-{}",
            uuid::Uuid::new_v4().simple()
        )));
        tokio::fs::create_dir_all(&work.0)
            .await
            .expect("mkdir work");
        let (engine, resolve_rx, done_rx) = Self::open(&work.0, selector).await;
        Self {
            servers: JoinSet::new(),
            engine,
            resolve_rx,
            done_rx,
            work,
        }
    }

    async fn open(
        work: &Path,
        selector: Arc<dyn HostSelection>,
    ) -> (
        Engine,
        tokio::sync::mpsc::UnboundedReceiver<fluxdown_engine::download_manager::ResolveOutcome>,
        tokio::sync::mpsc::Receiver<fluxdown_engine::download_manager::TaskDone>,
    ) {
        let dir = work.to_string_lossy().into_owned();
        let mut engine = Engine::new(
            EngineConfig {
                max_concurrent: 4,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: dir.clone(),
                app_data_dir: dir,
                bt_config: BtConfig::default(),
                proxy_config: ProxyConfig::default(),
                user_agent: String::new(),
                data_dir_override: Some(work.to_path_buf()),
                database_url: None,
            },
            Arc::new(NoopSink),
            selector,
        )
        .await
        .expect("engine");
        engine.manager.set_max_auto_retries(0);
        let resolve_rx = engine.manager.take_resolve_rx().expect("resolve_rx");
        let done_rx = engine.manager.take_done_rx().expect("done_rx");
        (engine, resolve_rx, done_rx)
    }

    async fn restart(self) -> Self {
        let Self {
            servers,
            mut engine,
            work,
            ..
        } = self;
        engine.manager.shutdown().await;
        drop(engine);
        let (engine, resolve_rx, done_rx) = Self::open(&work.0, Arc::new(NoopSelection)).await;
        Self {
            servers,
            engine,
            resolve_rx,
            done_rx,
            work,
        }
    }

    async fn server(
        &mut self,
        reply: fn(&str) -> (&'static str, &'static [u8]),
    ) -> (String, Arc<Requests>) {
        self.server_with_location(reply, None).await
    }

    async fn server_with_location(
        &mut self,
        reply: fn(&str) -> (&'static str, &'static [u8]),
        location: Option<String>,
    ) -> (String, Arc<Requests>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("listen");
        let origin = format!("http://{}", listener.local_addr().expect("local address"));
        let requests = Arc::new(Requests::default());
        let recorded = requests.clone();
        // Owned by the fixture: always aborted on drop, and joined during normal cleanup.
        self.servers.spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.expect("accept HTTP connection");
                if let Err(error) = tokio::time::timeout(
                    Duration::from_secs(3),
                    serve_request(&mut stream, &recorded, reply, location.as_deref()),
                )
                .await
                .expect("serve local HTTP request")
                {
                    // The downloader may cancel a competing probe.
                    assert!(
                        matches!(
                            error.kind(),
                            std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
                        ),
                        "serve local HTTP request: {error}"
                    );
                }
            }
        });
        (origin, requests)
    }

    async fn install(&self, identity: &str, resolver: Resolver<'_>, script: &str) {
        let src = self.work.0.join(format!("src-{identity}"));
        tokio::fs::create_dir_all(&src).await.expect("mkdir plugin");
        let mut manifest = serde_json::json!({
            "identity": identity,
            "name": identity,
            "version": resolver.version,
            "description": "test resolver",
            "resolvers": [{
                "match": {
                    "urls": [resolver.pattern],
                },
                "entry": "resolve.js",
                "timeoutMs": 5000,
                "multi": resolver.multi,
            }],
        });
        if resolver.browser_original_url {
            manifest["resolvers"][0]["match"]["browserOriginalUrl"] = true.into();
        }
        tokio::fs::write(
            src.join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .await
        .expect("write manifest");
        tokio::fs::write(src.join("resolve.js"), script)
            .await
            .expect("write resolve.js");
        self.engine
            .manager
            .plugin_manager()
            .expect("plugin manager")
            .install_from_dir(&src)
            .await
            .expect("install resolver");
    }

    async fn create(&mut self, name: &str, unattended: bool) -> String {
        self.create_task(NewTaskSpec {
            url: PAGE_URL.to_owned(),
            file_name: name.to_owned(),
            unattended_selection: unattended,
            ..Default::default()
        })
        .await
    }

    async fn capture(
        &mut self,
        url: &str,
        name: &str,
        browser_original_url: Option<&str>,
        start_paused: bool,
    ) -> String {
        self.create_task(NewTaskSpec {
            url: url.to_owned(),
            browser_original_url: browser_original_url.map(str::to_owned),
            file_name: name.to_owned(),
            cookies: "cdn=private".to_owned(),
            referrer: url.to_owned(),
            extra_headers: [
                ("Authorization".to_owned(), "Bearer private".to_owned()),
                ("X-Captured".to_owned(), "opaque".to_owned()),
            ]
            .into(),
            unattended_selection: true,
            start_paused,
            ..Default::default()
        })
        .await
    }

    async fn create_task(&mut self, mut spec: NewTaskSpec) -> String {
        spec.save_dir = self.work.0.to_string_lossy().into_owned();
        spec.segments = 1;
        self.engine
            .manager
            .create_task(spec)
            .await
            .expect("create task")
    }

    /// Process actor callbacks until the task finishes or a resolver outcome is applied.
    async fn drive(&mut self, task_id: &str, expect_done: bool) {
        let result = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                tokio::select! {
                    Some(out) = self.resolve_rx.recv() => {
                        let matched = out.task_id == task_id;
                        self.engine.manager.on_resolve_ready(out).await;
                        if matched && !expect_done {
                            break;
                        }
                    }
                    Some(finished) = self.done_rx.recv() => {
                        self.engine.manager.on_task_done(&finished).await;
                        if finished.task_id == task_id && finished.phase == TaskDonePhase::Finished {
                            assert!(expect_done, "task finished before resolver outcome");
                            break;
                        }
                    }
                }
            }
        })
        .await;
        assert!(result.is_ok(), "timeout driving {task_id}");
    }

    async fn assert_downloaded(&self, task_id: &str, expected: &[u8]) {
        let row = self
            .engine
            .db
            .load_task_by_id(task_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.status, 3, "{}", row.error_message);
        let path = Path::new(&row.save_dir).join(row.file_name);
        assert_eq!(tokio::fs::read(path).await.unwrap(), expected);
    }

    async fn assert_resolver(&self, task_id: &str, expected: &str) {
        assert_eq!(
            self.engine.db.get_task_resolver(task_id).await.unwrap(),
            expected
        );
    }

    async fn cleanup(mut self) {
        self.engine.manager.shutdown().await;
        self.servers.abort_all();
        while let Some(result) = self.servers.join_next().await {
            if let Err(error) = result {
                assert!(error.is_cancelled(), "HTTP test server failed: {error}");
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn asks_once_then_remembers_site_default() {
    let selector = ChoosingSelection::new(PluginChoice::Use {
        identity: "beta@site".into(),
        remember: true,
    });
    let mut fx = Fixture::new(selector.clone()).await;

    let first = fx.create("first.bin", false).await;
    // 建任务即起跑，off-actor worker 与此处并发定案并清除待选标记，这里断言待选必然竞态；
    // 下方选择框恰好被询问一次即证明建任务时已落库待选（起跑按库内标记决定是否询问）。
    fx.drive(&first, true).await;

    assert_eq!(selector.calls.load(Ordering::SeqCst), 1);
    let request = selector.last.lock().unwrap().clone().expect("request");
    assert_eq!(request.site, "origin.test");
    assert_eq!(request.default_identity, "alpha@site");
    let ids: Vec<_> = request
        .candidates
        .iter()
        .map(|c| c.identity.as_str())
        .collect();
    assert_eq!(ids, ["alpha@site", "beta@site"]);
    assert_eq!(
        fx.engine.db.get_task_resolver(&first).await.unwrap(),
        "beta@site"
    );
    assert!(
        !fx.engine
            .db
            .is_task_resolver_choice_pending(&first)
            .await
            .unwrap()
    );
    assert_eq!(
        tokio::fs::read(fx.work.0.join("first.bin")).await.unwrap(),
        FILE_BODY
    );

    let pm = fx.engine.manager.plugin_manager().unwrap();
    let defaults = pm.site_defaults().await.unwrap();
    assert_eq!(defaults.len(), 1);
    assert_eq!(defaults[0].site, "origin.test");
    assert_eq!(defaults[0].identity, "beta@site");
    assert!(!defaults[0].automatic);

    // 记住之后同站点直接绑定默认插件，不再询问。
    let second = fx.create("second.bin", false).await;
    assert!(
        !fx.engine
            .db
            .is_task_resolver_choice_pending(&second)
            .await
            .unwrap()
    );
    assert_eq!(
        fx.engine.db.get_task_resolver(&second).await.unwrap(),
        "beta@site"
    );
    fx.drive(&second, true).await;
    assert_eq!(selector.calls.load(Ordering::SeqCst), 1);

    // 删除站点默认后恢复询问。
    pm.set_site_default("origin.test", None, &[]).await.unwrap();
    assert!(pm.route_resolver(PAGE_URL).await.unwrap().choice_pending);

    // 插件页按 URL 模式冲突预置候选：尚无记录也能直接选定，之后不再询问。
    let candidates = ["alpha@site".to_owned(), "beta@site".to_owned()];
    assert!(
        pm.set_site_default("origin.test", Some("gamma@site"), &candidates)
            .await
            .is_err(),
        "chosen plugin must be one of the candidates"
    );
    pm.set_site_default("origin.test", Some("alpha@site"), &candidates)
        .await
        .unwrap();
    let route = pm.route_resolver(PAGE_URL).await.unwrap();
    assert_eq!(route.identity, "alpha@site");
    assert!(!route.choice_pending);
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unattended_uses_fallback_and_records_unconfirmed_choice() {
    let mut fx = Fixture::new(Arc::new(NoopSelection)).await;
    let task = fx.create("auto.bin", true).await;
    fx.drive(&task, true).await;

    assert_eq!(
        fx.engine.db.get_task_resolver(&task).await.unwrap(),
        "alpha@site"
    );
    let pm = fx.engine.manager.plugin_manager().unwrap();
    let defaults = pm.site_defaults().await.unwrap();
    assert_eq!(defaults.len(), 1);
    assert_eq!(defaults[0].identity, "alpha@site");
    assert!(defaults[0].automatic, "unattended choice stays unconfirmed");
    // 未确认的记录不能让有界面的下载跳过询问。
    assert!(pm.route_resolver(PAGE_URL).await.unwrap().choice_pending);

    // 用户在插件页确认后成为站点默认插件；只能选记录里的候选。
    assert!(
        pm.set_site_default("origin.test", Some("gamma@site"), &[])
            .await
            .is_err()
    );
    pm.set_site_default("origin.test", Some("beta@site"), &[])
        .await
        .unwrap();
    let route = pm.route_resolver(PAGE_URL).await.unwrap();
    assert_eq!(route.identity, "beta@site");
    assert!(!route.choice_pending);

    // 卸载被选中的插件：记录随之删除，剩余单个插件直接绑定。
    pm.uninstall("beta@site").await.unwrap();
    assert!(pm.site_defaults().await.unwrap().is_empty());
    let route = pm.route_resolver(PAGE_URL).await.unwrap();
    assert_eq!(route.identity, "alpha@site");
    assert!(!route.choice_pending);
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_choice_pauses_task_and_asks_again_on_resume() {
    let selector = ChoosingSelection::new(PluginChoice::Cancel);
    let mut fx = Fixture::new(selector.clone()).await;
    let task = fx.create("cancel.bin", false).await;
    fx.drive(&task, false).await;

    assert_eq!(selector.calls.load(Ordering::SeqCst), 1);
    let info = fx
        .engine
        .db
        .load_task_by_id(&task)
        .await
        .unwrap()
        .expect("task row");
    assert_eq!(info.status, 2, "取消插件选择应暂停任务而不是失败");
    assert!(
        fx.engine
            .db
            .is_task_resolver_choice_pending(&task)
            .await
            .unwrap()
    );
    let pm = fx.engine.manager.plugin_manager().unwrap();
    assert!(pm.site_defaults().await.unwrap().is_empty());

    // 恢复时仍待选择：重新询问。
    fx.engine.manager.resume_task(&task).await;
    fx.drive(&task, false).await;
    assert_eq!(selector.calls.load(Ordering::SeqCst), 2);
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_original_url_requires_opt_in_and_yields_to_a_final_url_match() {
    let mut fx = Fixture::empty(Arc::new(NoopSelection)).await;
    let (origin, _) = fx
        .server(|path| match path {
            "/captured.bin" => (OK, b"original transfer"),
            "/resolved.bin" => (OK, b"final URL resolver"),
            _ => (NOT_FOUND, b""),
        })
        .await;
    let final_url = format!("{origin}/captured.bin");
    let unexpected =
        "globalThis.resolve = async () => { throw new Error('unexpected resolver'); };";
    fx.install("legacy@site", Resolver::on(PAGE_URL), unexpected)
        .await;
    let no_opt_in = fx
        .capture(&final_url, "legacy.bin", Some(PAGE_URL), false)
        .await;
    fx.drive(&no_opt_in, true).await;
    fx.assert_downloaded(&no_opt_in, b"original transfer").await;
    fx.assert_resolver(&no_opt_in, "").await;

    fx.install("aaa-first-hop@site", Resolver::first_hop(), unexpected)
        .await;
    let omitted = fx.capture(&final_url, "omitted.bin", None, false).await;
    fx.drive(&omitted, true).await;
    fx.assert_downloaded(&omitted, b"original transfer").await;
    fx.assert_resolver(&omitted, "").await;

    fx.install(
        "zzz-final@site",
        Resolver::on(&final_url),
        &format!(
            r#"globalThis.resolve = async (ctx) => {{
                if (ctx.url !== "{final_url}" || "browserOriginalUrl" in ctx ||
                    ctx.cookies !== "cdn=private") throw new Error("incorrect final URL context");
                return {{ url: "{origin}/resolved.bin" }};
            }};"#
        ),
    )
    .await;
    let direct = fx
        .capture(&final_url, "direct.bin", Some(PAGE_URL), false)
        .await;
    fx.drive(&direct, true).await;
    fx.assert_downloaded(&direct, b"final URL resolver").await;
    fx.assert_resolver(&direct, "zzz-final@site").await;
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_original_url_survives_fission_resume_and_resolver_reselection() {
    let mut fx = Fixture::empty(Arc::new(NoopSelection)).await;
    let (origin, requests) = fx
        .server(|path| match path {
            "/part-a.bin" => (OK, b"fresh-a"),
            "/part-b.bin" => (OK, b"fresh-b"),
            _ => (NOT_FOUND, b""),
        })
        .await;
    let final_url = format!("{origin}/captured.bin");
    let multi = Resolver {
        multi: true,
        ..Resolver::first_hop()
    };
    let script = format!(
        r#"globalThis.resolve = async (ctx) => {{
            if (ctx.url !== "{final_url}" || ctx.browserOriginalUrl !== "{PAGE_URL}" ||
                ctx.cookies || ctx.referrer || Object.keys(ctx.extraHeaders).length) {{
                throw new Error("incorrect redirect context");
            }}
            if (!ctx.resolverItem) {{
                // Exceed the auto-start threshold so both members resume from storage.
                return {{ manifest: {{ name: "parts", items: [
                    {{ id: "part-a", name: "part-a.bin", size: 6 * 1024 ** 3 }},
                    {{ id: "part-b", name: "part-b.bin", size: 6 * 1024 ** 3 }}
                ] }} }};
            }}
            return {{ url: "{origin}/" + ctx.resolverItem + ".bin" }};
        }};"#
    );
    fx.install("original@site", multi, &script).await;
    let id = fx
        .capture(&final_url, "redirect.bin", Some(PAGE_URL), true)
        .await;
    fx.assert_resolver(&id, "original@site").await;
    fx.engine.manager.resume_task(&id).await;
    fx.drive(&id, false).await;
    let mut groups = fx.engine.db.load_all_groups().await.unwrap();
    assert_eq!(groups.len(), 1);
    let group = groups.remove(0);
    let members = fx
        .engine
        .db
        .group_member_ids(&group.group_id)
        .await
        .unwrap();
    assert_eq!(members.len(), 2);
    assert!(members.contains(&id));
    for member in &members {
        let row = fx.engine.db.load_task_by_id(member).await.unwrap().unwrap();
        assert_eq!(row.status, 2);
        assert_eq!(row.url, final_url);
        fx.assert_resolver(member, "original@site").await;
    }

    fx.engine.manager.resume_task(&id).await;
    fx.drive(&id, true).await;
    fx.assert_downloaded(&id, b"fresh-a").await;

    let sibling = members.into_iter().find(|member| member != &id).unwrap();
    fx.engine
        .manager
        .plugin_manager()
        .unwrap()
        .uninstall("original@site")
        .await
        .unwrap();
    fx.assert_resolver(&sibling, "").await;
    fx.install(
        "aaa-single@site",
        Resolver::first_hop(),
        "globalThis.resolve = async () => { throw new Error('not a multi resolver'); };",
    )
    .await;
    fx.install("replacement@site", multi, &script).await;
    fx.engine.manager.resume_task(&sibling).await;
    fx.drive(&sibling, true).await;
    fx.assert_downloaded(&sibling, b"fresh-b").await;
    fx.assert_resolver(&sibling, "replacement@site").await;
    assert!(
        requests.for_path("/captured.bin").is_empty(),
        "must not fetch the old transfer"
    );
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn automatic_single_item_fission_rebinds_to_reinstalled_non_multi_resolver() {
    check_automatic_single_item_rebind(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_automatic_single_item_fission_rebinds_to_non_multi_resolver() {
    check_automatic_single_item_rebind(true).await;
}

async fn check_automatic_single_item_rebind(legacy: bool) {
    const IDENTITY: &str = "single@site";
    let mut fx = Fixture::empty(Arc::new(NoopSelection)).await;
    let (origin, requests) = fx
        .server(|path| match path {
            "/selected.bin" => (OK, FILE_BODY),
            _ => (NOT_FOUND, b""),
        })
        .await;
    let resolver = Resolver::on("*://*.origin.test/*");
    let script = format!(
        r#"globalThis.resolve = (ctx) => {{
            if (!ctx.resolverItem) {{
                return {{ manifest: {{ items: [{{ id: "selected", name: "selected.bin" }}] }} }};
            }}
            if (ctx.resolverItem !== "selected") throw new Error("unexpected resolver item");
            return {{ url: "{origin}/selected.bin" }};
        }};"#
    );
    fx.install(IDENTITY, resolver, &script).await;
    let id = fx.create("unresolved.bin", true).await;
    fx.drive(&id, false).await;

    // Apply only the manifest outcome, then pause before the second-stage outcome can start HTTP.
    fx.engine.manager.pause_task(&id).await;
    let row = fx.engine.db.load_task_by_id(&id).await.unwrap().unwrap();
    assert_eq!(row.status, 2);
    assert_eq!(row.file_name, "selected.bin");
    assert_eq!(
        fx.engine.db.get_task_resolver_item(&id).await.unwrap(),
        "selected"
    );
    assert!(fx.engine.db.load_all_groups().await.unwrap().is_empty());
    assert!(requests.for_path("/selected.bin").is_empty());
    fx.assert_resolver(&id, IDENTITY).await;

    fx.engine
        .manager
        .plugin_manager()
        .unwrap()
        .uninstall(IDENTITY)
        .await
        .unwrap();
    fx.assert_resolver(&id, "").await;
    if legacy {
        use sqlx::Connection;
        use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};

        let mut conn = SqliteConnection::connect_with(
            &SqliteConnectOptions::new().filename(fx.work.0.join("flux_down.db")),
        )
        .await
        .expect("open fixture database");
        let updated = sqlx::query("UPDATE tasks SET resolver_multi_only = NULL WHERE id = ?")
            .bind(&id)
            .execute(&mut conn)
            .await
            .expect("recreate legacy task without item provenance");
        assert_eq!(updated.rows_affected(), 1);
        assert!(
            conn.close().await.is_ok(),
            "close fixture database connection"
        );
    }
    fx.install(IDENTITY, resolver, &script).await;
    fx.engine.manager.resume_task(&id).await;
    fx.drive(&id, true).await;
    fx.assert_downloaded(&id, FILE_BODY).await;
    fx.assert_resolver(&id, IDENTITY).await;
    assert!(!requests.for_path("/selected.bin").is_empty());
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bound_browser_resolver_that_no_longer_matches_fails_before_running_script() {
    let mut fx = Fixture::empty(Arc::new(NoopSelection)).await;
    let (origin, requests) = fx.server(|_| (NOT_FOUND, b"")).await;
    let final_url = format!("{origin}/captured.bin");
    let script = "globalThis.resolve = async () => { throw new Error('ran stale resolver'); };";
    let resolver = Resolver::first_hop();
    fx.install("redirect@site", resolver, script).await;
    let id = fx
        .capture(&final_url, "redirect.bin", Some(PAGE_URL), true)
        .await;
    fx.assert_resolver(&id, "redirect@site").await;
    fx.install(
        "redirect@site",
        Resolver {
            version: "1.0.1",
            pattern: "https://unrelated.test/*",
            ..resolver
        },
        script,
    )
    .await;
    fx.engine.manager.resume_task(&id).await;
    fx.drive(&id, false).await;
    let row = fx.engine.db.load_task_by_id(&id).await.unwrap().unwrap();
    assert_eq!(row.status, 4);
    assert!(
        row.error_message.contains("已不再匹配"),
        "{}",
        row.error_message
    );
    assert!(requests.for_path("/captured.bin").is_empty());
    fx.cleanup().await;
}

fn assert_no_capture_headers(request: &str) {
    for header in ["cookie", "authorization", "referer", "x-captured"] {
        assert!(!request.contains(&format!("\r\n{header}:")), "{request}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replacing_browser_capture_downloads_new_resource_without_stale_context() {
    let mut fx = Fixture::empty(Arc::new(NoopSelection)).await;
    let (old_origin, old_requests) = fx.server(|_| (NOT_FOUND, b"")).await;
    let (new_origin, new_requests) = fx
        .server(|path| match path {
            "/replacement.bin" => (OK, b"replacement payload"),
            _ => (NOT_FOUND, b""),
        })
        .await;
    fx.install(
        "redirect@site",
        Resolver::first_hop(),
        "globalThis.resolve = async () => { throw new Error('ran old resolver'); };",
    )
    .await;
    let id = fx
        .capture(
            &format!("{old_origin}/captured.bin"),
            "redirect.bin",
            Some(PAGE_URL),
            true,
        )
        .await;
    fx.assert_resolver(&id, "redirect@site").await;
    use fluxdown_engine::auth::{self, AuthProfile};
    use fluxdown_engine::download_manager::TaskEditStep;
    use fluxdown_engine::task_edit::{EditTask, snapshot};

    let site = auth::site_key(&old_origin).expect("capture origin");
    let shared = format!("account@site::{site}");
    auth::save(
        &fx.engine.db,
        &AuthProfile {
            auth_ref: shared.clone(),
            plugin_id: "account@site".into(),
            site: site.clone(),
            cookies: "account=private".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let before = snapshot(&fx.engine.db, &id).await.unwrap();
    assert!(matches!(
        fx.engine
            .manager
            .begin_task_edit(EditTask {
                task_id: id.clone(),
                expected_revision: before.revision,
                auth_ref: Some(shared.clone()),
                ..Default::default()
            })
            .await
            .unwrap(),
        TaskEditStep::Applied
    ));
    let private = format!("task-{id}@fluxdown::{site}");
    assert!(auth::load(&fx.engine.db, &private).await.unwrap().is_some());

    let replacement = format!("{new_origin}/replacement.bin");
    fx.engine
        .manager
        .change_task_url(&id, &replacement)
        .await
        .unwrap();
    fx.assert_resolver(&id, "").await;
    let after = snapshot(&fx.engine.db, &id).await.unwrap();
    assert!(!after.cookies_configured && after.properties.auth_ref.is_empty());
    assert!(auth::load(&fx.engine.db, &private).await.unwrap().is_none());
    assert!(auth::load(&fx.engine.db, &shared).await.unwrap().is_some());
    fx.engine.manager.resume_task(&id).await;
    fx.drive(&id, true).await;
    fx.assert_downloaded(&id, b"replacement payload").await;
    assert!(old_requests.for_path("/captured.bin").is_empty());
    let requests = new_requests.for_path("/replacement.bin");
    assert!(requests.iter().any(|request| request.starts_with("get ")));
    for request in requests {
        assert_no_capture_headers(&request);
    }
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_original_url_previews_and_downloads_only_the_selected_item() {
    let mut fx = Fixture::empty(Arc::new(NoopSelection)).await;
    let (origin, requests) = fx.server(|_| (OK, b"selected payload")).await;
    let final_url = format!("{origin}/capture.bin");
    fx.install(
        "redirect@site",
        Resolver {
            multi: true,
            ..Resolver::first_hop()
        },
        &format!(
            r#"globalThis.resolve = async (ctx) => {{
                if (ctx.url !== "{final_url}" || ctx.browserOriginalUrl !== "{PAGE_URL}")
                    throw new Error("missing redirect context");
                if (!ctx.resolverItem) return {{ manifest: {{ name: "choices", items: [
                    {{ id: "keep", name: "keep.bin" }}, {{ id: "omit", name: "omit.bin" }}
                ] }} }};
                return {{ url: "{origin}/" + ctx.resolverItem + ".bin" }};
            }};"#
        ),
    )
    .await;
    let preview = fx
        .engine
        .manager
        .spawn_resolve_preview(
            final_url.clone(),
            Some(PAGE_URL.to_owned()),
            String::new(),
            String::new(),
            String::new(),
            Default::default(),
        )
        .await
        .expect("preview");
    assert!(preview.error.is_empty(), "{}", preview.error);
    assert_eq!(preview.items.len(), 2);
    let chosen = &preview.items[0];
    let result = fx
        .engine
        .manager
        .create_task_group(CreateGroupSpec {
            source_url: final_url,
            browser_original_url: Some(PAGE_URL.to_owned()),
            base_save_dir: fx.work.0.to_string_lossy().into_owned(),
            resolver_plugin_id: preview.plugin_id,
            items: vec![GroupItemSpec {
                resolver_item: chosen.id.clone(),
                file_name: chosen.name.clone(),
                ..Default::default()
            }],
            start_paused: true,
            ..Default::default()
        })
        .await;
    let Some(GroupCreation::Task(id)) = result else {
        unreachable!("one selected item should make one task");
    };
    fx.engine.manager.resume_task(&id).await;
    fx.drive(&id, true).await;
    fx.assert_downloaded(&id, b"selected payload").await;
    assert!(!requests.for_path("/keep.bin").is_empty());
    assert!(requests.for_path("/omit.bin").is_empty());
    assert!(requests.for_path("/capture.bin").is_empty());
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refreshing_a_captured_manifest_link_preserves_the_selected_item() {
    let mut fx = Fixture::empty(Arc::new(NoopSelection)).await;
    let (origin, requests) = fx.server(|_| (OK, FILE_BODY)).await;
    let pattern = format!("{origin}/*");
    let resolver = Resolver {
        multi: true,
        ..Resolver::on(&pattern)
    };
    fx.install(
        "zzz-chosen@site",
        resolver,
        &format!(
            r#"globalThis.resolve = ctx => {{
                if (ctx.resolverItem !== "keep") throw new Error("lost selected item");
                return {{ url: "{origin}/keep.bin" }};
            }};"#
        ),
    )
    .await;
    let Some(GroupCreation::Task(id)) = fx
        .engine
        .manager
        .create_task_group(CreateGroupSpec {
            source_url: format!("{origin}/capture.bin?sig=old"),
            browser_original_url: Some(PAGE_URL.to_owned()),
            base_save_dir: fx.work.0.to_string_lossy().into_owned(),
            resolver_plugin_id: "zzz-chosen@site".to_owned(),
            items: vec![GroupItemSpec {
                resolver_item: "keep".to_owned(),
                file_name: "keep.bin".to_owned(),
                ..Default::default()
            }],
            start_paused: true,
            ..Default::default()
        })
        .await
    else {
        panic!("expected a single selected task");
    };
    fx.install(
        "aaa-other@site",
        resolver,
        "globalThis.resolve = () => { throw new Error('ran unintended resolver'); };",
    )
    .await;
    fx.engine
        .manager
        .change_task_url(&id, &format!("{origin}/capture.bin?sig=new"))
        .await
        .unwrap();
    fx.engine.manager.resume_task(&id).await;
    fx.drive(&id, true).await;
    fx.assert_downloaded(&id, FILE_BODY).await;
    assert!(!requests.for_path("/keep.bin").is_empty());
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn single_manifest_item_cannot_bind_an_oversized_browser_first_hop() {
    let mut fx = Fixture::empty(Arc::new(NoopSelection)).await;
    let (origin, requests) = fx.server(|_| (OK, FILE_BODY)).await;
    fx.install(
        "oversized@site",
        Resolver {
            multi: true,
            ..Resolver::first_hop()
        },
        &format!("globalThis.resolve = () => ({{ url: '{origin}/resolved.bin' }});"),
    )
    .await;
    let creation = fx
        .engine
        .manager
        .create_task_group(CreateGroupSpec {
            source_url: format!("{origin}/captured.bin"),
            browser_original_url: Some(format!("{PAGE_URL}&padding={}", "a".repeat(8192))),
            base_save_dir: fx.work.0.to_string_lossy().into_owned(),
            items: vec![GroupItemSpec {
                resolver_item: "selected".into(),
                file_name: "selected.bin".into(),
                ..Default::default()
            }],
            start_paused: true,
            ..Default::default()
        })
        .await;
    let Some(GroupCreation::Task(id)) = creation else {
        unreachable!("one selected item should make one task");
    };
    fx.assert_resolver(&id, "").await;
    let row = fx.engine.db.load_task_by_id(&id).await.unwrap().unwrap();
    assert_eq!(row.status, 4, "{}", row.error_message);
    assert_eq!(row.error_message, "解析插件不可用");
    assert!(requests.0.lock().unwrap().is_empty());
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn single_manifest_item_never_binds_a_non_multi_browser_resolver() {
    let mut fx = Fixture::empty(Arc::new(NoopSelection)).await;
    let (origin, requests) = fx.server(|_| (OK, FILE_BODY)).await;
    let capture_url = format!("{origin}/captured.bin");
    fx.install(
        "ordinary@site",
        Resolver::first_hop(),
        &format!("globalThis.resolve = () => ({{ url: '{origin}/wrong.bin' }});"),
    )
    .await;

    let creation = fx
        .engine
        .manager
        .create_task_group(CreateGroupSpec {
            source_url: capture_url.clone(),
            browser_original_url: Some(PAGE_URL.to_owned()),
            base_save_dir: fx.work.0.to_string_lossy().into_owned(),
            items: vec![GroupItemSpec {
                resolver_item: "selected".into(),
                file_name: "selected.bin".into(),
                ..Default::default()
            }],
            start_paused: true,
            ..Default::default()
        })
        .await;
    let Some(GroupCreation::Task(id)) = creation else {
        unreachable!("one selected item should make one task");
    };
    for retry in [false, true] {
        if retry {
            fx.engine.manager.resume_task(&id).await;
        }
        fx.assert_resolver(&id, "").await;
        let row = fx.engine.db.load_task_by_id(&id).await.unwrap().unwrap();
        assert_eq!(
            (row.status, row.error_message.as_str()),
            (4, "解析插件不可用")
        );
        assert!(requests.0.lock().unwrap().is_empty());
    }

    fx.install(
        "manifest@site",
        Resolver {
            multi: true,
            ..Resolver::first_hop()
        },
        &format!(
            r#"globalThis.resolve = ctx => {{
                if (ctx.url !== "{capture_url}" || ctx.browserOriginalUrl !== "{PAGE_URL}" ||
                    ctx.resolverItem !== "selected") throw new Error("wrong second-stage context");
                return {{ url: "{origin}/selected.bin" }};
            }};"#
        ),
    )
    .await;
    fx.engine.manager.resume_task(&id).await;
    fx.drive(&id, true).await;
    fx.assert_resolver(&id, "manifest@site").await;
    fx.assert_downloaded(&id, FILE_BODY).await;
    assert!(!requests.for_path("/selected.bin").is_empty());
    assert!(requests.for_path("/wrong.bin").is_empty());
    assert!(requests.for_path("/captured.bin").is_empty());
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn final_url_resolver_rewrite_preserves_same_site_redirect_cookie() {
    let mut fx = Fixture::empty(Arc::new(NoopSelection)).await;
    let (target, requests) = fx.server(|_| (OK, FILE_BODY)).await;
    let (source, _) = fx
        .server_with_location(|_| ("302 Found", b""), Some(format!("{target}/file.bin")))
        .await;
    let original = format!("{source}/start.bin");
    fx.install(
        "ordinary@site",
        Resolver::on(&original),
        &format!(
            r#"globalThis.resolve = ctx => {{
                if ("browserOriginalUrl" in ctx || ctx.cookies !== "cdn=private")
                    throw new Error("expected final URL match with captured Cookie");
                return {{ url: "{source}/redirect.bin" }};
            }};"#
        ),
    )
    .await;
    for (name, first_hop) in [("ordinary.bin", None), ("captured.bin", Some(PAGE_URL))] {
        let task = fx.capture(&original, name, first_hop, false).await;
        fx.drive(&task, true).await;
        fx.assert_downloaded(&task, FILE_BODY).await;
        fx.assert_resolver(&task, "ordinary@site").await;
        assert!(
            requests.for_path("/file.bin").iter().any(|request| {
                request.starts_with("get ") && request.contains("\r\ncookie: cdn=private\r\n")
            }),
            "{name}: redirect GET must carry same-site cookies"
        );
        requests.0.lock().unwrap().clear();
    }
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_redirect_cross_origin_media_uses_clean_base_request() {
    let mut fx = Fixture::empty(Arc::new(NoopSelection)).await;
    let (captured, _) = fx.server(|_| (NOT_FOUND, b"")).await;
    let (media, requests) = fx.server(|_| (NOT_FOUND, b"")).await;
    fx.install(
        "redirect@site",
        Resolver::first_hop(),
        &format!(
            r#"globalThis.resolve = async (ctx) => ({{
                url: "{media}/stream." + ctx.url.split("media=")[1],
                extraHeaders: {{ "X-Resolver": "explicit" }}
            }});"#
        ),
    )
    .await;
    for (start_paused, extension) in [(false, "m3u8"), (true, "mpd")] {
        let url = format!("{captured}/captured.bin?media={extension}");
        let id = fx
            .capture(&url, extension, Some(PAGE_URL), start_paused)
            .await;
        if start_paused {
            fx.engine.manager.resume_task(&id).await;
        }
        fx.drive(&id, true).await;
        let requests = requests.for_path(&format!("/stream.{extension}"));
        assert!(requests.iter().any(|request| request.starts_with("get ")));
        for request in requests {
            assert!(
                request.contains("\r\nx-resolver: explicit\r\n"),
                "{request}"
            );
            assert_no_capture_headers(&request);
        }
    }
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_redirect_resume_scopes_credentials_to_request_url_override() {
    let mut fx = Fixture::empty(Arc::new(NoopSelection)).await;
    let (captured, captured_requests) = fx
        .server(|path| match path {
            "/captured.bin" => (OK, FILE_BODY),
            _ => (NOT_FOUND, b""),
        })
        .await;
    let (decoy, decoy_requests) = fx.server(|_| (NOT_FOUND, b"")).await;
    let final_url = format!("{captured}/captured.bin");
    fx.install(
        "redirect@site",
        Resolver::first_hop(),
        &format!(
            r#"globalThis.resolve = ctx => ({{
                url: "{decoy}/unused.bin",
                request: {{ url: ctx.url }}
            }});"#
        ),
    )
    .await;
    let id = fx
        .capture(&final_url, "output.bin", Some(PAGE_URL), true)
        .await;
    fx.engine.manager.resume_task(&id).await;
    fx.drive(&id, true).await;
    fx.assert_downloaded(&id, FILE_BODY).await;

    let requests = captured_requests.for_path("/captured.bin");
    assert!(
        requests
            .iter()
            .any(|request| request.starts_with("get ") && !request.contains("\r\nrange:"))
    );
    for request in requests {
        assert!(request.contains("\r\ncookie: cdn=private\r\n"), "{request}");
        assert!(
            request.contains("\r\nauthorization: bearer private\r\n"),
            "{request}"
        );
        assert!(request.contains("\r\nx-captured: opaque\r\n"), "{request}");
        assert!(
            request.contains(&format!("\r\nreferer: {final_url}\r\n")),
            "{request}"
        );
    }
    assert!(
        decoy_requests.0.lock().unwrap().is_empty(),
        "the overridden top-level URL must not be contacted"
    );
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hls_http_fallback_keeps_the_probed_resolver_endpoint() {
    let mut fx = Fixture::empty(Arc::new(NoopSelection)).await;
    let (origin, requests) = fx
        .server(|path| match path {
            "/transfer.m3u8"
            | "/transfer.m3u8?token=prepared"
            | "/top-level.m3u8?token=prepared"
            | "/direct.m3u8?token=prepared"
            | "/signed.m3u8?token=prepared"
            | "/http-rewrite.m3u8?token=prepared"
            | "/actual-transfer.bin"
            | "/stable-path.m3u8"
            | "/probe-only-path.m3u8?token=prepared"
            | "/userinfo.m3u8"
            | "/userinfo.m3u8?token=prepared" => (OK, FILE_BODY),
            _ => (NOT_FOUND, b""),
        })
        .await;
    fx.install(
        "playlist@site",
        Resolver::on("*://*.origin.test/*"),
        &format!(
            r#"globalThis.resolve = (ctx) => {{
                if (ctx.url.endsWith("&top-level")) return {{ url: "{origin}/top-level.m3u8" }};
                if (ctx.url.endsWith("&headers-only")) return {{
                    url: "{origin}/top-level.m3u8",
                    request: {{ setHeaders: {{ "X-Resolver": "explicit" }} }}
                }};
                return {{
                    url: "{origin}/logical.m3u8",
                    request: {{
                        url: "{origin}/transfer.m3u8",
                        setHeaders: {{ "X-Resolver": "explicit" }}
                    }}
                }};
            }};"#,
        ),
    )
    .await;
    let id = fx.create("fallback.bin", true).await;
    fx.drive(&id, true).await;
    fx.assert_downloaded(&id, FILE_BODY).await;
    let transfers = requests.for_path("/transfer.m3u8");
    assert!(
        transfers
            .iter()
            .filter(|req| req.starts_with("get "))
            .count()
            >= 2,
        "playlist probe and HTTP transfer must both reach the request URL: {transfers:?}"
    );
    assert!(requests.for_path("/logical.m3u8").is_empty());

    let src = fx.work.0.join("prepare");
    tokio::fs::create_dir(&src).await.unwrap();
    tokio::fs::write(
        src.join("manifest.json"),
        r#"{
            "identity": "prepare@site",
            "name": "HLS fallback Prepare",
            "version": "1.0.0",
            "permissions": ["intercept"],
            "interceptors": {
                "match": { "urls": ["http://127.0.0.1*"] },
                "entry": "intercept.js",
                "stages": ["prepare"],
                "onFailure": "fail"
            }
        }"#,
    )
    .await
    .unwrap();
    tokio::fs::write(
        src.join("intercept.js"),
        r#"globalThis.intercept = (ctx) => {
            if (ctx.task.protocol === "hls") {
                let url = ctx.request.url.replace("/stable-path.m3u8", "/probe-only-path.m3u8");
                if (url.endsWith("/userinfo.m3u8")) url = url.replace("http://", "http://probe@");
                return {
                    url: url + "?token=prepared",
                    setHeaders: { "X-HLS-Only": "probe" }
                };
            }
            if (ctx.request.url.includes("?token=")) throw new Error("HTTP saw HLS signing");
            let url;
            if (ctx.request.url.endsWith("/signed.m3u8")) url = ctx.request.url + "?token=prepared";
            if (ctx.request.url.endsWith("/http-rewrite.m3u8")) {
                url = ctx.request.url.replace("/http-rewrite.m3u8", "/actual-transfer.bin");
            }
            return { url, setHeaders: { "X-HTTP-Only": "transfer" } };
        };"#,
    )
    .await
    .unwrap();
    let pm = fx.engine.manager.plugin_manager().unwrap();
    let plugin = pm.install_dev(&src).await.unwrap();
    pm.grant_consent(&plugin, &["intercept".into()], &[])
        .await
        .unwrap();
    pm.set_enabled(&plugin, true).await.unwrap();
    for (case, input, probed, transferred, resolver_header) in [
        (
            "request-url",
            PAGE_URL.to_owned(),
            "/transfer.m3u8?token=prepared",
            "/transfer.m3u8?token=prepared",
            true,
        ),
        (
            "top-level",
            format!("{PAGE_URL}&top-level"),
            "/top-level.m3u8?token=prepared",
            "/top-level.m3u8?token=prepared",
            false,
        ),
        (
            "headers-only",
            format!("{PAGE_URL}&headers-only"),
            "/top-level.m3u8?token=prepared",
            "/top-level.m3u8?token=prepared",
            true,
        ),
        (
            "direct",
            format!("{origin}/direct.m3u8"),
            "/direct.m3u8?token=prepared",
            "/direct.m3u8?token=prepared",
            false,
        ),
        (
            "non-idempotent-signing",
            format!("{origin}/signed.m3u8"),
            "/signed.m3u8?token=prepared",
            "/signed.m3u8?token=prepared",
            false,
        ),
        (
            "separate-http-path",
            format!("{origin}/http-rewrite.m3u8"),
            "/http-rewrite.m3u8?token=prepared",
            "/actual-transfer.bin",
            false,
        ),
        (
            "separate-probe-path",
            format!("{origin}/stable-path.m3u8"),
            "/probe-only-path.m3u8?token=prepared",
            "/stable-path.m3u8",
            false,
        ),
        (
            "separate-probe-userinfo",
            format!("{origin}/userinfo.m3u8"),
            "/userinfo.m3u8?token=prepared",
            "/userinfo.m3u8",
            false,
        ),
    ] {
        requests.0.lock().unwrap().clear();
        let id = fx
            .create_task(NewTaskSpec {
                url: input,
                file_name: format!("{case}.bin"),
                unattended_selection: true,
                ..Default::default()
            })
            .await;
        fx.drive(&id, true).await;
        fx.assert_downloaded(&id, FILE_BODY).await;
        let all = requests.0.lock().unwrap();
        assert!(
            all.iter().any(|req| {
                req.starts_with(&format!("get {probed} "))
                    && req.contains("\r\nx-hls-only: probe\r\n")
            }),
            "{case}: {all:?}"
        );
        let http: Vec<_> = all
            .iter()
            .filter(|req| req.contains("\r\nx-http-only: transfer\r\n"))
            .collect();
        assert!(
            http.iter().any(|req| req.starts_with("get ")),
            "{case}: {all:?}"
        );
        assert!(
            http.iter().all(|req| {
                req.split_whitespace().nth(1) == Some(transferred)
                    && req.contains("\r\nx-resolver: explicit\r\n") == resolver_header
                    && !req.contains("\r\nx-hls-only:")
            }),
            "{case}: {all:?}"
        );
        assert!(
            all.iter()
                .all(|req| req.split_whitespace().nth(1) != Some("/logical.m3u8")),
            "{case}: {all:?}"
        );
    }
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resolver_hls_fallback_resumes_its_original_http_partial() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use sha2::{Digest as _, Sha256};
    use tokio::io::{AsyncBufReadExt as _, BufReader};

    const MIB: usize = 1024 * 1024;
    const TOTAL: usize = 2 * MIB;
    const PREFIX: usize = MIB + MIB / 2;
    let mut body = vec![b'b'; TOTAL];
    body[..PREFIX].fill(b'a');
    let body: Arc<[u8]> = body.into();
    for (with_checksum, restart, rewrite_hls_path) in [
        (false, false, false),
        (true, false, false),
        (true, true, false),
        (true, false, true),
    ] {
        let mut fx = Fixture::empty(Arc::new(NoopSelection)).await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Requests::default());
        let recorded = Arc::clone(&requests);
        let payload = Arc::clone(&body);
        let resume_started = Arc::new(AtomicBool::new(false));
        let resuming = Arc::clone(&resume_started);
        let resumed_target = if !with_checksum {
            "/transfer.m3u8"
        } else if rewrite_hls_path {
            "/transfer.m3u8?token=resolver"
        } else if restart {
            "/transfer.m3u8?token=resolver&signature=resumed"
        } else {
            "/transfer.m3u8?token=resolver&signature=http"
        };
        fx.servers.spawn(async move {
            let mut plain_gets = 0;
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut request = String::new();
                loop {
                    let mut line = String::new();
                    if socket.read_line(&mut line).await.unwrap_or_default() == 0 {
                        break;
                    }
                    request.push_str(&line);
                    if line == "\r\n" {
                        break;
                    }
                }
                if !request.ends_with("\r\n\r\n") {
                    continue;
                }
                let request = request.to_ascii_lowercase();
                recorded.0.lock().unwrap().push(request.clone());
                let target = request.split_whitespace().nth(1).unwrap();
                let stream = socket.get_mut();
                let accepted = if resuming.load(Ordering::Relaxed) {
                    target == resumed_target
                } else if with_checksum {
                    matches!(
                        target,
                        "/transfer.m3u8?token=resolver&signature=initial"
                            | "/transfer.m3u8?token=resolver&signature=http"
                    )
                } else {
                    target == "/transfer.m3u8"
                };
                if !accepted {
                    let _ = stream
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                    continue;
                }
                if let Some(range) = request.lines().find_map(|line| line.strip_prefix("range: bytes=")) {
                    let (start, end) = range.split_once('-').unwrap();
                    let start: usize = start.parse().unwrap();
                    let end = end.parse::<usize>().unwrap_or(TOTAL - 1).min(TOTAL - 1);
                    let size = end - start + 1;
                    let headers = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {size}\r\nContent-Range: bytes {start}-{end}/{TOTAL}\r\nConnection: close\r\n\r\n"
                    );
                    if stream.write_all(headers.as_bytes()).await.is_ok() {
                        let _ = stream.write_all(&payload[start..=end]).await;
                    }
                    continue;
                }
                let headers = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {TOTAL}\r\nAccept-Ranges: bytes\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n"
                );
                if stream.write_all(headers.as_bytes()).await.is_err() || request.starts_with("head ") {
                    continue;
                }
                plain_gets += 1;
                match plain_gets {
                    1 => stream.write_all(&payload).await.unwrap(),
                    2 => {
                        stream.write_all(&payload[..PREFIX]).await.unwrap();
                        // Leave the ordinary HTTP response in flight until the worker pauses.
                        assert!(stream.read_u8().await.is_err());
                    }
                    3 if !with_checksum => stream.write_all(&payload).await.unwrap(),
                    _ => panic!("ordinary HTTP transfer restarted from byte zero"),
                }
            }
        });
        let resolver_query = if with_checksum { "?token=resolver" } else { "" };
        fx.install(
            "partial@site",
            Resolver::on("*://*.origin.test/*"),
            &format!(
                r#"globalThis.resolve = () => ({{
                    url: "{origin}/logical.m3u8",
                    fileName: "resolver-suggestion.m3u8",
                    request: {{
                        url: "{origin}/transfer.m3u8{resolver_query}",
                        setHeaders: {{ "X-Resolver": "partial" }}
                    }}
                }});"#
            ),
        )
        .await;
        if with_checksum {
            let src = fx.work.0.join("partial-prepare");
            tokio::fs::create_dir(&src).await.unwrap();
            tokio::fs::write(
                src.join("manifest.json"),
                r#"{
                    "identity": "partial-prepare@site",
                    "name": "Sign playlist endpoint",
                    "version": "1.0.0",
                    "permissions": ["intercept"],
                    "interceptors": {
                        "match": { "urls": ["http://127.0.0.1*"] },
                        "entry": "intercept.js",
                        "stages": ["prepare"],
                        "onFailure": "fail"
                    }
                }"#,
            )
            .await
            .unwrap();
            tokio::fs::write(
                src.join("intercept.js"),
                format!(
                    r#"globalThis.intercept = (ctx) => {{
                        let url = ctx.request.url;
                        if (ctx.task.protocol === "hls") {{
                            const signature = ctx.task.isResume ? "resumed" : "initial";
                            url += "&signature=" + signature;
                            if (ctx.task.isResume && {rewrite_hls_path}) {{
                                url = url.replace("/transfer.m3u8", "/probe-only.m3u8");
                            }}
                            return {{ url, setHeaders: {{ "X-HLS-Only": "probe" }} }};
                        }}
                        if (!url.endsWith("?token=resolver")) throw new Error("HTTP saw HLS signing");
                        const sign = !ctx.task.isResume || (!{restart} && !{rewrite_hls_path});
                        return {{
                            url: sign ? url + "&signature=http" : undefined,
                            setHeaders: {{ "X-HTTP-Only": "transfer" }}
                        }};
                    }};"#
                ),
            )
            .await
            .unwrap();
            let pm = fx.engine.manager.plugin_manager().unwrap();
            let plugin = pm.install_dev(&src).await.unwrap();
            pm.grant_consent(&plugin, &["intercept".into()], &[])
                .await
                .unwrap();
            pm.set_enabled(&plugin, true).await.unwrap();
        }
        let checksum = if with_checksum {
            format!("sha256={:x}", Sha256::digest(&body))
        } else {
            String::new()
        };
        tokio::fs::write(fx.work.0.join("transfer.m3u8"), b"sibling")
            .await
            .unwrap();
        let id = fx
            .create_task(NewTaskSpec {
                url: PAGE_URL.to_owned(),
                checksum: checksum.clone(),
                unattended_selection: true,
                ..Default::default()
            })
            .await;
        fx.drive(&id, false).await;
        let mut name = "transfer (1).m3u8";
        let mut partial = fx.work.0.join(format!("{name}.fdownloading"));
        tokio::time::timeout(Duration::from_secs(5), async {
            while !tokio::fs::metadata(&partial)
                .await
                .is_ok_and(|metadata| metadata.len() >= MIB as u64)
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("HTTP fallback wrote a resumable prefix");
        fx.engine.manager.pause_task(&id).await;
        fx.drive(&id, true).await;
        let paused = fx.engine.db.load_task_by_id(&id).await.unwrap().unwrap();
        assert_eq!((paused.status, paused.file_name.as_str()), (2, name));
        if restart {
            name = "renamed.bin";
            fx.engine.manager.rename_task(&id, name).await.unwrap();
            assert!(!partial.exists());
            partial = fx.work.0.join(format!("{name}.fdownloading"));
            assert!(partial.exists());
            fx = fx.restart().await;
        }
        requests.0.lock().unwrap().clear();
        resume_started.store(true, Ordering::Relaxed);

        fx.engine.manager.resume_task(&id).await;
        fx.drive(&id, true).await;
        fx.assert_downloaded(&id, &body).await;
        let completed = fx.engine.db.load_task_by_id(&id).await.unwrap().unwrap();
        assert_eq!(completed.file_name, name);
        if with_checksum {
            assert_eq!(completed.file_hash, checksum);
        }
        assert!(
            !partial.exists(),
            "completion must consume the original partial"
        );
        assert_eq!(
            tokio::fs::read(fx.work.0.join("transfer.m3u8"))
                .await
                .unwrap(),
            b"sibling"
        );
        let resumed = requests.0.lock().unwrap().clone();
        assert!(
            resumed
                .iter()
                .any(|req| req.contains(&format!("\r\nrange: bytes={MIB}-"))),
            "{resumed:?}"
        );
        assert!(
            resumed.iter().all(|req| {
                req.split_whitespace().nth(1) == Some(resumed_target)
                    && req.contains("\r\nx-resolver: partial\r\n")
                    && (!with_checksum
                        || (req.contains("\r\nx-http-only: transfer\r\n")
                            && !req.contains("\r\nx-hls-only:")))
            }),
            "{resumed:?}"
        );
        assert_eq!(
            resumed
                .iter()
                .filter(|req| req.starts_with("get ") && !req.contains("\r\nrange:"))
                .count(),
            0,
            "{resumed:?}"
        );
        assert!(requests.for_path("/logical.m3u8").is_empty());
        fx.cleanup().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_redirect_keeps_primary_credentials_without_sending_them_to_audio() {
    let mut fx = Fixture::empty(Arc::new(NoopSelection)).await;
    let (primary, video_requests) = fx
        .server(|path| match path {
            "/video.mp4" => (OK, b"video payload"),
            _ => (NOT_FOUND, b""),
        })
        .await;
    // A zero-byte audio response exercises the data request without invoking a muxer.
    let (audio, audio_requests) = fx
        .server(|path| match path {
            "/audio.m4a" => (OK, b""),
            _ => (NOT_FOUND, b""),
        })
        .await;
    fx.install(
        "redirect@site",
        Resolver::first_hop(),
        &format!(
            r#"globalThis.resolve = async () => ({{
                url: "{primary}/video.mp4",
                audioUrl: "{audio}/audio.m4a"
            }});"#
        ),
    )
    .await;
    let final_url = format!("{primary}/captured.bin");
    let id = fx
        .capture(&final_url, "video.mp4", Some(PAGE_URL), false)
        .await;
    fx.drive(&id, true).await;
    fx.assert_downloaded(&id, b"video payload").await;
    let video = video_requests.for_path("/video.mp4");
    let audio = audio_requests.for_path("/audio.m4a");
    for requests in [&video, &audio] {
        assert!(
            requests
                .iter()
                .any(|request| request.contains("\r\nrange: bytes=0-0\r\n"))
        );
        assert!(
            requests
                .iter()
                .any(|request| request.starts_with("get ") && !request.contains("\r\nrange:"))
        );
    }
    for request in video {
        assert!(request.contains("\r\ncookie: cdn=private\r\n"), "{request}");
        assert!(
            request.contains("\r\nauthorization: bearer private\r\n"),
            "{request}"
        );
        assert!(request.contains("\r\nx-captured: opaque\r\n"), "{request}");
        assert!(
            request.contains(&format!("\r\nreferer: {final_url}\r\n")),
            "{request}"
        );
    }
    for request in audio {
        assert_no_capture_headers(&request);
    }
    fx.cleanup().await;
}
