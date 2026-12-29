//! 把 [`Community`] 接到 daemon：一个账号一个目录，控制面请求经 agent 代发。

use std::io;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock, Weak};
use std::time::Duration;

use crate::community::{CommunityCalls, CommunityHost, CommunityPlane};
use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::VerifyingKey;
use fluxdown_community::{
    Account, Answer, Call, Community, Conditions, Library, Method, NamedKey, Options, Settings,
    Transport, UserLimits, expire, received, retire,
};
use fluxdown_engine::peer_source::{PeerFile, PeerQuery, PeerSource};
use fluxdown_protocol::{CommunityCallDto, CommunityFileDto, CommunitySessionDto};
use tokio::sync::Mutex;

/// FluxDown 在 FluxCloud 登记的应用编号。
const APP_ID: u32 = 1;
/// FluxCloud 生产环境的策略公钥。
const POLICY: (&str, &str) = (
    "policy-2026-1",
    "Uoiof3y5Sic+BrKPCaNmvOv0vCjd4CnarZrGVy6+bdQ=",
);
/// 国内可直接访问的公共 STUN。不同运营，任两个应答即可判断 NAT。
const STUN: [(&str, u16); 5] = [
    ("stun.chat.bilibili.com", 3478),
    ("stun.miwifi.com", 3478),
    ("stun.hitv.com", 3478),
    ("stun.douyucdn.cn", 18000),
    ("stun.cloudflare.com", 3478),
];

pub struct Setup {
    pub policy: NamedKey,
    pub stun: Vec<(String, u16)>,
    /// 见 [`Options::bind`]。
    pub bind: Option<Ipv4Addr>,
}

impl Setup {
    pub fn production() -> Result<Self, SetupError> {
        Self::new(POLICY.0.to_owned(), POLICY.1)
    }

