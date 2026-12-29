#![allow(clippy::unwrap_used)]

use ed25519_dalek::SigningKey;
use fluxlink_proto::ticket::ContentBinding;

use super::*;
use crate::testing::{governance, issuer, named, policy, ticket};

fn signed_by(key: &SigningKey, id: &str) -> SignedTicket {
    let binding = ContentBinding {
        content_id: ContentId {
            blake3_root_hash: [2; 32],
            total_bytes: 9,
        },
        mapping_id: [4; 16],
    };
    let known = ticket(PeerId([1; 32]), PeerId([2; 32]), binding, 1, 60);
    SignedTicket::sign(id.into(), known.payload, key)
}

#[tokio::test]
async fn tickets_of_every_current_key_are_accepted_during_a_rotation() {
    let ring = KeyRing::new(1, named("policy", &governance()), (1, 1));
    let (old, new) = (issuer(), SigningKey::from_bytes(&[8; 32]));
    let (old_key, new_key) = (named("old", &old), named("new", &new));
    assert!(ring.apply(&policy(1, None)).is_err(), "还没有任何公钥");
    assert!(ring.set_issuers(std::slice::from_ref(&old_key)));
    ring.apply(&policy(1, None)).unwrap();
    ring.apply(&policy(2, None)).unwrap();

    let allowed = |ticket: &SignedTicket| ring.check_ticket(ticket) == PolicyDecision::Allow;
    let (by_old, by_new) = (signed_by(&old, "old"), signed_by(&new, "new"));
    assert!(allowed(&by_old) && !allowed(&by_new));
    // 不认识的公钥要求重读配置。
    ring.unknown_key().await;

    assert!(ring.set_issuers(&[old_key.clone(), new_key.clone()]));
    assert!(!ring.set_issuers(&[old_key, new_key.clone()]));
    // 增量接不上新守卫的空状态，须换成完整的一份；旧的守卫已经是这一版。
    assert!(ring.apply(&policy(3, None)).is_err());
    let mut whole = policy(3, None);
    whole.revision.base_sequence = None;
    let whole = PolicyEnvelope::sign(whole.revision, Vec::new(), "policy".into(), &governance());
    ring.apply(&whole).unwrap();
    assert!(allowed(&by_old) && allowed(&by_new));
    assert!(!allowed(&signed_by(&new, "old")), "编号与公钥须相符");

    ring.set_issuers(&[new_key]);
    assert!(!allowed(&by_old) && allowed(&by_new));
}
