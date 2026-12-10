//! 窗口会话：离线节点专用的 librqbit 会话，与桌面共享 BT 会话互不相干。
//!
//! 只为取数据：不做种（`disable_upload`：不广播 have、拒绝请求，已删除的数据不会再被读）、不持久化、
//! 不做快速恢复、不做局域网发现与端口映射、不请求 webseed（用户可控的 HTTP 地址）。tracker、对端与 DHT
//! 经调用方给的代理（节点本机 SOCKS5 出口，按 SSRF 拒绝清单校验目的地址）发出；入站连接在握手前过
//! [`WindowSessionOptions::admit`]。

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use librqbit::storage::StorageFactoryExt;
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, ConnectionOptions, DhtSessionConfig,
    ListenerMode, ListenerOptions, ManagedTorrent, PeerCtx, PeerEvent, PeerPolicy, PeerVerdict,
    Session, SessionOptions, TorrentStatsState,
};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::geometry::{GeoFile, TorrentGeometry};
use super::storage::{FileRoute, Store, WindowStorageFactory};
use crate::bt_downloader::{
    dht_bootstrap_addrs, magnet_trackers, magnet_with_trackers, normalize_magnet, peer_backoff,
    peer_connection_options,
};
use crate::logger::{log_info, log_warn};

/// 连接准入：拨号前与入站握手前调用，`false` 拒绝。在连接任务里同步调用，不得阻塞或做 IO。
pub type AdmitFn = Arc<dyn Fn(IpAddr) -> bool + Send + Sync>;

