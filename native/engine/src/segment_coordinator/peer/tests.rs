//! 对端通道与真实协调器、真实 HTTP 源站一起运行的行为测试。

use super::claim_tail;
use crate::db::Db;
use crate::error::DownloadError;
use crate::events::{EngineEvent, EventSink};
use crate::model::SourceBytes;
use crate::peer_source::{OriginHop, PeerBlock, PeerFile, PeerQuery, PeerReadError, PeerSource};
use crate::segment_coordinator::SegState;
use crate::segment_coordinator::split::LiveSegment;
use async_trait::async_trait;
use bytes::Bytes;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TOTAL: usize = 24 * 1024 * 1024 + 4321;
const UNIT: u64 = 16 * 1024;
const TASK: &str = "peer";
/// 源站每条连接每送出 64 KiB 停这么久。
const PACE: Duration = Duration::from_millis(40);

struct Sink;
impl EventSink for Sink {
    fn emit(&self, _: EngineEvent) {}
}

fn content(seed: u64) -> Vec<u8> {
    let mut state = seed | 1;
    (0..TOTAL)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq)]
enum Reads {
    Work,
    Fail,
    Panic,
    /// 前这么多次读取失败，之后恢复。
    FailFirst(u64),
    /// 第一次打开的读过一块就关闭。
    CloseFirst,
}

struct FakePeer {
    content: Vec<u8>,
    reads: Reads,
    written: Arc<AtomicU64>,
    /// 引擎核对时给出的对端字节数。
    verified: AtomicU64,
    query: Mutex<Option<PeerQuery>>,
    completed: Mutex<Option<PeerQuery>>,
    opened: AtomicU64,
    failed_reads: AtomicU64,
    /// 重新打开之后的读取次数。
    reopened_reads: AtomicU64,
}

impl FakePeer {
    fn new(content: Vec<u8>, reads: Reads) -> Arc<Self> {
        Arc::new(Self {
            content,
            reads,
            written: Arc::default(),
            verified: AtomicU64::default(),
            query: Mutex::default(),
            completed: Mutex::default(),
            opened: AtomicU64::default(),
            failed_reads: AtomicU64::default(),
            reopened_reads: AtomicU64::default(),
        })
    }
}

struct Handle {
    peer: Arc<FakePeer>,
    closed: AtomicBool,
}

impl Handle {
    fn new(peer: &Arc<FakePeer>) -> Self {
        Self {
            peer: peer.clone(),
            closed: AtomicBool::new(false),
        }
    }
}

#[async_trait]
impl PeerSource for Handle {
    async fn open(&self, query: PeerQuery) -> Option<Arc<dyn PeerFile>> {
        *self.peer.query.lock().unwrap() = Some(query);
        self.peer.opened.fetch_add(1, Ordering::SeqCst);
        Some(Arc::new(Self::new(&self.peer)))
    }

    fn completed(&self, query: PeerQuery, _: u64) {
        *self.peer.completed.lock().unwrap() = Some(query);
    }

    fn finished(&self, _: &str, _: &Path) {}
}

#[async_trait]
impl PeerFile for Handle {
    fn block_bytes(&self) -> u64 {
        UNIT
    }