    /// `key`：32 字节公钥的 base64。
    pub fn new(id: String, key: &str) -> Result<Self, SetupError> {
        let key: [u8; 32] = STANDARD
            .decode(key)
            .ok()
            .and_then(|key| key.try_into().ok())
            .ok_or(SetupError::Policy)?;
        let key = VerifyingKey::from_bytes(&key).map_err(|_| SetupError::Policy)?;
        Ok(Self {
            policy: NamedKey { id, key },
            stun: STUN.map(|(host, port)| (host.to_owned(), port)).into(),
            bind: None,
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    #[error("the community policy key is invalid")]
    Policy,
    #[error("the community bind address is invalid: {0}")]
    Bind(#[from] std::net::AddrParseError),
}

struct Open {
    account: Account,
    community: Community,
}

pub struct Plane {
    setup: Setup,
    host: CommunityHost,
    open: Arc<Mutex<Option<Open>>>,
    current: Arc<Current>,
    library: Arc<Library>,
}

impl Plane {
    /// 须在 tokio 运行时内调用。
    pub fn new(setup: Setup, host: CommunityHost) -> Self {
        let open = Arc::default();
        tokio::spawn(sweep(host.dir.clone(), Arc::downgrade(&open)));
        Self {
            library: Arc::new(Library::new(host.dir.clone())),
            setup,
            host,
            open,
            current: Arc::default(),
        }
    }
}

/// 删除本机其他账号到期的节点私钥，以及长期不用的账号的全部记录。正在使用的账号由 [`Community`] 自己处理。
async fn sweep(dir: PathBuf, open: Weak<Mutex<Option<Open>>>) {
    let mut daily = tokio::time::interval(Duration::from_secs(24 * 3600));
    loop {
        daily.tick().await;
        let Some(open) = open.upgrade() else {
            return;
        };
        // 期间不能切换账号，否则会删掉刚打开的节点的私钥。
        let open = open.lock().await;
        let current = open
            .as_ref()
            .and_then(|open| account_dir(&dir, &open.account.user_id));
        let dir = dir.clone();
        let swept = tokio::task::spawn_blocking(move || {
            let accounts = match std::fs::read_dir(&dir) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
                accounts => accounts?,
            };
            for account in accounts {
                let account = account?;
                let path = account.path();
                if account.file_type()?.is_dir() && Some(&path) != current.as_ref() {
                    retire(&path)?;
                    expire(&path)?;
                }
            }
            io::Result::Ok(())
        });
        if let Ok(Err(error)) = swept.await {
            tracing::warn!(%error, "unused node keys were not removed");
        }
    }
}

#[async_trait]
impl CommunityPlane for Plane {
    fn source(&self) -> Arc<dyn PeerSource> {
        self.current.clone()
    }

    async fn configure(&self, session: Option<CommunitySessionDto>) {
        let mut open = self.open.lock().await;
        let account = session.as_ref().map(|session| Account {
            user_id: session.user_id.clone(),
            device_id: session.device_id.clone(),
        });
        if open.as_ref().map(|open| &open.account) != account.as_ref()
            && let Some(previous) = open.take()
        {
            self.current.set(None);
            // 令牌还有效时撤回公告、送出回执。
            previous.community.shutdown().await;
        }
        let (Some(session), Some(account)) = (session, account) else {
            return;
        };
        let settings = Settings {
            accelerated: session.accelerated,
            sharing: UserLimits {
                enabled: session.sharing,
                bytes_per_sec: session.upload_limit_bytes,
                daily_bytes: session.daily_upload_bytes,
            },
            conditions: Conditions {
                metered: session.metered,
                on_battery: session.on_battery,
                // 由数据面自己判断。
                vpn: None,
                // 共享只用下载目录里已有的文件；运营者要求最低空间时按不满足处理。
                free_disk_bytes: None,
            },
        };
        if let Some(open) = &*open {
            open.community.set(settings);
            return;
        }
        let Some(dir) = account_dir(&self.host.dir, &account.user_id) else {
            tracing::warn!("the account id cannot name a directory");
            return;
        };
        let options = Options {
            dir,
            library: self.library.clone(),
            app_id: APP_ID,
            policy: self.setup.policy.clone(),
            account: account.clone(),
            stun: self.setup.stun.clone(),
            bind: self.setup.bind,
        };
        let agent = Agent {
            user_id: account.user_id.clone(),
            calls: self.host.calls.clone(),
        };
        let community = Community::start(options, settings, agent);
        self.current.set(Some(community.source()));
        *open = Some(Open { account, community });
    }

    async fn received(&self, user_id: &str) -> io::Result<Vec<CommunityFileDto>> {
        let Some(dir) = account_dir(&self.host.dir, user_id) else {
            return Ok(Vec::new());
        };
        let list = tokio::task::spawn_blocking(move || received(&dir)).await;
        let files = list.map_err(io::Error::other)??.into_iter();
        Ok(files
            .map(|file| CommunityFileDto {
                mapping_id: file.mapping_id,
                file_name: file.file_name,
                received_at_unix_ms: file.at.saturating_mul(1000),
            })
            .collect())
    }

    async fn forget(&self, user_id: &str) -> io::Result<()> {
        // 删除期间不能重新打开这个账号。
        let mut open = self.open.lock().await;
        if let Some(own) = open.take_if(|open| open.account.user_id == user_id) {
            self.current.set(None);
            own.community.shutdown().await;
        }
        let Some(dir) = account_dir(&self.host.dir, user_id) else {
            return Ok(());
        };
        match tokio::fs::remove_dir_all(dir).await {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

/// 账号编号来自服务端，用作目录名之前须确认它不会指到别处。
fn account_dir(dir: &Path, user_id: &str) -> Option<PathBuf> {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_');
    let named = (1..=128).contains(&user_id.len()) && user_id.bytes().all(plain);
    named.then(|| dir.join(user_id))
}

/// 引擎只装配一次数据源，账号却会更换。
#[derive(Default)]
struct Current(RwLock<Option<Arc<dyn PeerSource>>>);

impl Current {
    fn set(&self, source: Option<Arc<dyn PeerSource>>) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = source;
    }

    fn get(&self) -> Option<Arc<dyn PeerSource>> {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl PeerSource for Current {
    async fn open(&self, query: PeerQuery) -> Option<Arc<dyn PeerFile>> {
        self.get()?.open(query).await
    }

    fn completed(&self, query: PeerQuery, peer_bytes: u64) {
        if let Some(source) = self.get() {
            source.completed(query, peer_bytes);
        }
    }

    fn finished(&self, task_id: &str, path: &Path) {
        if let Some(source) = self.get() {
            source.finished(task_id, path);
        }
    }
}

/// 经 agent 访问控制面。
struct Agent {
    user_id: String,
    calls: Arc<CommunityCalls>,
}

#[async_trait]
impl Transport for Agent {
    async fn send(&self, call: Call) -> Option<Answer> {
        let method = match call.method {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Delete => "DELETE",
        };
        let query = call.query.into_iter();
        let call = CommunityCallDto {
            id: 0,
            user_id: self.user_id.clone(),
            method: method.to_owned(),
            path: call.path.to_owned(),
            query: query
                .map(|(name, value)| (name.to_owned(), value))
                .collect(),
            body: call.body,
            signed_in: call.signed_in,
            wait_secs: call.wait.as_secs(),
        };
        let answer = self.calls.send(call).await?;
        let body = STANDARD
            .decode(answer.body_b64)
            .inspect_err(|error| tracing::warn!(%error, "an answer was damaged on its way"))
            .ok()?;
        Some(Answer {
            status: answer.status,
            body,
        })
    }
}
