//! 会话总线异常时的宿主监听。总线地址按进程缓存，因此每个场景在子进程里跑
//! [`watch_in_child`]，连到测试自己的总线，不碰真实会话总线。

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gtk::gio;
use gtk::glib;
use gtk::glib::prelude::ToVariant;

use super::{HostWatch, WATCHER_NAME};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const CHILD_ENV: &str = "FLUXDOWN_TEST_HOST_WATCH";
const NO_BUS: &str = "host-watch: no bus";
const WATCHING: &str = "host-watch: watching";
const APPEARED: &str = "host-watch: appeared";
const GAVE_UP: &str = "host-watch: gave up";
/// 子进程等宿主出现的上限。
const CHILD_LIMIT: Duration = Duration::from_secs(10);
/// 总线卡顿的时长，比同步探测的 1 秒超时长。
const STALL: Duration = Duration::from_millis(2500);

/// 子进程入口；单独运行时什么也不做。
#[test]
fn watch_in_child() {
    if std::env::var_os(CHILD_ENV).is_none() {
        return;
    }
    let main_loop = glib::MainLoop::new(None, false);
    let quit = main_loop.clone();
    let watch = HostWatch::start_with(move || {
        println!("{APPEARED}");
        quit.quit();
    });
    if watch.is_none() {
        println!("{NO_BUS}");
        return;
    }
    println!("{WATCHING}");
    let quit = main_loop.clone();
    glib::timeout_add_local_once(CHILD_LIMIT, move || {
        println!("{GAVE_UP}");
        quit.quit();
    });
    main_loop.run();
}

/// 在子进程里监听 `address` 上的总线。
struct Watcher {
    child: Child,
    lines: std::io::Lines<BufReader<std::process::ChildStdout>>,
}

impl Watcher {
    fn spawn(address: &str) -> TestResult<Self> {
        let (_, module) = module_path!().split_once("::").ok_or("module path")?;
        let mut child = Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                &format!("{module}::watch_in_child"),
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .env("DBUS_SESSION_BUS_ADDRESS", address)
            .stdout(Stdio::piped())
            .spawn()?;
        let stdout = child.stdout.take().ok_or("child stdout")?;
        Ok(Self {
            child,
            lines: BufReader::new(stdout).lines(),
        })
    }

    /// 子进程的下一条状态；进程结束仍没有则报错并带上退出状态。
    fn next(&mut self) -> TestResult<String> {
        while let Some(line) = self.lines.next().transpose()? {
            // 测试框架可能把自己的输出接在同一行前面。
            if let Some(start) = line.find("host-watch: ") {
                return Ok(line[start..].to_owned());
            }
        }
        Err(format!("the watcher ended early: {}", self.child.wait()?).into())
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        stop(&mut self.child);
    }
}

fn stop(child: &mut Child) {
    if let Err(error) = child.kill() {
        eprintln!("test process could not be killed: {error}");
    }
    if let Err(error) = child.wait() {
        eprintln!("test process could not be reaped: {error}");
    }
}

/// 私有会话总线，释放时结束。
struct Bus {
    daemon: Child,
    dir: PathBuf,
    address: String,
}

