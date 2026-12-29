//! 签票公钥。更换期间控制面同时有多把，每把由各自的守卫核对，任何一把签发的票据都能用。

use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard};

use ed25519_dalek::VerifyingKey;
use fluxlink_path::community::CommunityGuard;
use fluxlink_path::{AuthDecision, PolicyDecision, PolicyGuard, SessionAuthorizer};
use fluxlink_proto::AppErrorCode;
use fluxlink_proto::control::{ContentId, PolicyEnvelope};
use fluxlink_proto::revocation::PolicyError;
use fluxlink_proto::ticket::{PeerId, SignedTicket};
use tokio::sync::Notify;

#[cfg(test)]
mod tests;

/// 一把公钥和它的编号。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedKey {
    pub id: String,
    pub key: VerifyingKey,
}

struct Issuer {
    name: NamedKey,
    guard: Arc<CommunityGuard>,
}

/// 钉住策略公钥，并核对现有的每一把签票公钥。
pub struct KeyRing {
    app_id: u32,
    /// 内置在软件里，不取自控制面的应答。
    policy: NamedKey,
    /// 策略不得早于它：`(序号, 代次)`。
    floor: (u64, u64),
    /// 新的在后。
    issuers: RwLock<Vec<Issuer>>,
    /// 收到了不认识的公钥签发的票据，应当重读配置。
    unknown: Notify,
}

impl KeyRing {
    #[must_use]
    pub fn new(app_id: u32, policy: NamedKey, floor: (u64, u64)) -> Self {
        Self {
            app_id,
            policy,
            floor,
            issuers: RwLock::default(),
            unknown: Notify::new(),
        }
    }

    fn issuers(&self) -> RwLockReadGuard<'_, Vec<Issuer>> {
        self.issuers.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// 换成控制面现在的公钥。返回是否有新的；有时须重新取一份完整策略。
    pub fn set_issuers(&self, keys: &[NamedKey]) -> bool {
        let mut issuers = self.issuers.write().unwrap_or_else(PoisonError::into_inner);
        issuers.retain(|known| keys.contains(&known.name));
        let mut added = false;
        for name in keys {
            if issuers.iter().any(|known| known.name == *name) {
                continue;
            }
            added = true;
            issuers.push(Issuer {
                name: name.clone(),
                guard: Arc::new(CommunityGuard::new(
                    self.app_id,
                    name.id.clone(),
                    name.key,
                    self.policy.id.clone(),
                    self.policy.key,
                    self.floor.0,
                    self.floor.1,
                )),
            });
        }
        added
    }

    /// 交给每个守卫。只要有一个还没有应用到这一版，就返回它的错误。
    pub fn apply(&self, envelope: &PolicyEnvelope) -> Result<(), PolicyError> {
        let mut applied = Err(PolicyError::PolicyUnavailable);
        for issuer in self.issuers().iter() {
            applied = match issuer.guard.apply(envelope.clone()) {
                // 已经是这一版。
                Err(PolicyError::StalePolicyEnvelope {
                    current_sequence,
                    incoming_sequence,
                }) if current_sequence == incoming_sequence => Ok(()),
                other => other,
            };
            applied.as_ref().map_err(Clone::clone)?;
        }
        applied
    }

    /// 最新那把的守卫；各守卫应用同样的策略，因此内容是否吊销问哪个都一样。
    pub(crate) fn latest(&self) -> Option<Arc<CommunityGuard>> {
        Some(Arc::clone(&self.issuers().last()?.guard))
    }

    /// 遇到不认识的公钥时返回。
    pub(crate) async fn unknown_key(&self) {
        self.unknown.notified().await;
    }

    fn issuer(&self, ticket: &SignedTicket) -> Option<Arc<CommunityGuard>> {
        let issuers = self.issuers();
        let found = issuers.iter().find(|known| known.name.id == ticket.key_id);
        if found.is_none() {
            self.unknown.notify_one();
        }
        Some(Arc::clone(&found?.guard))
    }
}

const UNKNOWN: &str = "the ticket was signed with an unknown key";

impl PolicyGuard for KeyRing {
    fn check_ticket(&self, ticket: &SignedTicket) -> PolicyDecision {
        match self.issuer(ticket) {
            Some(guard) => guard.check_ticket(ticket),
            None => PolicyDecision::Deny {
                code: AppErrorCode::PolicyDenied,
                reason: UNKNOWN.into(),
            },
        }
    }

    fn check_content(&self, content_id: &ContentId) -> PolicyDecision {
        let mut denied = PolicyDecision::Deny {
            code: AppErrorCode::PolicyDenied,
            reason: "no ticket key is known yet".into(),
        };
        for issuer in self.issuers().iter() {
            match issuer.guard.check_content(content_id) {
                PolicyDecision::Allow => return PolicyDecision::Allow,
                refused @ PolicyDecision::Deny { .. } => denied = refused,
            }
        }
        denied
    }
}

impl SessionAuthorizer for KeyRing {
    fn authorize(&self, ticket: &SignedTicket, presented_peer: PeerId) -> AuthDecision {
        match self.issuer(ticket) {
            Some(guard) => guard.authorize(ticket, presented_peer),
            None => AuthDecision::Deny {
                code: AppErrorCode::PolicyDenied,
                ticket_verified: false,
                reason: UNKNOWN.into(),
            },
        }
    }
}
