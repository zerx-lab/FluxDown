//! 取消必须中断正在阻塞的 FTP 读，而不是等 30 秒数据超时或 60 秒控制超时。

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio_util::sync::CancellationToken;

use super::cancel::interrupt_pair;
use super::{DownloadError, FtpUrl};
use crate::db::Db;
use crate::proxy_config::{ProxyConfig, ProxyMode, ProxyType};
use crate::speed_limiter::SpeedLimiter;
use crate::transfer_activity::TransferTracker;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const CANCEL_LIMIT: Duration = Duration::from_secs(2);
const TASK: &str = "cancel-task";
/// 假服务器每次 RETR 发出的字节数。
const BODY: usize = 1024;

/// 假服务器停住的位置。
#[derive(Clone, Copy, Debug, PartialEq)]
enum Stall {
    /// 连接后一个字节也不发。
    Welcome,
    /// 多行欢迎语只发第一行。
    PartialWelcome,
    /// 收到该命令后不回应答。
    Command(&'static str),
    /// 发完 [`BODY`] 字节后停住，直到客户端关闭数据连接。
    Data,
    /// 数据正常结束，但不回 226。
    FinalReply,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Event {
    Stalled,
    ControlClosed,
    DataClosed,
}

struct FakeFtp {
    port: u16,
    events: UnboundedReceiver<Event>,
}

impl FakeFtp {
    fn spawn(stall: Stall, refuse_pasv: bool) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        let (tx, events) = mpsc::unbounded_channel();
        std::thread::spawn(move || {
            for control in listener.incoming().map_while(Result::ok) {
                let tx = tx.clone();
                std::thread::spawn(move || {
                    if let Err(error) = serve(&control, stall, refuse_pasv, &tx) {
                        tracing::debug!(%error, "test FTP client closed connection");
                    }
                    emit(&tx, Event::ControlClosed);
                });
            }
        });
        Ok(Self { port, events })
    }

    async fn wait_for(&mut self, wanted: Event) -> TestResult {
        let found = tokio::time::timeout(CANCEL_LIMIT, async {
            while let Some(event) = self.events.recv().await {
                if event == wanted {
                    return true;
                }
            }
            false
        })
        .await;
        match found {
            Ok(true) => Ok(()),
            _ => Err(format!("test FTP server never reported {wanted:?}").into()),
        }
    }

    /// 客户端没有关闭控制连接：worker 仍阻塞在读上。空转要求读到 EOF，此时不可能发生。
    async fn control_stays_open(&mut self) -> bool {
        let closed = tokio::time::timeout(Duration::from_millis(300), async {
            while let Some(event) = self.events.recv().await {
                if event == Event::ControlClosed {
                    return;
                }
            }
        })
        .await;
        closed.is_err()
    }
}

fn emit(tx: &UnboundedSender<Event>, event: Event) {
    if tx.send(event).is_err() {
        tracing::debug!("test finished before the FTP server");
    }
}

/// 处理一条控制连接，直到客户端关闭它。
fn serve(
    mut control: &TcpStream,
    stall: Stall,
    refuse_pasv: bool,
    tx: &UnboundedSender<Event>,
) -> std::io::Result<()> {
    let mut lines = BufReader::new(control.try_clone()?).lines();
    let mut data_listener = None;
    match stall {
        Stall::Welcome => emit(tx, Event::Stalled),
        Stall::PartialWelcome => {
            control.write_all(b"220-first line\r\n")?;
            emit(tx, Event::Stalled);
        }
        _ => control.write_all(b"220 ready\r\n")?,
    }
    while let Some(line) = lines.next().transpose()? {
        let verb = line.split_whitespace().next().unwrap_or("");
        if matches!(stall, Stall::Command(name) if name == verb) {
            emit(tx, Event::Stalled);
            continue;
        }
        let reply = match verb {
            "USER" => "331 need password\r\n".to_owned(),
            "PASS" => "230 logged in\r\n".to_owned(),
            "TYPE" => "200 binary\r\n".to_owned(),
            "SIZE" => format!("213 {BODY}\r\n"),
            "REST" => "350 restarting\r\n".to_owned(),
            "PASV" if refuse_pasv => "502 PASV not implemented\r\n".to_owned(),
            "PASV" | "EPSV" => {
                let listener = TcpListener::bind(("127.0.0.1", 0))?;
                let port = listener.local_addr()?.port();
                data_listener = Some(listener);
                if verb == "PASV" {
                    format!("227 Passive (127,0,0,1,{},{})\r\n", port >> 8, port & 0xff)
                } else {
                    format!("229 Extended Passive (|||{port}|)\r\n")
                }
            }
            "RETR" => {
                control.write_all(b"150 opening data connection\r\n")?;
                if let Some(listener) = data_listener.take() {
                    send_body(&listener.accept()?.0, stall, tx)?;
                }
                if stall == Stall::FinalReply {
                    emit(tx, Event::Stalled);
                    continue;
                }
                "226 transfer complete\r\n".to_owned()
            }
            "QUIT" => return control.write_all(b"221 bye\r\n"),
            _ => "502 not implemented\r\n".to_owned(),
        };
        control.write_all(reply.as_bytes())?;
    }
    Ok(())
}

fn send_body(
    mut data: &TcpStream,
    stall: Stall,
    tx: &UnboundedSender<Event>,
) -> std::io::Result<()> {
    data.write_all(&[7u8; BODY])?;
    if stall == Stall::Data {
        emit(tx, Event::Stalled);
        // 客户端直接关闭时可能以 RST 结束，两种结果都表示连接已关闭。
        if let Err(error) = data.read(&mut [0u8; 1]) {
            tracing::debug!(%error, "test FTP client reset the data connection");
        }
        emit(tx, Event::DataClosed);
    }
    if stall == Stall::FinalReply {
        // 等客户端也关闭数据连接：此时它已撤销登记，取消不再关闭控制连接。
        data.shutdown(std::net::Shutdown::Write)?;
        if let Err(error) = data.read(&mut [0u8; 1]) {
            tracing::debug!(%error, "test FTP client reset the data connection");
        }
    }
    Ok(())
}

/// 最小 SOCKS5 中继：无认证，忽略目标主机名，一律连本机的目标端口。
fn spawn_socks5_relay() -> std::io::Result<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    std::thread::spawn(move || {
        for client in listener.incoming().map_while(Result::ok) {
            std::thread::spawn(move || {
                if let Err(error) = relay_socks5(client) {
                    tracing::debug!(%error, "test SOCKS relay ended");
                }
            });
        }
    });
    Ok(port)
}