#[derive(Debug, thiserror::Error)]
pub enum WindowError {
    #[error("BT 会话启动失败: {0}")]
    Session(String),
    #[error("种子无效: {0}")]
    Torrent(String),
    /// 同一个种子已在本节点的会话里（另一个任务在取它）。
    #[error("同一种子已在本节点取数中")]
    Duplicate,
    #[error("BT 会话操作失败: {0}")]
    Operation(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

/// 窗口会话的启动参数。
pub struct WindowSessionOptions {
    /// librqbit 要求的默认输出目录（窗口存储不往这里写）。
    pub work_dir: PathBuf,
    /// 入站监听端口（TCP + 同号 UDP 的 uTP）；绑不上时退回只出不进。
    pub listen_port: u16,
    /// tracker / 对端 / DHT 的代理（`socks5h://...`）；`None` 直连。
    pub proxy_url: Option<String>,
    pub admit: AdmitFn,
    /// 是否开 DHT（无 tracker 的磁力全靠它找对端）。
    pub dht: bool,
    /// 非私有种子追加的公共 tracker（生产传 [`crate::bt_downloader::extra_trackers_for`] 的结果）。
    pub public_trackers: Vec<String>,
}

struct AdmitPolicy(AdmitFn);

impl PeerPolicy for AdmitPolicy {
    fn admit(&self, ip: IpAddr) -> bool {
        (self.0)(ip)
    }

    fn on_event(&self, _ctx: &PeerCtx<'_>, _event: PeerEvent<'_>) -> PeerVerdict {
        PeerVerdict::Allow
    }
}

/// 解析出的种子：几何、文件路径、info hash 与登记所需的 info 字典原始字节。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedTorrent {
    pub geometry: TorrentGeometry,
    /// 种子名：`name.utf-8`（合法 UTF-8 时）优先，否则 `name` 按种子声明 / 探测到的编码解码。多文件种子的容器目录名。
    pub name: Option<String>,
    /// 每个文件（与 `geometry.files()` 同下标，含 padding）在种子内的相对路径，`/` 分隔、未做安全校验；
    /// 取舍同 `name`（`path.utf-8` 优先），与 FluxCloud 解析种子布局的口径一致。
    pub paths: Vec<String>,
    /// 小写十六进制 BTv1 info hash。
    pub info_hash: String,
    /// info 字典带私有标记（BEP 27）。
    pub private: bool,
    /// info 字典的原始 bencode 字节。
    pub info_bytes: Vec<u8>,
}

/// 解析种子字节；不是合法种子返回 `None`。
#[must_use]
pub fn parse_torrent(torrent_bytes: &[u8]) -> Option<ParsedTorrent> {
    let parsed = librqbit::torrent_from_bytes(torrent_bytes).ok()?;
    let info_hash = parsed.info_hash.as_string();
    let private = parsed.info.data.private;
    let info_bytes = parsed.info.raw_bytes.as_ref().to_vec();
    let data = &parsed.info.data;
    let name_utf8 = data.name_utf8.as_ref().and_then(|name| utf8(name.as_ref()));
    // v1 单文件种子的唯一文件就叫种子名；多文件种子逐条看 `path.utf-8`。纯 v2 种子（file tree）路径本就是 UTF-8。
    let paths_utf8: Vec<Option<String>> = if data.length.is_some() {
        vec![name_utf8.clone()]
    } else {
        data.files.as_ref().map_or_else(Vec::new, |files| {
            files
                .iter()
                .map(|file| {
                    let parts = file.path_utf8.as_ref()?;
                    let parts: Option<Vec<String>> =
                        parts.iter().map(|part| utf8(part.as_ref())).collect();
                    parts.map(|parts| parts.join("/"))
                })
                .collect()
        })
    };
    let info = parsed.info.data.validate().ok()?;
    let file_count = info.iter_file_details().count();
    let (files, paths) = info
        .iter_file_details_ext()
        .enumerate()
        .map(|(index, detail)| {
            let utf8_path = paths_utf8
                .get(index)
                .filter(|_| paths_utf8.len() == file_count)
                .cloned()
                .flatten();
            (
                GeoFile {
                    offset: detail.offset,
                    len: detail.details.len,
                    padding: detail.details.attrs().padding,
                },
                utf8_path.unwrap_or_else(|| detail.details.filename.to_vec().join("/")),
            )
        })
        .unzip();
    let geometry = TorrentGeometry::new(
        u64::from(info.info().piece_length),
        info.lengths().total_pieces(),
        files,
    )?;
    Some(ParsedTorrent {
        geometry,
        name: name_utf8.or_else(|| info.name().map(std::borrow::Cow::into_owned)),
        paths,
        info_hash,
        private,
        info_bytes,
    })
}

/// 非空、合法的 UTF-8 文本。
fn utf8(bytes: &[u8]) -> Option<String> {
    std::str::from_utf8(bytes)
        .ok()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// 磁力链接解析结果：种子字节、解析期间见过的对端、链接自带的 tracker。
pub struct ResolvedMagnet {
    pub torrent_bytes: Vec<u8>,
    pub peers: Vec<SocketAddr>,
    pub trackers: Vec<String>,
}

/// 加入一个窗口种子的参数。
pub struct WindowAddSpec {
    pub torrent_bytes: Vec<u8>,
    /// 种子之外追加的 tracker（磁力链接的 `tr=`）；非私有种子另加内置公共 tracker。
    pub trackers: Vec<String>,
    /// 已知对端（磁力解析时见过的）。
    pub initial_peers: Vec<SocketAddr>,
    /// 暂存目录（任务独占，移除种子时整个删掉）。
    pub root: PathBuf,
    /// 每个文件（按种子内序号，含 padding）的落盘路由。
    pub routes: Vec<FileRoute>,
    /// 初始窗口：一开始就要下载的 piece。不能为空（空窗口的种子一加入就被视为已完成）。
    pub window: Vec<u32>,
}

/// 离线节点的 BT 会话（一个节点一个，所有 BT 任务共用）。
pub struct WindowSession {
    session: Arc<Session>,
    /// 非私有种子追加的公共 tracker。
    public_trackers: Vec<String>,
}

impl WindowSession {
    /// 建会话：先试双栈监听，再试仅 IPv4，都绑不上就不监听（只出不进）。
    ///
    /// # Errors
    /// librqbit 拒绝会话参数（如代理地址无效）。
    pub async fn start(options: WindowSessionOptions) -> Result<Arc<Self>, WindowError> {
        let policy: Arc<dyn PeerPolicy> = Arc::new(AdmitPolicy(Arc::clone(&options.admit)));
        let listeners = [Some(false), Some(true), None];
        let mut last_error = None;
        for listener in listeners {
            let opts = session_options(&options, listener, &policy);
            match Session::new_with_opts(options.work_dir.clone(), opts).await {
                Ok(session) => {
                    match listener {
                        Some(ipv4_only) => log_info!(
                            "[bt-window] session listening on port {} (ipv4_only={ipv4_only})",
                            options.listen_port
                        ),
                        None => log_warn!(
                            "[bt-window] port {} unavailable; session runs without inbound connections",
                            options.listen_port
                        ),
                    }
                    return Ok(Arc::new(Self {
                        session,
                        public_trackers: options.public_trackers.clone(),
                    }));
                }
                Err(error) => {
                    log_warn!("[bt-window] session candidate {listener:?} failed: {error:#}");
                    last_error = Some(error);
                }
            }
        }
        Err(WindowError::Session(last_error.map_or_else(
            || "no session candidate".to_owned(),
            |error| format!("{error:#}"),
        )))
    }

    /// 只解析磁力链接的元数据（不下载、不落盘）。耗时取决于 swarm，调用方自行加超时 / 取消。
    ///
    /// # Errors
    /// 链接无效，或 librqbit 解析失败。
    pub async fn resolve_magnet(&self, magnet: &str) -> Result<ResolvedMagnet, WindowError> {
        let magnet = normalize_magnet(magnet).into_owned();
        let trackers = magnet_trackers(&magnet);
        let url = magnet_with_trackers(&magnet, &self.public_trackers);
        let response = self
            .session
            .add_torrent(
                AddTorrent::from_url(url),
                Some(AddTorrentOptions {
                    list_only: true,
                    disable_web_seeds: true,
                    ..Default::default()
                }),
            )
            .await
            .map_err(|error| WindowError::Torrent(format!("{error:#}")))?;
        match response {
            AddTorrentResponse::ListOnly(listed) => Ok(ResolvedMagnet {
                torrent_bytes: listed.torrent_bytes.to_vec(),
                peers: listed.seen_peers,
                trackers,
            }),
            AddTorrentResponse::Added(..) | AddTorrentResponse::AlreadyManaged(..) => Err(
                WindowError::Operation("magnet resolution added a torrent".to_owned()),
            ),
        }
    }

    /// 加入一个窗口种子并立刻开始下载初始窗口。
    ///
    /// # Errors
    /// 种子无效、路由与种子不符、初始窗口为空，同一种子已在会话里，或 librqbit 加入失败。
    pub async fn add(&self, spec: WindowAddSpec) -> Result<WindowTorrent, WindowError> {
        let parsed = parse_torrent(&spec.torrent_bytes)
            .ok_or_else(|| WindowError::Torrent("not a valid torrent".to_owned()))?;
        if spec.window.is_empty() {
            return Err(WindowError::Operation("initial window is empty".to_owned()));
        }
        let file_count = parsed.geometry.files().len();
        let (tx, completed) = unbounded_channel();
        let store = Arc::new(Store::new(
            spec.root.clone(),
            parsed.geometry,
            spec.routes,
            tx,
        )?);
        let mut trackers = spec.trackers;
        if !parsed.private {
            trackers.extend(self.public_trackers.iter().cloned());
        }
        let options = AddTorrentOptions {
            overwrite: true,
            output_folder: Some(spec.root.to_string_lossy().into_owned()),
            // 文件一律不选，下载什么只由 piece 级优先级（窗口）决定。
            file_priorities: Some(vec![0; file_count]),
            piece_priorities: Some(spec.window.iter().map(|piece| (*piece, 1)).collect()),
            // 不做初始校验：暂存目录是新建的，什么都没有；存储对任何文件都答不出长度，
            // librqbit 据此直接判定「全部没有」而不读盘。
            skip_initial_check: true,
            initial_peers: (!spec.initial_peers.is_empty()).then_some(spec.initial_peers),
            trackers: (!trackers.is_empty()).then_some(trackers),
            disable_web_seeds: true,
            storage_factory: Some(WindowStorageFactory::new(Arc::clone(&store)).boxed()),
            ..Default::default()
        };
        let response = self
            .session
            .add_torrent(AddTorrent::from_bytes(spec.torrent_bytes), Some(options))
            .await
            .map_err(|error| WindowError::Operation(format!("{error:#}")))?;
        let handle = match response {
            AddTorrentResponse::Added(_, handle) => handle,
            AddTorrentResponse::AlreadyManaged(..) => return Err(WindowError::Duplicate),
            AddTorrentResponse::ListOnly(_) => {
                return Err(WindowError::Operation("torrent was only listed".to_owned()));
            }
        };
        Ok(WindowTorrent {
            session: Arc::clone(&self.session),
            handle,
            store,
            completed,
        })
    }

    /// 停掉会话（节点退出时）。
    pub async fn stop(&self) {
        self.session.stop().await;
    }
}

fn session_options(
    options: &WindowSessionOptions,
    listener: Option<bool>,
    policy: &Arc<dyn PeerPolicy>,
) -> SessionOptions {
    let ipv4_only = listener.unwrap_or(false);
    let port = options.listen_port;
    let proxy_url = &options.proxy_url;
    SessionOptions {
        dht: options.dht.then(|| DhtSessionConfig {
            bootstrap_addrs: Some(dht_bootstrap_addrs()),
            // 路由表只放内存：节点重启就重新引导，不往磁盘写。
            persistence: None,
            ..Default::default()
        }),
        listen: listener.map(|ipv4_only| ListenerOptions {
            mode: ListenerMode::TcpAndUtp,
            listen_addr: if ipv4_only {
                SocketAddr::from(([0, 0, 0, 0], port))
            } else {
                SocketAddr::from(([0u16; 8], port))
            },
            enable_upnp_port_forwarding: false,
            enable_natpmp_port_forwarding: false,
            ipv4_only,
            ..Default::default()
        }),
        ipv4_only,
        connect: Some(ConnectionOptions {
            enable_tcp: true,
            proxy_url: proxy_url.clone(),
            proxy_peer_connections: proxy_url.is_some(),
            peer_opts: Some(peer_connection_options()),
        }),
        persistence: None,
        fastresume: false,
        disable_upload: true,
        disable_local_service_discovery: true,
        disable_web_seeds: true,
        concurrent_init_limit: Some(3),
        peer_backoff: Some(peer_backoff()),
        peer_policy: Some(Arc::clone(policy)),
        ..Default::default()
    }
}

/// 窗口种子的运行状态。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WindowStatus {
    /// 种子进入错误态（如写盘失败）时的原因。
    pub error: Option<String>,
    /// 从对端收到的字节（含校验失败重下的）：只增不减，用于判断是否还在进展。
    pub fetched_bytes: u64,
    pub live_peers: u32,
    pub download_mbps: f64,
}

/// 会话里的一个窗口种子。
pub struct WindowTorrent {
    session: Arc<Session>,
    handle: Arc<ManagedTorrent>,
    store: Arc<Store>,
    completed: UnboundedReceiver<u32>,
}

impl WindowTorrent {
    #[must_use]
    pub fn geometry(&self) -> &TorrentGeometry {
        self.store.geometry()
    }