    fn content(&self) -> [u8; 32] {
        [0; 32]
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    fn lanes(&self) -> usize {
        if self.is_closed() { 0 } else { 2 }
    }

    async fn read(&self, start: u64, len: u64) -> Result<PeerBlock, PeerReadError> {
        let end = start + len;
        assert_eq!(start % UNIT, 0, "reads start on a block");
        assert!(end.is_multiple_of(UNIT) || end == TOTAL as u64);
        match self.peer.reads {
            Reads::Work => {}
            Reads::CloseFirst => {
                if self.is_closed() {
                    return Err(PeerReadError("closed".to_owned()));
                }
                if self.peer.opened.load(Ordering::SeqCst) == 1 {
                    self.closed.store(true, Ordering::SeqCst);
                } else {
                    self.peer.reopened_reads.fetch_add(1, Ordering::SeqCst);
                }
            }
            Reads::FailFirst(count) => {
                if self.peer.failed_reads.fetch_add(1, Ordering::SeqCst) < count {
                    return Err(PeerReadError("gone".to_owned()));
                }
            }
            Reads::Fail => return Err(PeerReadError("gone".to_owned())),
            Reads::Panic => panic!("a defect in the source"),
        }
        let data = Bytes::copy_from_slice(&self.peer.content[start as usize..end as usize]);
        let written = self.peer.written.clone();
        Ok(PeerBlock::new(data, move || {
            written.fetch_add(len, Ordering::SeqCst);
        }))
    }

    async fn verify(&self, path: &Path, peer_bytes: u64) -> std::io::Result<bool> {
        self.peer.verified.store(peer_bytes, Ordering::SeqCst);
        Ok(tokio::fs::read(path).await? == self.peer.content)
    }
}

struct Fixture {
    db: Db,
    dir: PathBuf,
    url: String,
    etag: &'static str,
    server: tokio::task::JoinHandle<()>,
}

impl Fixture {
    /// 每条连接限速的 Range 源站：下载须跨过几个调度窗口，对端才有机会参与。
    async fn new(content: Vec<u8>) -> Self {
        Self::with_etag(content, "\"v1\"").await
    }

    async fn slow(content: Vec<u8>) -> Self {
        Self::start(content, "\"v1\"", 2 * PACE).await
    }

    async fn with_etag(content: Vec<u8>, etag: &'static str) -> Self {
        Self::start(content, etag, PACE).await
    }

    async fn start(content: Vec<u8>, etag: &'static str, pace: Duration) -> Self {
        let dir = std::env::temp_dir().join(format!("fluxdown_peer_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::connect("sqlite::memory:").await.unwrap();
        db.insert_task(
            TASK,
            "http://localhost/f",
            "f",
            "",
            2,
            TOTAL as i64,
            "",
            "",
            "",
            1,
        )
        .await
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/f", listener.local_addr().unwrap());
        let content = Arc::new(content);
        let server = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(serve(socket, content.clone(), etag, pace));
            }
        });
        Self {
            db,
            dir,
            url,
            etag,
            server,
        }
    }

    fn dest(&self) -> PathBuf {
        self.dir.join("f.fdownloading")
    }

    async fn run(&self, peer: Option<&Arc<FakePeer>>) -> Result<i64, DownloadError> {
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let spec = Arc::new(crate::http_exchange::DownloadSpec::new(
            crate::request_spec::RequestSpec {
                method: reqwest::Method::GET,
                ..Default::default()
            },
        ));
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        tokio::time::timeout(
            Duration::from_secs(60),
            crate::segment_coordinator::run_coordinated_download(
                TASK,
                &self.url,
                &self.dest(),
                TOTAL as i64,
                false,
                2,
                crate::cdn::NodePool::single(client),
                &self.db,
                &tx.into(),
                &tokio_util::sync::CancellationToken::new(),
                &crate::speed_limiter::SpeedLimiter::new(0),
                &spec,
                &Sink,
                self.etag,
                "",
                crate::segment_coordinator::ReportScope::whole_task(),
                1,
                false,
                None,
                None,
                peer.map(|peer| Arc::new(Handle::new(peer)) as Arc<dyn PeerSource>),
            ),
        )
        .await
        .expect("the download ends")
    }

    async fn finish(self) {
        self.server.abort();
        tokio::fs::remove_dir_all(&self.dir).await.unwrap();
    }
}

