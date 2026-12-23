//! 插件拦截器对下载协议暴露的接口。

use std::sync::Arc;

/// 本次运行的只读网络信息与有效 UA。
#[derive(Debug, Clone, Default)]
pub struct RunMeta {
    pub proxy_url: String,
    pub ignore_tls_errors: bool,
    /// 任务 / 队列 / 全局解析出的 UA（请求头未显式携带 UA 时生效的值）。
    pub user_agent: String,
}

/// 拦截阶段。线协议名见 [`STAGE_NAMES`]（与 [`InterceptStage::as_str`] 同序）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InterceptStage {
    Prepare,
    Probed,
    Refresh,
    SelectVariant,
    SelectPeriod,
    Segments,
    LiveSegments,
    Remux,
    Finalize,
    Failed,
}

/// 全部阶段的线协议名，manifest 校验与 SDK 共用此顺序。
pub const STAGE_NAMES: [&str; 10] = [
    "prepare",
    "probed",
    "refresh",
    "selectVariant",
    "selectPeriod",
    "segments",
    "liveSegments",
    "remux",
    "finalize",
    "failed",
];

impl InterceptStage {
    const ALL: [InterceptStage; 10] = [
        InterceptStage::Prepare,
        InterceptStage::Probed,
        InterceptStage::Refresh,
        InterceptStage::SelectVariant,
        InterceptStage::SelectPeriod,
        InterceptStage::Segments,
        InterceptStage::LiveSegments,
        InterceptStage::Remux,
        InterceptStage::Finalize,
        InterceptStage::Failed,
    ];

    /// 线协议名。
    pub fn as_str(self) -> &'static str {
        match self {
            InterceptStage::Prepare => STAGE_NAMES[0],
            InterceptStage::Probed => STAGE_NAMES[1],
            InterceptStage::Refresh => STAGE_NAMES[2],
            InterceptStage::SelectVariant => STAGE_NAMES[3],
            InterceptStage::SelectPeriod => STAGE_NAMES[4],
            InterceptStage::Segments => STAGE_NAMES[5],
            InterceptStage::LiveSegments => STAGE_NAMES[6],
            InterceptStage::Remux => STAGE_NAMES[7],
            InterceptStage::Finalize => STAGE_NAMES[8],
            InterceptStage::Failed => STAGE_NAMES[9],
        }
    }

    /// 由线协议名解析；未知名返回 `None`。
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == name)
    }
}

/// 一个参与本任务的拦截插件（起跑时已按 URL 匹配好）。
#[derive(Debug, Clone)]
pub struct InterceptorEntry {
    pub identity: String,
    pub stages: Vec<InterceptStage>,
    /// `onFailure: "fail"`：插件出错即让任务失败；否则记录活动后忽略。
    pub fail_task: bool,
    /// 插件持有 `ffmpeg` 权限：`remux` 阶段声明式 `ffmpegArgs` 只对它放行。
    pub ffmpeg_permitted: bool,
}

/// 任务当前出口：拦截阶段里插件的 `flux.fetch` / yt-dlp 未命中站点规则时走它，使插件
/// 请求（如 Refresh 刷新签名直链）与下载同出口。
#[derive(Debug, Clone)]
pub struct TaskEgressView {
    /// 具体出口（`None` / `Manual` 模式）。
    pub proxy: crate::proxy_config::ProxyConfig,
    /// 出口来自显式设定（任务自带代理 / 站点规则 / 走代理）：yt-dlp 强制注入 `--proxy`。
    pub explicit: bool,
    /// 站点规则；任务自带代理时为 `None`。
    pub rules: Option<Arc<crate::proxy_config::rules::ProxyRuleSet>>,
}

/// Host-selected filesystem scope for a file-based interceptor.
#[derive(Clone, Debug)]
pub enum FileScope {
    Directory(std::path::PathBuf),
    Remux(Arc<crate::media_plan::RemuxWorkspace>),
}

impl From<std::path::PathBuf> for FileScope {
    fn from(path: std::path::PathBuf) -> Self {
        Self::Directory(path)
    }
}

/// 引擎调用插件拦截器的唯一入口。
#[async_trait::async_trait]
pub trait TaskInterceptor: Send + Sync {
    /// 参与本任务的插件，identity 升序。
    fn entries(&self) -> &[InterceptorEntry];
    /// 任务持久化的原始 URL。
    fn source_url(&self) -> &str;
    /// Whether an enabled archive callback is available.
    fn has_archivers(&self) -> bool {
        false
    }
    /// Resolve relative archive directory components using source metadata and group context.
    async fn archive_directories(
        &self,
        _context: crate::model::ArchiveContext,
    ) -> Result<Option<crate::model::ArchiveDirectories>, String> {
        Ok(None)
    }
    /// 任务当前出口变化（见 [`sync_egress`]）；之后的调用按它选插件请求出口。未同步过的
    /// 拦截器（元数据探测、失败阶段）按全局规则 + 全局模式。
    fn set_egress(&self, _egress: TaskEgressView) {}
    /// 调用 `identity` 的 `intercept(ctx)`；`Ok(None)` = 插件不做改动。
    /// 调用方丢弃返回的 future 即中止插件侧执行。
    async fn call(
        &self,
        identity: &str,
        stage: InterceptStage,
        arg_json: String,
        file_root: Option<FileScope>,
    ) -> Result<Option<String>, String>;
}

/// 插件要求中止任务（`onFailure: "fail"` 的出错、或 `fail` 返回值）。
#[derive(Debug, Clone)]
pub struct InterceptAbort {
    pub identity: String,
    pub stage: InterceptStage,
    pub message: String,
}

impl std::fmt::Display for InterceptAbort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "[插件] {}（{}）：{}",
            self.identity,
            self.stage.as_str(),
            self.message
        )
    }
}
