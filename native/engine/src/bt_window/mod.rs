//! 有界窗口 BT 取数（离线下载节点专用，`bt-window` feature）。
//!
//! 节点磁盘只是窗口：驱动方只打开窗口里的 piece，校验通过的字节按「文件 + 上传分片」落进暂存文件，
//! 分片凑齐就能直接上传，传完即删；不上传的字节（与要上传的分片同处一个 piece 的邻居文件 / 已有分片）
//! 只在该 piece 校验前暂存。会话不做种，已删除的数据不会再被读到。
//!
//! - [`geometry`]：文件、piece、分片三者的对应关系（纯计算）；
//! - [`WindowSession`] / [`WindowTorrent`]：独立 librqbit 会话与其中的窗口种子；
//! - 存储实现见 `storage`（[`FileRoute`] 决定每个文件怎么落盘）。

pub mod geometry;
mod session;
mod storage;

pub use session::{
    AdmitFn, ParsedTorrent, ResolvedMagnet, WindowAddSpec, WindowError, WindowSession,
    WindowSessionOptions, WindowStatus, WindowTorrent, parse_torrent,
};
pub use storage::FileRoute;
