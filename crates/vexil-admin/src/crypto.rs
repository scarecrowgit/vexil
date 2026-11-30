//! Randomness, hashing, HMAC, secret encryption and credential formats (D7).

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hmac::{Hmac, KeyInit as HmacKeyInit, Mac};
use sha2::{Digest, Sha256};

const BASE62: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("OS randomness");
    b
}

/// Unbiased base62 string of `len` chars.
pub fn random_base62(len: usize) -> String {
    let mut out = String::with_capacity(len);
    while out.len() < len {
        let buf: [u8; 64] = random_bytes();
        for b in buf {
            // 248 = 62 * 4: reject the top values to avoid modulo bias.
            if b < 248 && out.len() < len {
                out.push(BASE62[(b % 62) as usize] as char);
            }
        }
    }
    out
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().into()
}

pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut m =
        <Hmac<Sha256> as HmacKeyInit>::new_from_slice(key).expect("hmac accepts any key length");
    m.update(data);
    m.finalize().into_bytes().into()
}

pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    use subtle::ConstantTimeEq;
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

pub fn b64url(data: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(data)
}

pub fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(s).ok()
}

/// New API token: `vx_t_` + 40 base62 chars. Returns (token, prefix, sha256(token)).
pub fn new_api_token() -> (String, String, [u8; 32]) {
    let body = random_base62(40);
    let token = format!("vx_t_{body}");
    let prefix = body[..8].to_owned();
    let hash = sha256(token.as_bytes());
    (token, prefix, hash)
}

/// Parses `vx_t_<40 base62>` into its lookup prefix.
pub fn api_token_prefix(token: &str) -> Option<&str> {
    let body = token.strip_prefix("vx_t_")?;
    (body.len() == 40 && body.bytes().all(|c| c.is_ascii_alphanumeric())).then(|| &body[..8])
}

pub fn new_client_key() -> String {
    format!("vx_c_{}", random_base62(22))
}

/// New server key `vx_s_` + 32 chars. Returns (key, display prefix, sha256).
pub fn new_server_key() -> (String, String, [u8; 32]) {
    let key = format!("vx_s_{}", random_base62(32));
    let prefix = key[..9].to_owned(); // "vx_s_" + 4 chars
    let hash = sha256(key.as_bytes());
    (key, prefix, hash)
}

/// Opaque random credential (sessions, invites, challenges): 32 random bytes, base64url.
pub fn new_opaque() -> (String, [u8; 32]) {
    let raw: [u8; 32] = random_bytes();
    let s = b64url(&raw);
    let h = sha256(s.as_bytes());
    (s, h)
}

/// XChaCha20-Poly1305 with a random 24-byte nonce prefix (TOTP secrets, 06 §7).
pub fn encrypt(key: &[u8; 32], plaintext: &[u8]) -> Vec<u8> {
    let cipher = XChaCha20Poly1305::new(key.into());
    let nonce_bytes: [u8; 24] = random_bytes();
    let nonce = XNonce::from(nonce_bytes);
    let mut out = nonce_bytes.to_vec();
    out.extend(
        cipher
            .encrypt(&nonce, plaintext)
            .expect("encryption cannot fail"),
    );
    out
}

pub fn decrypt(key: &[u8; 32], data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 24 {
        return None;
    }
    let cipher = XChaCha20Poly1305::new(key.into());
    let nonce_bytes: [u8; 24] = data[..24].try_into().ok()?;
    cipher.decrypt(&XNonce::from(nonce_bytes), &data[24..]).ok()
}

pub fn hash_password(password: &str) -> anyhow::Result<String> {
    use argon2::PasswordHasher;
    let h = argon2::Argon2::default()
        .hash_password(password.as_bytes())
        .map_err(|e| anyhow::anyhow!("argon2: {e}"))?;
    Ok(h.to_string())
}

pub fn verify_password(password: &str, phc: &str) -> bool {
    use argon2::PasswordVerifier;
    argon2::Argon2::default()
        .verify_password(password.as_bytes(), phc)
        .is_ok()
}

/// A precomputed hash so that unknown e-mails cost the same as wrong passwords (T17).
pub fn dummy_verify(password: &str) {
    static DUMMY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let h = DUMMY.get_or_init(|| hash_password("dummy-password-for-timing").unwrap_or_default());
    let _ = verify_password(password, h);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_format() {
        let (t, p, h) = new_api_token();
        assert!(t.starts_with("vx_t_") && t.len() == 45);
        assert_eq!(api_token_prefix(&t), Some(p.as_str()));
        assert_eq!(h, sha256(t.as_bytes()));
        assert_eq!(api_token_prefix("vx_t_short"), None);
    }

    #[test]
    fn encrypt_roundtrip() {
        let k = [7u8; 32];
        let c = encrypt(&k, b"secret");
        assert_eq!(decrypt(&k, &c).as_deref(), Some(&b"secret"[..]));
        assert!(decrypt(&[8u8; 32], &c).is_none());
    }

    #[test]
    fn passwords() {
        let h = hash_password("correct horse battery").unwrap();
        assert!(verify_password("correct horse battery", &h));
        assert!(!verify_password("wrong", &h));
    }

    #[test]
    fn keys() {
        assert_eq!(new_client_key().len(), 27);
        let (k, p, _) = new_server_key();
        assert!(k.starts_with(&p) && p.len() == 9);
    }
}