    /// 打开 / 关闭窗口里的 piece：`on` 开始下载，`off` 不再下载（在途请求取消，已写的字节保留）。
    ///
    /// # Errors
    /// piece 序号越界，或种子已不在会话里。
    pub async fn set_window(&self, on: &[u32], off: &[u32]) -> Result<(), WindowError> {
        if on.is_empty() && off.is_empty() {
            return Ok(());
        }
        let levels: Vec<(u32, Option<u8>)> = on
            .iter()
            .map(|piece| (*piece, Some(1)))
            .chain(off.iter().map(|piece| (*piece, Some(0))))
            .collect();
        self.session
            .set_piece_priorities(&self.handle, &levels)
            .await
            .map_err(|error| WindowError::Operation(format!("{error:#}")))
    }

    /// 下一个校验通过的 piece；种子已移除时为 `None`。
    pub async fn next_completed(&mut self) -> Option<u32> {
        self.completed.recv().await
    }

    /// 已校验通过、还没取走的 piece（不等待）。
    pub fn try_completed(&mut self) -> Option<u32> {
        self.completed.try_recv().ok()
    }

    #[must_use]
    pub fn status(&self) -> WindowStatus {
        let stats = self.handle.stats();
        let error = match stats.state {
            TorrentStatsState::Error => {
                Some(stats.error.unwrap_or_else(|| "torrent error".to_owned()))
            }
            _ => None,
        };
        let (fetched_bytes, live_peers, download_mbps) =
            stats.live.as_ref().map_or((0, 0, 0.0), |live| {
                (
                    live.snapshot.fetched_bytes,
                    live.snapshot.peer_stats.live,
                    live.download_speed.mbps,
                )
            });
        WindowStatus {
            error,
            fetched_bytes,
            live_peers,
            download_mbps,
        }
    }