async fn serve(
    mut socket: tokio::net::TcpStream,
    content: Arc<Vec<u8>>,
    etag: &str,
    pace: Duration,
) {
    let mut request = Vec::new();
    let mut buffer = [0; 1024];
    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
        match socket.read(&mut buffer).await {
            Ok(read) if read > 0 => request.extend_from_slice(&buffer[..read]),
            _ => return,
        }
    }
    let text = String::from_utf8_lossy(&request).to_ascii_lowercase();
    if text.starts_with("get /moved ") {
        let moved = "HTTP/1.1 302 Found\r\nLocation: /f\r\nContent-Length: 0\r\n\
             Connection: close\r\n\r\n";
        if let Err(error) = socket.write_all(moved.as_bytes()).await {
            panic!("redirect was not sent: {error}");
        }
        return;
    }
    let (start, end) = text
        .lines()
        .find_map(|line| line.strip_prefix("range: bytes="))
        .and_then(|range| range.trim().split_once('-'))
        .map(|(start, end)| {
            (
                start.parse::<usize>().unwrap(),
                end.parse::<usize>().unwrap_or(TOTAL - 1),
            )
        })
        .expect("a Range request");
    let header = format!(
        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\n\
         Content-Range: bytes {start}-{end}/{TOTAL}\r\nETag: {etag}\r\nConnection: close\r\n\r\n",
        end - start + 1
    );
    if socket.write_all(header.as_bytes()).await.is_err() {
        return;
    }
    for chunk in content[start..=end].chunks(64 * 1024) {
        // 拆分后 worker 会提前关闭连接。
        if socket.write_all(chunk).await.is_err() {
            return;
        }
        tokio::time::sleep(pace).await;
    }
}

#[tokio::test]
async fn peers_supply_part_of_the_file() {
    let content = content(1);
    let fixture = Fixture::new(content.clone()).await;
    let peer = FakePeer::new(content.clone(), Reads::Work);
    assert_eq!(fixture.run(Some(&peer)).await.unwrap(), TOTAL as i64);
    assert!(std::fs::read(fixture.dest()).unwrap() == content);
    assert!(peer.written.load(Ordering::SeqCst) > 0);
    let from_peer = fixture.db.load_task_source_bytes(TASK).await.unwrap().peer;
    assert!(
        from_peer > 0 && from_peer < TOTAL as i64,
        "{from_peer} of {TOTAL}"
    );
    assert_eq!(peer.verified.load(Ordering::SeqCst), from_peer as u64);
    let query = peer.query.lock().unwrap().take().unwrap();
    assert_eq!(
        (query.total_bytes, query.etag.as_str()),
        (TOTAL as u64, "\"v1\"")
    );
    assert_eq!(peer.completed.lock().unwrap().take().unwrap(), query);
    // 已经确认过的文件不再需要数据源。
    assert_eq!(fixture.run(None).await.unwrap(), TOTAL as i64);
    fixture.finish().await;
}

#[tokio::test]
async fn a_closed_source_is_opened_again_during_the_download() {
    let content = content(10);
    let fixture = Fixture::slow(content.clone()).await;
    let peer = FakePeer::new(content.clone(), Reads::CloseFirst);
    assert_eq!(fixture.run(Some(&peer)).await.unwrap(), TOTAL as i64);
    assert!(std::fs::read(fixture.dest()).unwrap() == content);
    assert_eq!(peer.opened.load(Ordering::SeqCst), 2);
    assert!(peer.reopened_reads.load(Ordering::SeqCst) > 0);
    let from_peer = fixture.db.load_task_source_bytes(TASK).await.unwrap().peer;
    assert_eq!(peer.verified.load(Ordering::SeqCst), from_peer as u64);
    fixture.finish().await;
}

#[tokio::test]
async fn the_source_learns_every_hop_of_the_origin() {
    let content = content(8);
    let mut fixture = Fixture::new(content.clone()).await;
    let landing = fixture.url.clone();
    fixture.url = landing.replace("/f", "/moved");
    let peer = FakePeer::new(content, Reads::Work);
    assert_eq!(fixture.run(Some(&peer)).await.unwrap(), TOTAL as i64);
    let query = peer.query.lock().unwrap().take().unwrap();
    let hop = |url: &str| OriginHop {
        url: url.to_owned(),
        address: Some(std::net::Ipv4Addr::LOCALHOST.into()),
    };
    assert_eq!(query.url, fixture.url);
    assert_eq!(query.route, [hop(&fixture.url), hop(&landing)]);
    fixture.finish().await;
}