fn relay_socks5(mut client: TcpStream) -> std::io::Result<()> {
    let mut greeting = [0u8; 2];
    client.read_exact(&mut greeting)?;
    client.read_exact(&mut vec![0u8; usize::from(greeting[1])])?;
    client.write_all(&[5, 0])?;
    let mut request = [0u8; 4];
    client.read_exact(&mut request)?;
    let address_len = match request[3] {
        1 => 4,
        4 => 16,
        _ => {
            let mut len = [0u8; 1];
            client.read_exact(&mut len)?;
            usize::from(len[0])
        }
    };
    client.read_exact(&mut vec![0u8; address_len])?;
    let mut port = [0u8; 2];
    client.read_exact(&mut port)?;
    let upstream = TcpStream::connect(("127.0.0.1", u16::from_be_bytes(port)))?;
    client.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0])?;
    let (up_read, up_write) = (upstream.try_clone()?, upstream);
    let client_write = client.try_clone()?;
    let downlink = std::thread::spawn(move || pump(up_read, client_write));
    pump(client, up_write)?;
    downlink.join().unwrap_or(Ok(()))
}

fn pump(mut from: TcpStream, mut to: TcpStream) -> std::io::Result<()> {
    let copied = std::io::copy(&mut from, &mut to);
    // 一端以 RST 断开时也要把关闭传给另一端。
    let closed = to.shutdown(std::net::Shutdown::Write);
    copied?;
    closed
}

struct Fixture {
    dir: PathBuf,
    dest: PathBuf,
    db: Db,
    cancel: CancellationToken,
}