    /// 分片暂存文件的路径：分片的全部 piece 校验通过后，它就是完整的分片内容。
    #[must_use]
    pub fn part_path(&self, file: u32, number: u32) -> PathBuf {
        self.store.part_path(file, number)
    }

    /// 分片已上传：删除暂存文件（阻塞 IO 在 blocking 线程上做）。
    ///
    /// # Errors
    /// 删除失败（不存在不算）。
    pub async fn release_part(&self, file: u32, number: u32) -> std::io::Result<()> {
        let store = Arc::clone(&self.store);
        blocking(move || store.release_part(file, number)).await
    }

    /// 文件不再上传：删除它的分片暂存文件，之后它的字节只进 piece 草稿。
    ///
    /// # Errors
    /// 删除失败（不存在不算）。
    pub async fn abandon_file(&self, file: u32) -> std::io::Result<()> {
        let store = Arc::clone(&self.store);
        blocking(move || store.abandon_file(file)).await
    }

    /// piece 已校验通过：删除它的草稿（不上传的那部分字节）。
    ///
    /// # Errors
    /// 删除失败（不存在不算）。
    pub async fn forget_scratch(&self, piece: u32) -> std::io::Result<()> {
        let store = Arc::clone(&self.store);
        blocking(move || store.forget_scratch(piece)).await
    }

    /// 从会话里移除种子并删掉暂存目录。
    ///
    /// # Errors
    /// librqbit 移除失败，或删除暂存目录失败（不存在不算）。
    pub async fn remove(self) -> Result<(), WindowError> {
        let removed = self
            .session
            .delete(self.handle.id().into(), false)
            .await
            .map_err(|error| WindowError::Operation(format!("{error:#}")));
        // 移除之后 librqbit 可能还有在途的写入：先关掉存储（丢弃之后的写入），再删目录。
        self.store.close();
        let root = self.store.root().to_path_buf();
        drop(self.store);
        match tokio::fs::remove_dir_all(&root).await {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        removed
    }
}

/// 在 blocking 线程上跑一次文件操作；线程被取消 / panic 也折算成 IO 错误。
async fn blocking(
    op: impl FnOnce() -> std::io::Result<()> + Send + 'static,
) -> std::io::Result<()> {
    tokio::task::spawn_blocking(op).await.map_err(|error| {
        std::io::Error::other(format!("blocking file operation failed: {error}"))
    })?
}