#[tokio::test]
async fn a_peer_that_always_fails_leaves_the_download_to_the_origin() {
    for reads in [Reads::Fail, Reads::Panic] {
        let content = content(2);
        let fixture = Fixture::new(content.clone()).await;
        // 对端声称的文件不同也无妨：它没有写入过任何数据，不需要确认。
        let peer = FakePeer::new(self::content(6), reads);
        assert_eq!(fixture.run(Some(&peer)).await.unwrap(), TOTAL as i64);
        assert!(std::fs::read(fixture.dest()).unwrap() == content);
        assert!(peer.query.lock().unwrap().is_some());
        assert_eq!(peer.written.load(Ordering::SeqCst), 0);
        fixture.finish().await;
    }
}

#[tokio::test]
async fn peers_are_used_again_after_every_connection_failed_for_a_while() {
    let content = content(11);
    let fixture = Fixture::slow(content.clone()).await;
    let peer = FakePeer::new(
        content.clone(),
        Reads::FailFirst(u64::from(super::MAX_FAILURES) + 1),
    );
    assert_eq!(fixture.run(Some(&peer)).await.unwrap(), TOTAL as i64);
    assert!(std::fs::read(fixture.dest()).unwrap() == content);
    assert!(peer.written.load(Ordering::SeqCst) > 0);
    fixture.finish().await;
}

#[tokio::test]
async fn a_file_without_a_strong_etag_is_never_looked_up() {
    let content = content(7);
    let fixture = Fixture::with_etag(content.clone(), "W/\"v1\"").await;
    let peer = FakePeer::new(content.clone(), Reads::Work);
    assert_eq!(fixture.run(Some(&peer)).await.unwrap(), TOTAL as i64);
    assert!(peer.query.lock().unwrap().is_none());
    fixture.finish().await;
}

#[tokio::test]
async fn another_file_from_peers_is_replaced_without_losing_origin_progress() {
    let content_origin = content(3);
    let fixture = Fixture::new(content_origin.clone()).await;
    let peer = FakePeer::new(content(4), Reads::Work);
    assert!(matches!(
        fixture.run(Some(&peer)).await,
        Err(DownloadError::PeerContentRejected { total_bytes }) if total_bytes == TOTAL as i64
    ));
    assert!(peer.completed.lock().unwrap().is_none());
    assert!(fixture.db.peer_segments(TASK).await.unwrap().is_empty());
    let kept: i64 = fixture
        .db
        .load_segments(TASK)
        .await
        .unwrap()
        .iter()
        .map(|segment| segment.downloaded_bytes)
        .sum();
    assert!(kept > 0 && kept < TOTAL as i64, "{kept}");
    let sources = fixture.db.load_task_source_bytes(TASK).await.unwrap();
    assert_eq!(sources.peer, 0, "rejected bytes are not a source");
    assert_eq!(fixture.run(None).await.unwrap(), TOTAL as i64);
    assert!(std::fs::read(fixture.dest()).unwrap() == content_origin);
    fixture.finish().await;
}

#[tokio::test]
async fn peer_segments_left_by_an_earlier_run_need_confirmation() {
    let content = content(5);
    let fixture = Fixture::new(content.clone()).await;
    let half = TOTAL as i64 / 2;
    let db = &fixture.db;
    db.insert_segments(TASK, &[(0, 0, half - 1), (1, half, TOTAL as i64 - 1)])
        .await
        .unwrap();
    db.mark_segment_from_peer(TASK, 1, &"00".repeat(32))
        .await
        .unwrap();
    db.flush_segments_progress(TASK, vec![(0, half), (1, TOTAL as i64 - half)])
        .await
        .unwrap();
    let mut partial = content.clone();
    partial[half as usize..].fill(0);
    std::fs::write(fixture.dest(), partial).unwrap();
    // 没有数据源就无从确认，对端的那一半重新从源站下载。
    assert!(matches!(
        fixture.run(None).await,
        Err(DownloadError::PeerContentRejected { .. })
    ));
    assert_eq!(fixture.run(None).await.unwrap(), TOTAL as i64);
    assert!(std::fs::read(fixture.dest()).unwrap() == content);
    fixture.finish().await;
}

