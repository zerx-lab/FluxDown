//! 节点请求签名（与 FluxCloud `offline/node_auth.rs` 同款）。
//!
//! 请求头：`x-fc-node`（nodeId）、`x-fc-ts`（Unix 秒）、`x-fc-nonce`（16–64 个 `[A-Za-z0-9_-]`）、
//! `x-fc-sig`（标准 base64 的 ed25519 签名）。
//! 签名串（`\n` 分隔，无结尾换行）：`FCNODE1`、大写方法、路径（不含 query）、ts、nonce、
//! 请求体 SHA-256 的小写十六进制；空请求体也签 `sha256("")`。

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer as _, SigningKey};
use rand::Rng as _;
use sha2::{Digest, Sha256};

pub const SIGN_PREFIX: &str = "FCNODE1";
pub const HEADER_NODE: &str = "x-fc-node";
pub const HEADER_TS: &str = "x-fc-ts";
pub const HEADER_NONCE: &str = "x-fc-nonce";
pub const HEADER_SIG: &str = "x-fc-sig";

const NONCE_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
const NONCE_LEN: usize = 24;

/// 签名串。
#[must_use]
pub fn sign_string(method: &str, path: &str, ts: i64, nonce: &str, body: &[u8]) -> String {
    let body_hash = hex::encode(Sha256::digest(body));
    format!("{SIGN_PREFIX}\n{method}\n{path}\n{ts}\n{nonce}\n{body_hash}")
}

/// 一次请求要带的四个头部取值。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedHeaders {
    pub node: String,
    pub ts: i64,
    pub nonce: String,
    pub signature: String,
}

/// 用节点私钥签名一次请求，返回标准 base64 签名。
#[must_use]
pub fn signature_b64(
    key: &SigningKey,
    method: &str,
    path: &str,
    ts: i64,
    nonce: &str,
    body: &[u8],
) -> String {
    let text = sign_string(method, path, ts, nonce, body);
    STANDARD.encode(key.sign(text.as_bytes()).to_bytes())
}

/// 组装整套签名头。
#[must_use]
pub fn sign_request(
    key: &SigningKey,
    node_id: &str,
    method: &str,
    path: &str,
    ts: i64,
    nonce: &str,
    body: &[u8],
) -> SignedHeaders {
    SignedHeaders {
        node: node_id.to_owned(),
        ts,
        nonce: nonce.to_owned(),
        signature: signature_b64(key, method, path, ts, nonce, body),
    }
}

/// 24 个字符的随机 nonce（服务端要求 60 秒内同一节点不重复）。
#[must_use]
pub fn new_nonce() -> String {
    let mut rng = rand::rng();
    (0..NONCE_LEN)
        .map(|_| char::from(NONCE_ALPHABET[rng.random_range(0..NONCE_ALPHABET.len())]))
        .collect()
}

/// 当前 Unix 秒。
#[must_use]
pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_secs()).ok())
        .unwrap_or(0)
}

/// 标准 base64 的 32 字节公钥。
#[must_use]
pub fn pubkey_b64(key: &SigningKey) -> String {
    STANDARD.encode(key.verifying_key().to_bytes())
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::{Signature, VerifyingKey};

    use super::*;

    const PATH: &str = "/api/v1/offline-node/heartbeat";

    #[test]
    fn sign_string_matches_contract_layout() {
        let text = sign_string("POST", PATH, 1_700_000_000, "abcdefghijklmnop", b"{}");
        assert_eq!(
            text,
            "FCNODE1\nPOST\n/api/v1/offline-node/heartbeat\n1700000000\nabcdefghijklmnop\n\
             44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"
        );
    }

    #[test]
    fn empty_body_signs_sha256_of_empty_input() {
        let text = sign_string("POST", PATH, 1, "n", b"");
        assert!(
            text.ends_with("\ne3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
        );
    }

    /// 固定向量：key = 32 字节 7，POST，heartbeat，ts 1700000000，nonce abcdefghijklmnop，body `{}`。
    /// ed25519 签名是确定性的，base64 结果与 FluxCloud `offline/node_auth.rs` 验签一致。
    #[test]
    fn fixed_vector_signature() {
        let key = SigningKey::from_bytes(&[7u8; 32]);
        let sig = signature_b64(&key, "POST", PATH, 1_700_000_000, "abcdefghijklmnop", b"{}");
        assert_eq!(sig, FIXED_VECTOR_SIGNATURE);

        let verifying: VerifyingKey = key.verifying_key();
        let raw = STANDARD.decode(&sig).unwrap();
        let bytes: [u8; 64] = raw.try_into().unwrap();
        let text = sign_string("POST", PATH, 1_700_000_000, "abcdefghijklmnop", b"{}");
        verifying
            .verify_strict(text.as_bytes(), &Signature::from_bytes(&bytes))
            .unwrap();
    }

    #[test]
    fn nonce_satisfies_server_rules() {
        let nonce = new_nonce();
        assert!((16..=64).contains(&nonce.len()));
        assert!(
            nonce
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        assert_ne!(new_nonce(), new_nonce());
    }

    /// 独立实现（Python `cryptography`）对同一输入算出的值，与 Rust 实现逐字节一致。
    const FIXED_VECTOR_SIGNATURE: &str =
        "Rkex+SBL3QD9MgH/CwlK+aySyVgvCq0Z/Fj64UyurO8d3TZ2T01u9/KzUpE7NJG/7P1bQOxm63bt9+msWCIMBw==";
}
