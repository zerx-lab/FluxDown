//! 会员下载凭据：官方 FluxCloud 上享有「下载 / 更新不限流量」（套餐能力 `downloadUnlimited`）的账号，
//! 更新包请求带 `Authorization: Bearer <访问令牌>`，官网据此豁免下载镜像的每 IP 配额与全站每日预算
//! （`website-v2/src/lib/download-member.ts`）。
//!
//! 只带给官方站点的原地址：插件改写的来源不带；官网 302 到 123 / OSS / GitHub 时 reqwest 跨主机跳转会剥掉
//! `Authorization`，令牌不会发给第三方。

use std::sync::Arc;

/// 套餐能力键（FluxCloud `entitlement.rs::download_unlimited`）。
pub(crate) const DOWNLOAD_UNLIMITED: &str = "downloadUnlimited";

/// 会员访问令牌来源（宿主的 FluxCloud 客户端）。
#[async_trait::async_trait]
pub trait MemberTokenSource: Send + Sync {
    /// 当前账号享有下载不限流量时返回可用的访问令牌；未登录、非会员、非官方云端返回 `None`。
    async fn member_token(&self) -> Option<String>;
}

type Provider = Arc<dyn Fn() -> Option<Arc<dyn MemberTokenSource>> + Send + Sync>;

/// 更新包下载附带的会员凭据；廉价可克隆。
#[derive(Clone)]
pub struct MemberCredentials {
    provider: Provider,
}

impl MemberCredentials {
    /// 来源固定（桌面 / headless agent 的云端客户端）。
    #[must_use]
    pub fn fixed(source: Arc<dyn MemberTokenSource>) -> Self {
        Self::dynamic(move || Some(Arc::clone(&source)))
    }

    /// 来源随宿主生命周期变化（原生 Android：本机主机可能未运行）；`None` = 当前没有。
    #[must_use]
    pub fn dynamic(
        provider: impl Fn() -> Option<Arc<dyn MemberTokenSource>> + Send + Sync + 'static,
    ) -> Self {
        Self {
            provider: Arc::new(provider),
        }
    }

    /// 不带会员凭据（无云端账号的宿主、测试）。
    #[must_use]
    pub fn none() -> Self {
        Self::dynamic(|| None)
    }

    /// 本次下载要带的 `Authorization` 头；不是会员时为 `None`。
    pub(super) async fn authorization(&self) -> Option<(String, String)> {
        let source = (self.provider)()?;
        let token = source.member_token().await?;
        Some((
            reqwest::header::AUTHORIZATION.as_str().to_owned(),
            format!("Bearer {token}"),
        ))
    }
}

#[async_trait::async_trait]
impl MemberTokenSource for crate::cloud::CloudApi {
    async fn member_token(&self) -> Option<String> {
        self.member_download_token().await
    }
}
