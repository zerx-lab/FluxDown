//! 联调用，只在 debug 构建里编译：社区只接受公网源站，而联调的源站在本机，因此换成公网的写法再交给它。

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use fluxdown_engine::peer_source::{PeerFile, PeerQuery, PeerSource};
use fluxdown_protocol::{CommunityFileDto, CommunitySessionDto};

use super::CommunityPlane;
use super::plane::{Plane, Setup, SetupError};

/// 环境变量给出测试环境的策略公钥与地址时用它们，否则与生产相同。
pub fn setup() -> Result<Setup, SetupError> {
    let read = |name: &str| std::env::var(name).ok();
    let mut setup = match (
        read("FLUXDOWN_COMMUNITY_POLICY_KEY_ID"),
        read("FLUXDOWN_COMMUNITY_POLICY_KEY"),
    ) {
        (Some(id), Some(key)) => Setup::new(id, &key)?,
        _ => Setup::production()?,
    };
    if let Some(bind) = read("FLUXDOWN_COMMUNITY_BIND") {
        setup.bind = Some(bind.parse()?);
        setup.stun.clear();
    }
    Ok(setup)
}

#[derive(Clone)]
pub struct Origin {
    real: String,
    public: String,
}

impl Origin {
    pub fn from_env() -> Option<Self> {
        Some(Self {
            real: std::env::var("FLUXDOWN_COMMUNITY_ORIGIN").ok()?,
            public: std::env::var("FLUXDOWN_COMMUNITY_PUBLIC_ORIGIN").ok()?,
        })
    }

    fn public(&self, mut query: PeerQuery) -> PeerQuery {
        query.url = query.url.replace(&self.real, &self.public);
        for hop in &mut query.route {
            hop.url = hop.url.replace(&self.real, &self.public);
            hop.address = Some([1, 1, 1, 1].into());
        }
        query
    }
}

pub struct Rehearsal {
    pub plane: Plane,
    pub origin: Origin,
}

#[async_trait]
impl CommunityPlane for Rehearsal {
    fn source(&self) -> Arc<dyn PeerSource> {
        Arc::new(Source(self.plane.source(), self.origin.clone()))
    }

    async fn configure(&self, session: Option<CommunitySessionDto>) {
        self.plane.configure(session).await;
    }

    async fn received(&self, user_id: &str) -> std::io::Result<Vec<CommunityFileDto>> {
        self.plane.received(user_id).await
    }

    async fn forget(&self, user_id: &str) -> std::io::Result<()> {
        self.plane.forget(user_id).await
    }
}

struct Source(Arc<dyn PeerSource>, Origin);

#[async_trait]
impl PeerSource for Source {
    async fn open(&self, query: PeerQuery) -> Option<Arc<dyn PeerFile>> {
        self.0.open(self.1.public(query)).await
    }

    fn completed(&self, query: PeerQuery, peer_bytes: u64) {
        self.0.completed(self.1.public(query), peer_bytes);
    }

    fn finished(&self, task_id: &str, path: &Path) {
        self.0.finished(task_id, path);
    }
}