#[tokio::test]
async fn a_complete_file_left_unconfirmed_is_confirmed_without_downloading_again() {
    let content = content(9);
    let fixture = Fixture::new(content.clone()).await;
    let half = TOTAL as i64 / 2;
    let db = &fixture.db;
    db.insert_segments(TASK, &[(0, 0, half - 1), (1, half, TOTAL as i64 - 1)])
        .await
        .unwrap();
    db.mark_segment_from_peer(TASK, 1, &"00".repeat(32))
        .await
        .unwrap();
    db.flush_segments_progress(TASK, vec![(0, half), (1, TOTAL as i64 - half)])
        .await
        .unwrap();
    let earlier = SourceBytes {
        peer: 12_345,
        ..SourceBytes::default()
    };
    db.add_task_source_bytes(TASK, 0, earlier).await.unwrap();
    std::fs::write(fixture.dest(), &content).unwrap();
    let peer = FakePeer::new(content, Reads::Fail);
    assert_eq!(fixture.run(Some(&peer)).await.unwrap(), TOTAL as i64);
    assert_eq!(peer.verified.load(Ordering::SeqCst), 12_345);
    assert!(db.peer_segments(TASK).await.unwrap().is_empty());
    let query = peer.query.lock().unwrap().take().unwrap();
    assert_eq!(query.route[0].url, fixture.url);
    fixture.finish().await;
}

#[test]
fn a_claim_takes_the_tail_and_leaves_the_holder_at_least_half() {
    const MIB: i64 = 1024 * 1024;
    let segment = |index, start_byte, end_byte, state| LiveSegment {
        index,
        start_byte,
        end_byte,
        downloaded_bytes: 0,
        state,
        rate_bps: None,
    };
    let mut segments = BTreeMap::from([
        (0, segment(0, 0, 3 * MIB - 1, SegState::Active)),
        (1, segment(1, 3 * MIB, 13 * MIB - 1, SegState::External)),
    ]);
    let mut next = 2;
    assert_eq!(claim_tail(&mut segments, &mut next, Some(0)), None);
    assert_eq!(claim_tail(&mut segments, &mut next, None), Some((2, 0)));
    assert_eq!(segments[&0].end_byte + 1, segments[&2].start_byte);
    assert_eq!(segments[&2].end_byte, 3 * MIB - 1);
    assert_eq!(segments[&2].state, SegState::External);
    // 剩下 1.5 MB，不值得再切；对端已持有的分段也不会被切。
    assert_eq!(claim_tail(&mut segments, &mut next, None), None);
    assert_eq!(next, 3);
}

#[tokio::test]
async fn data_of_another_file_left_by_an_earlier_run_is_replaced_without_a_verdict() {
    let content = content(11);
    let fixture = Fixture::new(content.clone()).await;
    let half = TOTAL as i64 / 2;
    let db = &fixture.db;
    db.insert_segments(TASK, &[(0, 0, half - 1), (1, half, TOTAL as i64 - 1)])
        .await
        .unwrap();
    db.mark_segment_from_peer(TASK, 1, &"11".repeat(32))
        .await
        .unwrap();
    db.flush_segments_progress(TASK, vec![(0, half), (1, TOTAL as i64 - half)])
        .await
        .unwrap();
    std::fs::write(fixture.dest(), vec![0; TOTAL]).unwrap();
    let peer = FakePeer::new(content, Reads::Work);
    peer.verified.store(u64::MAX, Ordering::SeqCst);
    let outcome = fixture.run(Some(&peer)).await;
    assert!(matches!(
        outcome,
        Err(DownloadError::PeerContentRejected { .. })
    ));
    assert_eq!(peer.verified.load(Ordering::SeqCst), u64::MAX, "no verdict");
    assert!(db.peer_segments(TASK).await.unwrap().is_empty());
    fixture.finish().await;
}