impl Fixture {
    async fn new(total: i64) -> TestResult<Self> {
        let dir =
            std::env::temp_dir().join(format!("fluxdown_ftp_cancel_{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&dir).await?;
        let db = Db::connect("sqlite::memory:").await?;
        db.insert_task(TASK, "ftp://localhost/f", "f", "", 1, total, "", "", "", 1)
            .await?;
        Ok(Self {
            dest: dir.join("f.fdownloading"),
            dir,
            db,
            cancel: CancellationToken::new(),
        })
    }

    async fn single(&self, url: &FtpUrl, total: i64, proxy: &ProxyConfig) -> DownloadResult {
        let (tx, _rx) = mpsc::channel(64);
        super::ftp_download_single(
            TASK,
            url,
            &self.dest,
            total,
            true,
            &self.db,
            &tx.clone().into(),
            &self.cancel,
            &SpeedLimiter::new(0),
            proxy,
            &TransferTracker::new(),
        )
        .await
    }

    async fn segmented(&self, url: &FtpUrl, total: i64, segments: i32) -> DownloadResult {
        let (tx, _rx) = mpsc::channel(64);
        let sink: Arc<dyn crate::events::EventSink> = Arc::new(crate::NoopSink);
        super::ftp_download_multi_segment(
            TASK,
            url,
            &self.dest,
            total,
            segments,
            &self.db,
            &tx.clone().into(),
            &self.cancel,
            &SpeedLimiter::new(0),
            &ProxyConfig::default(),
            &TransferTracker::new(),
            &sink,
            1,
            4,
        )
        .await
    }

    async fn stored_progress(&self) -> TestResult<i64> {
        let task = self.db.load_task_by_id(TASK).await?.ok_or("missing task")?;
        Ok(task.downloaded_bytes)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.dir) {
            tracing::debug!(%error, "test directory cleanup failed");
        }
    }
}

type DownloadResult = Result<(), DownloadError>;

fn ftp_url(host: &str, port: u16) -> FtpUrl {
    FtpUrl {
        host: host.to_owned(),
        port,
        username: "u".to_owned(),
        password: "p".to_owned(),
        path: "/f".to_owned(),
    }
}

/// 不可中断阶段会留下等待超时的 blocking 线程；`shutdown_background` 不等它。
fn run(test: impl Future<Output = TestResult>) -> TestResult {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(test);
    runtime.shutdown_background();
    result
}

/// 驱动 `work` 直到服务器停住 `stalls` 次且 `ready` 成立，然后取消；
/// 返回值必须在 [`CANCEL_LIMIT`] 内产生。
async fn cancel_when_stalled<T>(
    work: impl Future<Output = T>,
    server: &mut FakeFtp,
    stalls: usize,
    cancel: &CancellationToken,
    ready: impl Fn() -> bool,
) -> TestResult<T> {
    tokio::pin!(work);
    tokio::select! {
        _ = &mut work => return Err("work ended before the server stalled".into()),
        stalled = async {
            for _ in 0..stalls {
                server.wait_for(Event::Stalled).await?;
            }
            while !ready() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            TestResult::Ok(())
        } => stalled?,
    }
    cancel.cancel();
    Ok(tokio::time::timeout(CANCEL_LIMIT, work).await?)
}

fn assert_cancelled(result: &DownloadResult) {
    assert!(
        matches!(result, Err(DownloadError::Cancelled)),
        "{result:?}"
    );
}

/// 停在控制连接的某一步时取消单流下载，返回夹具供进一步断言。
async fn cancel_single_at(stall: Stall, refuse_pasv: bool) -> TestResult<(Fixture, FakeFtp)> {
    let mut server = FakeFtp::spawn(stall, refuse_pasv)?;
    let fixture = Fixture::new(4096).await?;
    let url = ftp_url("127.0.0.1", server.port);
    let proxy = ProxyConfig::default();
    let result = cancel_when_stalled(
        fixture.single(&url, 4096, &proxy),
        &mut server,
        1,
        &fixture.cancel,
        || true,
    )
    .await?;
    assert_cancelled(&result);
    Ok((fixture, server))
}

#[test]
fn single_stream_cancel_interrupts_a_stalled_body_and_keeps_the_prefix() -> TestResult {
    run(async {
        let mut server = FakeFtp::spawn(Stall::Data, false)?;
        let fixture = Fixture::new(4096).await?;
        let url = ftp_url("127.0.0.1", server.port);
        let proxy = ProxyConfig::default();
        let result = cancel_when_stalled(
            fixture.single(&url, 4096, &proxy),
            &mut server,
            1,
            &fixture.cancel,
            || fixture.dest.exists(),
        )
        .await?;
        assert_cancelled(&result);
        server.wait_for(Event::DataClosed).await?;
        let kept = tokio::fs::read(&fixture.dest).await?;
        assert!(!kept.is_empty() && kept.iter().all(|byte| *byte == 7));
        assert_eq!(fixture.stored_progress().await?, kept.len() as i64);
        Ok(())
    })
}

#[test]
fn segmented_cancel_interrupts_every_stalled_segment() -> TestResult {
    run(async {
        let mut server = FakeFtp::spawn(Stall::Data, false)?;
        let fixture = Fixture::new(8192).await?;
        let url = ftp_url("127.0.0.1", server.port);
        let result = cancel_when_stalled(
            fixture.segmented(&url, 8192, 2),
            &mut server,
            2,
            &fixture.cancel,
            || true,
        )
        .await?;
        assert_cancelled(&result);
        server.wait_for(Event::DataClosed).await?;
        server.wait_for(Event::DataClosed).await
    })
}

#[test]
fn cancel_interrupts_a_stalled_body_behind_a_socks5_proxy() -> TestResult {
    run(async {
        let mut server = FakeFtp::spawn(Stall::Data, false)?;
        let fixture = Fixture::new(4096).await?;
        let proxy = ProxyConfig {
            mode: ProxyMode::Manual,
            proxy_type: ProxyType::Socks5,
            host: "127.0.0.1".to_owned(),
            port: spawn_socks5_relay()?,
            ..ProxyConfig::default()
        };
        // 该主机名只有中继能“解析”，连上即证明走了代理。
        let url = ftp_url("ftp.invalid", server.port);
        let result = cancel_when_stalled(
            fixture.single(&url, 4096, &proxy),
            &mut server,
            1,
            &fixture.cancel,
            || true,
        )
        .await?;
        assert_cancelled(&result);
        server.wait_for(Event::DataClosed).await
    })
}

#[test]
fn cancel_closes_the_control_connection_while_it_waits_for_a_single_line_reply() -> TestResult {
    for verb in ["PASV", "RETR"] {
        run(async {
            let (_fixture, mut server) = cancel_single_at(Stall::Command(verb), false).await?;
            server.wait_for(Event::ControlClosed).await
        })?;
    }
    Ok(())
}

#[test]
fn cancel_reaches_the_connection_opened_by_the_epsv_fallback() -> TestResult {
    run(async {
        let (_fixture, mut server) = cancel_single_at(Stall::Command("EPSV"), true).await?;
        // 原控制连接在回退成功前一直保留，两条都必须关闭。
        server.wait_for(Event::ControlClosed).await?;
        server.wait_for(Event::ControlClosed).await
    })
}

#[test]
fn cancel_returns_without_closing_control_where_replies_may_be_multi_line() -> TestResult {
    // 停点由客户端的动作触发：收到停点时客户端必然已在读。
    run(async {
        let (_fixture, mut server) = cancel_single_at(Stall::FinalReply, false).await?;
        if server.control_stays_open().await {
            return Ok(());
        }
        Err("control connection must stay open while waiting for the final reply".into())
    })
}

/// 欢迎语与登录应答可能有多行：取消不打断正在读它们的连接。
///
/// 停在欢迎语时服务器看不到客户端是否已开始读，取消可能赶在读之前，此时连接函数返回
/// `Cancelled` 并正常关闭连接，换一条连接重试；其他结果都是读被错误打断。
#[test]
fn cancel_never_interrupts_the_welcome_or_login_reply() -> TestResult {
    for stall in [
        Stall::Welcome,
        Stall::PartialWelcome,
        Stall::Command("PASS"),
    ] {
        run(async {
            for _ in 0..200 {
                let mut server = FakeFtp::spawn(stall, false)?;
                let url = ftp_url("127.0.0.1", server.port);
                let (interrupter, sockets) = interrupt_pair();
                let mut worker = tokio::task::spawn_blocking(move || {
                    super::ftp_connect_sync(&url, None, false, &sockets).map(|_| ())
                });
                server.wait_for(Event::Stalled).await?;
                interrupter.interrupt();
                match tokio::time::timeout(Duration::from_millis(300), &mut worker).await {
                    // 多行应答读到 EOF 会空转而不返回，因此还要看服务器一侧。
                    Err(_) if server.control_stays_open().await => return Ok(()),
                    Err(_) => return Err(format!("control closed at {stall:?}").into()),
                    Ok(Ok(Err(DownloadError::Cancelled))) => {}
                    Ok(other) => {
                        return Err(format!("read interrupted at {stall:?}: {other:?}").into());
                    }
                }
            }
            Err(format!("cancel always beat the read at {stall:?}").into())
        })?;
    }
    Ok(())
}

#[test]
fn cancel_interrupts_both_probes() -> TestResult {
    run(async {
        let proxy = ProxyConfig::default();

        let mut server = FakeFtp::spawn(Stall::Command("RETR"), false)?;
        let cancel = CancellationToken::new();
        let url = ftp_url("127.0.0.1", server.port);
        let verdict = cancel_when_stalled(
            super::verify_ftp_rest_honoured(&url, &proxy, 4096, &cancel),
            &mut server,
            1,
            &cancel,
            || true,
        )
        .await?;
        assert_eq!(verdict, None);
        server.wait_for(Event::ControlClosed).await?;

        let mut server = FakeFtp::spawn(Stall::Data, false)?;
        let cancel = CancellationToken::new();
        let url = format!("ftp://u:p@127.0.0.1:{}/f", server.port);
        let rate = cancel_when_stalled(
            super::probe_ftp_bandwidth(&url, &cancel, &proxy),
            &mut server,
            1,
            &cancel,
            || true,
        )
        .await?;
        assert_eq!(rate, None);
        server.wait_for(Event::DataClosed).await
    })
}

#[test]
fn dropping_the_info_probe_closes_its_control_connection() -> TestResult {
    run(async {
        let mut server = FakeFtp::spawn(Stall::Command("SIZE"), false)?;
        let url = format!("ftp://u:p@127.0.0.1:{}/f", server.port);
        let proxy = ProxyConfig::default();
        tokio::select! {
            _ = super::resolve_ftp_file_info(&url, &proxy, false, false) => {
                return Err("probe ended before the server stalled".into());
            }
            stalled = server.wait_for(Event::Stalled) => stalled?,
        }
        server.wait_for(Event::ControlClosed).await
    })
}

/// 段读满后要靠关闭数据连接换来 226；登记的句柄副本若未先撤销，服务器看不到关闭。
#[test]
fn finished_segment_leaves_no_registered_data_handle() -> TestResult {
    run(async {
        let mut server = FakeFtp::spawn(Stall::Data, false)?;
        let fixture = Fixture::new(BODY as i64).await?;
        let url = ftp_url("127.0.0.1", server.port);
        tokio::time::timeout(CANCEL_LIMIT, fixture.segmented(&url, BODY as i64, 1)).await??;
        server.wait_for(Event::DataClosed).await?;
        server.wait_for(Event::ControlClosed).await?;
        assert_eq!(tokio::fs::read(&fixture.dest).await?, [7u8; BODY]);
        Ok(())
    })
}

#[test]
fn socket_registered_after_the_interrupt_is_closed_at_once() -> TestResult {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let connect = || -> std::io::Result<(TcpStream, TcpStream)> {
        let client = TcpStream::connect(listener.local_addr()?)?;
        let (peer, _) = listener.accept()?;
        peer.set_read_timeout(Some(CANCEL_LIMIT))?;
        Ok((client, peer))
    };
    let (control, mut control_peer) = connect()?;
    let (data, mut data_peer) = connect()?;
    let (interrupter, sockets) = interrupt_pair();
    interrupter.interrupt();
    assert_cancelled(&sockets.register_control(&control));
    assert_cancelled(&sockets.register_data(&data));
    assert_eq!(control_peer.read(&mut [0u8; 1])?, 0);
    assert_eq!(data_peer.read(&mut [0u8; 1])?, 0);
    assert_cancelled(&sockets.release());
    Ok(())
}
