//! 阻塞 FTP 会话的中断。
//!
//! suppaftp 的读写都在 blocking 线程里，只靠标志要等读超时（数据 30 秒、控制 60 秒）
//! 才会退出。这里登记 socket 的句柄副本，取消时 `shutdown(Both)` 让阻塞读立刻返回。
//!
//! 约束：
//! - Unix 上被 shutdown 的读返回 `Ok(0)`，与正常 EOF 无法区分：读循环遇到 EOF 后必须
//!   先查 [`SocketRegistry::is_interrupted`]，再当作传输结束。
//! - suppaftp 6.3 在多行应答（`220-…`）中途读到 EOF 会无限空转。控制连接只在单行应答
//!   阶段（SIZE / MDTM / REST / PASV / EPSV / RETR、数据传输中）登记；欢迎语、登录、
//!   226、221 都可能是多行，期间不登记，靠读超时退出。
//! - 因此取消后 worker 可能还要等到超时才退出，异步侧不等它。前提是 worker 只碰自己的
//!   socket 和数据块通道，不碰文件、数据库与进度通道。

use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::task::{JoinError, JoinHandle};
use tokio_util::sync::CancellationToken;

use crate::error::DownloadError;

/// socket 已关闭的 worker 在此时限内必然退出；超过则说明它处在不可中断的阶段。
const EXIT_GRACE: Duration = Duration::from_millis(500);

#[derive(Default)]
struct State {
    interrupted: bool,
    control: Option<TcpStream>,
    data: Option<TcpStream>,
}

#[derive(Clone, Default)]
struct Shared(Arc<Mutex<State>>);

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// 异步一侧。丢弃即中断，调用方的 future 被取消时 worker 不会滞留在可中断的读上。
pub(super) struct Interrupter(Shared);

/// blocking 线程一侧，随 worker 闭包移动。丢弃即撤销登记，不留句柄副本。
pub(super) struct SocketRegistry(Shared);

pub(super) fn interrupt_pair() -> (Interrupter, SocketRegistry) {
    let shared = Shared::default();
    (Interrupter(shared.clone()), SocketRegistry(shared))
}

impl Interrupter {
    pub(super) fn interrupt(&self) {
        let mut state = self.0.lock();
        // 标志与句柄在同一把锁内更新：之后才登记的 socket 由 `register` 负责关闭。
        state.interrupted = true;
        for socket in [state.data.take(), state.control.take()]
            .into_iter()
            .flatten()
        {
            shut_down(&socket);
        }
    }

    fn is_interrupted(&self) -> bool {
        self.0.lock().interrupted
    }

    /// 等待 worker 退出；`token` 取消时中断它。`None` 表示 worker 处在不可中断的阶段，
    /// 已放手让它自行超时退出。
    pub(super) async fn join<T>(
        &self,
        mut worker: JoinHandle<T>,
        token: &CancellationToken,
    ) -> Option<Result<T, JoinError>> {
        if !self.is_interrupted() {
            tokio::select! {
                result = &mut worker => return Some(result),
                _ = token.cancelled() => self.interrupt(),
            }
        }
        match tokio::time::timeout(EXIT_GRACE, worker).await {
            Ok(result) => Some(result),
            Err(_) => {
                tracing::debug!("FTP worker left to exit on its own control timeout");
                None
            }
        }
    }

    /// [`Self::join`] 的下载 worker 版本：中断之后的错误都是中断的结果，统一为 `Cancelled`。
    pub(super) async fn join_reader(
        &self,
        reader: JoinHandle<Result<(), DownloadError>>,
        token: &CancellationToken,
    ) -> Result<(), DownloadError> {
        let result = match self.join(reader, token).await {
            Some(Ok(result)) => result,
            Some(Err(e)) => {
                return Err(DownloadError::Other(format!(
                    "FTP reader join error: {e:#}"
                )));
            }
            None => return Err(DownloadError::Cancelled),
        };
        match result {
            Err(error) if self.is_interrupted() => {
                tracing::debug!(%error, "FTP reader stopped by cancellation");
                Err(DownloadError::Cancelled)
            }
            other => other,
        }
    }
}

impl Drop for Interrupter {
    fn drop(&mut self) {
        self.interrupt();
    }
}

impl SocketRegistry {
    pub(super) fn is_interrupted(&self) -> bool {
        self.0.lock().interrupted
    }

    pub(super) fn ensure_active(&self) -> Result<(), DownloadError> {
        if self.is_interrupted() {
            return Err(DownloadError::Cancelled);
        }
        Ok(())
    }

    /// 进入单行应答阶段：登记控制连接，替换上一条。中断已发生时立即关闭并返回 `Cancelled`。
    pub(super) fn register_control(&self, socket: &TcpStream) -> Result<(), DownloadError> {
        self.register(socket, |state| &mut state.control)
    }

    /// 登记数据连接。中断已发生时立即关闭并返回 `Cancelled`。
    pub(super) fn register_data(&self, socket: &TcpStream) -> Result<(), DownloadError> {
        self.register(socket, |state| &mut state.data)
    }

    fn register(
        &self,
        socket: &TcpStream,
        slot: impl FnOnce(&mut State) -> &mut Option<TcpStream>,
    ) -> Result<(), DownloadError> {
        let mut state = self.0.lock();
        if state.interrupted {
            shut_down(socket);
            return Err(DownloadError::Cancelled);
        }
        // Windows：`connect_timeout` 刚返回时，系统缓存的连接状态可能还没更新，此时复制的句柄
        // 会一直停在「未连接」，shutdown 返回 NotConnected 而不关闭连接。先在原句柄上查询对端
        // 地址使状态更新；在副本上查询或重试都无效。
        if let Err(error) = socket.peer_addr() {
            tracing::debug!(%error, "FTP peer disconnected before its socket was registered");
        }
        *slot(&mut state) = Some(socket.try_clone()?);
        Ok(())
    }

    /// 撤销两条连接的登记，读取 226 / 221 之前必须调用：
    /// - 应答可能是多行，此后控制连接不得再被 shutdown；
    /// - 数据句柄的副本仍在时服务器收不到 FIN，会继续发送而不回应答。
    ///
    /// 中断已发生时返回 `Cancelled`，控制连接已关闭，不得再从中读应答。
    pub(super) fn release(&self) -> Result<(), DownloadError> {
        let mut state = self.0.lock();
        if state.interrupted {
            return Err(DownloadError::Cancelled);
        }
        state.control = None;
        state.data = None;
        Ok(())
    }

    /// 中断引发的失败不是故障，不进警告日志。
    pub(super) fn report_unless_interrupted(
        &self,
        component: &'static str,
        operation: &'static str,
        error: &(dyn std::error::Error + 'static),
    ) {
        if self.is_interrupted() {
            tracing::debug!(%error, component, operation, "FTP step stopped by cancellation");
        } else {
            crate::logger::report_warning(component, operation, error);
        }
    }
}

impl Drop for SocketRegistry {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.control = None;
        state.data = None;
    }
}

fn shut_down(socket: &TcpStream) {
    // 对端已先断开时返回 NotConnected；此时读本就不会阻塞。
    if let Err(error) = socket.shutdown(Shutdown::Both) {
        tracing::debug!(%error, "FTP socket was already closed");
    }
}