impl Bus {
    fn start() -> TestResult<Self> {
        let dir = std::env::temp_dir().join(format!("fd-bus-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir)?;
        let address = format!("unix:path={}", dir.join("bus").display());
        let mut daemon = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--nopidfile", "--print-address"])
            .arg(format!("--address={address}"))
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|error| format!("these tests need dbus-daemon: {error}"))?;
        let stdout = daemon.stdout.take().ok_or("dbus-daemon stdout")?;
        let bus = Self {
            daemon,
            dir,
            address,
        };
        // 打印地址即已开始监听。
        if BufReader::new(stdout).lines().next().transpose()?.is_none() {
            return Err("dbus-daemon did not start".into());
        }
        Ok(bus)
    }

    fn socket(&self) -> PathBuf {
        self.dir.join("bus")
    }

    /// 像托盘宿主一样占用名字；返回的连接存活期间一直持有。
    fn own_host_name(&self) -> TestResult<gio::DBusConnection> {
        let connection = gio::DBusConnection::for_address_sync(
            &self.address,
            gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
                | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
            None,
            gio::Cancellable::NONE,
        )?;
        let reply = connection.call_sync(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "RequestName",
            Some(&(WATCHER_NAME, 0u32).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            gio::Cancellable::NONE,
        )?;
        // 1 = 已成为该名字的主要持有者。
        assert_eq!(reply.get::<(u32,)>(), Some((1,)));
        Ok(connection)
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        stop(&mut self.daemon);
        if let Err(error) = std::fs::remove_dir_all(&self.dir) {
            eprintln!("test bus directory removal failed: {error}");
        }
    }
}

/// 转发到 `bus` 的 socket；第一次看到 `NameHasOwner` 请求时停顿 [`STALL`] 再转发。
fn spawn_stalling_proxy(bus: PathBuf, listen: &Path) -> std::io::Result<Arc<AtomicBool>> {
    let listener = UnixListener::bind(listen)?;
    let stalled = Arc::new(AtomicBool::new(false));
    let seen = stalled.clone();
    std::thread::spawn(move || {
        for client in listener.incoming().map_while(Result::ok) {
            let seen = seen.clone();
            let bus = bus.clone();
            std::thread::spawn(move || {
                if let Err(error) = relay(client, &bus, &seen) {
                    eprintln!("test bus proxy connection ended: {error}");
                }
            });
        }
    });
    Ok(stalled)
}

fn relay(mut client: UnixStream, bus: &Path, stalled: &AtomicBool) -> std::io::Result<()> {
    let mut server = UnixStream::connect(bus)?;
    let mut replies = server.try_clone()?;
    let mut back = client.try_clone()?;
    std::thread::spawn(move || {
        if let Err(error) = std::io::copy(&mut replies, &mut back) {
            eprintln!("test bus proxy reply stream ended: {error}");
        }
    });
    let mut buffer = [0u8; 4096];
    loop {
        let read = client.read(&mut buffer)?;
        if read == 0 {
            return server.shutdown(std::net::Shutdown::Both);
        }
        let probe = b"NameHasOwner";
        if buffer[..read]
            .windows(probe.len())
            .any(|window| window == probe)
            && !stalled.swap(true, Ordering::SeqCst)
        {
            std::thread::sleep(STALL);
        }
        server.write_all(&buffer[..read])?;
    }
}

/// 会话总线连不上（X11 容器、精简窗口管理器）：不监听，进程照常运行。
#[test]
fn unreachable_session_bus_is_survived() -> TestResult {
    let mut watcher = Watcher::spawn("unix:path=/nonexistent/fluxdown-test-bus")?;
    assert_eq!(watcher.next()?, NO_BUS);
    assert!(watcher.child.wait()?.success());
    Ok(())
}

/// 开始监听之后才出现的宿主会被通知。
#[test]
fn late_host_is_reported() -> TestResult {
    let bus = Bus::start()?;
    let mut watcher = Watcher::spawn(&bus.address)?;
    assert_eq!(watcher.next()?, WATCHING);
    let _host = bus.own_host_name()?;
    assert_eq!(watcher.next()?, APPEARED);
    Ok(())
}

/// 宿主早已在总线上，但总线卡顿得比同步探测的超时还久：恢复后仍会通知，开始监听也不被拖住。
#[test]
fn host_is_reported_after_the_bus_stalls() -> TestResult {
    let bus = Bus::start()?;
    let _host = bus.own_host_name()?;
    let listen = bus.dir.join("proxy");
    let stalled = spawn_stalling_proxy(bus.socket(), &listen)?;
    let mut watcher = Watcher::spawn(&format!("unix:path={}", listen.display()))?;
    assert_eq!(watcher.next()?, WATCHING);
    assert_eq!(watcher.next()?, APPEARED);
    assert!(stalled.load(Ordering::SeqCst), "the bus never stalled");
    Ok(())
}
