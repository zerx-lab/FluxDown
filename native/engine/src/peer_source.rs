//! 对端数据源端口：多段 HTTP 下载可以从其他用户的设备取回同一个文件的数据块。
//!
//! 引擎只定义接口，不依赖任何点对点协议；没有装配数据源时下载主链路不变。
//! 对端只是补充：读取失败、没有对端或整文件校验不过时，对应区间一律改由源站提供。

use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;

/// 一次多段下载的内容特征，数据源据此判断有没有同一个文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerQuery {
    pub task_id: String,
    /// 源站地址。能否用于查询（私有地址、带凭据的地址等）由数据源判断。
    pub url: String,
    pub total_bytes: u64,
    /// 源站响应的 `ETag`；未知为空。
    pub etag: String,
    /// 源站响应的 `Last-Modified`；未知为空。
    pub last_modified: String,
    /// 至今各次请求实际经过的全部地址，包括失败的；一定含有 `url`，次序不定。
    pub route: Vec<OriginHop>,
}

/// 取得源站数据时经过的一跳。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OriginHop {
    pub url: String,
    /// 实际连接的地址；`None` = 未知，数据源须按非公开处理。
    pub address: Option<IpAddr>,
}

/// 宿主装配的数据源。
#[async_trait]
pub trait PeerSource: Send + Sync {
    /// 查找同一个文件；`None` = 此刻没有。下载不等待它完成，期间隔一段时间会再问。
    /// 不一定会调用：很快下完或只用一个连接的下载不经过对端通道。
    async fn open(&self, query: PeerQuery) -> Option<Arc<dyn PeerFile>>;

    /// 全部字节已经就绪，文件随后改成最终的名字。`query` 含完成时为止的全部跳转，
    /// 比 [`Self::open`] 时的更全。`peer_bytes` 是写入过的对端字节数，含重启之前的。
    /// 跳转不完整或带凭据的下载不会通知。不得阻塞。
    fn completed(&self, query: PeerQuery, peer_bytes: u64);

    /// 任务已经成功结束，文件在 `path`。本来就有、被直接采用的文件不会通知。不得阻塞。
    fn finished(&self, task_id: &str, path: &Path);
}

/// 可以从对端读取的一个文件。丢弃最后一个引用即结束全部会话。
#[async_trait]
pub trait PeerFile: Send + Sync {
    /// 校验单位（字节）：读取的起点须是它的整数倍，长度也是，文件末尾除外。
    fn block_bytes(&self) -> u64;

    /// 这个文件的内容标识：相同即逐字节相同。
    fn content(&self) -> [u8; 32];

    /// 不会再有对端，例如本机换了网络；引擎可以重新 [`PeerSource::open`]。已经读到的仍可核对。
    fn is_closed(&self) -> bool;

    /// 此刻值得同时进行的读取数；没有可用对端时为 0，随对端增减变化。
    fn lanes(&self) -> usize;

    /// 读取 `[start, start + len)`。只返回已经按文件根哈希校验过的数据，长度恰为 `len`。
    /// 丢弃返回的 future 即取消读取。
    async fn read(&self, start: u64, len: u64) -> Result<PeerBlock, PeerReadError>;

    /// 完整文件是否与对端提供的是同一个。源站与对端的字节混在一个文件里，
    /// 只有它能发现两边其实是不同版本。`peer_bytes` 是这个下载写入过的对端字节数，含重启之前的。
    async fn verify(&self, path: &Path, peer_bytes: u64) -> std::io::Result<bool>;
}

/// 对端读取失败。引擎不区分原因，区间退回源站；停用违规对端由数据源负责。
#[derive(Debug, thiserror::Error)]
#[error("peer read failed: {0}")]
pub struct PeerReadError(pub String);

/// 一段已校验的数据。
pub struct PeerBlock {
    data: Bytes,
    written: Option<Box<dyn FnOnce() + Send>>,
}

impl PeerBlock {
    /// `written` 在数据写入文件之后调用一次，用于计入回执；写入失败则不调用。
    #[must_use]
    pub fn new(data: Bytes, written: impl FnOnce() + Send + 'static) -> Self {
        Self {
            data,
            written: Some(Box::new(written)),
        }
    }

    #[must_use]
    pub fn data(&self) -> &Bytes {
        &self.data
    }

    /// 数据已写入文件。只由写盘的一方调用。
    pub fn written(mut self) {
        if let Some(written) = self.written.take() {
            written();
        }
    }
}

impl std::fmt::Debug for PeerBlock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PeerBlock")
            .field("len", &self.data.len())
            .finish_non_exhaustive()
    }
}
