// SPDX-License-Identifier: AGPL-3.0-only
//! Encryption of secrets at rest and random token helpers.

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use rand::Rng;
use sha2::{Digest, Sha256};

const NONCE_LEN: usize = 24;

#[derive(Debug, thiserror::Error)]
pub enum CryptoError {
    #[error("ciphertext is malformed or was encrypted with another key")]
    Decrypt,
    #[error("encryption failed")]
    Encrypt,
}

/// Holds keys derived from `RANKD_SECRET_KEY` with HKDF-SHA256.
#[derive(Clone)]
pub struct Crypto {
    secrets_key: [u8; 32],
    /// Keys the values derived from an anonymous visitor's cookie (CSRF token, DeviceId).
    anon_key: [u8; 32],
}

impl Crypto {
    pub fn new(master: &[u8]) -> Self {
        let hk = Hkdf::<Sha256>::new(Some(b"rankd/v1"), master);
        let mut secrets_key = [0u8; 32];
        // 32 bytes is always a valid HKDF-SHA256 output length.
        let _ = hk.expand(b"secrets-at-rest", &mut secrets_key);
        let mut anon_key = [0u8; 32];
        let _ = hk.expand(b"anonymous-sessions", &mut anon_key);
        Self {
            secrets_key,
            anon_key,
        }
    }

    /// Deterministic, unguessable value bound to `input` (keyed HKDF, i.e. HMAC-SHA256),
    /// URL-safe base64. Lets anonymous sessions live in the cookie alone, with no database row.
    pub fn derive(&self, label: &str, input: &str) -> String {
        use base64::Engine;
        let hk = Hkdf::<Sha256>::new(Some(&self.anon_key), input.as_bytes());
        let mut out = [0u8; 32];
        // 32 bytes is always a valid HKDF-SHA256 output length.
        let _ = hk.expand(label.as_bytes(), &mut out);
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(out)
    }

    fn cipher(&self) -> XChaCha20Poly1305 {
        XChaCha20Poly1305::new(&self.secrets_key.into())
    }

    /// Returns `nonce || ciphertext`.
    pub fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let mut nonce = [0u8; NONCE_LEN];
        rand::rng().fill_bytes(&mut nonce);
        let ct = self
            .cipher()
            .encrypt(&XNonce::from(nonce), plaintext)
            .map_err(|_| CryptoError::Encrypt)?;
        let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    pub fn decrypt(&self, blob: &[u8]) -> Result<Vec<u8>, CryptoError> {
        if blob.len() < NONCE_LEN {
            return Err(CryptoError::Decrypt);
        }
        let (nonce, ct) = blob.split_at(NONCE_LEN);
        let nonce: [u8; NONCE_LEN] = nonce.try_into().map_err(|_| CryptoError::Decrypt)?;
        self.cipher()
            .decrypt(&XNonce::from(nonce), ct)
            .map_err(|_| CryptoError::Decrypt)
    }
}

/// URL-safe random token with `bytes` bytes of entropy.
pub fn random_token(bytes: usize) -> String {
    use base64::Engine;
    let mut buf = vec![0u8; bytes];
    rand::rng().fill_bytes(&mut buf);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf)
}

/// Hex SHA-256, used to store bearer tokens (session IDs, invitations) without keeping them in clear.
pub fn sha256_hex(input: &str) -> String {
    hex::encode(Sha256::digest(input.as_bytes()))
}

/// Constant-time string equality.
pub fn ct_eq(a: &str, b: &str) -> bool {
    use subtle::ConstantTimeEq;
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_wrong_key() {
        let c = Crypto::new(&[7u8; 40]);
        let blob = c.encrypt(b"JBSWY3DPEHPK3PXP").unwrap();
        assert_eq!(c.decrypt(&blob).unwrap(), b"JBSWY3DPEHPK3PXP");
        let other = Crypto::new(&[8u8; 40]);
        assert!(other.decrypt(&blob).is_err());
        assert!(c.decrypt(&blob[..10]).is_err());
        // Nonces are random: same plaintext, different ciphertext.
        assert_ne!(c.encrypt(b"x").unwrap(), c.encrypt(b"x").unwrap());
    }

    #[test]
    fn tokens() {
        assert_eq!(random_token(32).len(), 43);
        assert_ne!(random_token(16), random_token(16));
        assert_eq!(sha256_hex("abc").len(), 64);
        assert!(ct_eq("abc", "abc"));
        assert!(!ct_eq("abc", "abd"));
    }

    #[test]
    fn derive_is_keyed_and_deterministic() {
        let c = Crypto::new(&[7u8; 40]);
        assert_eq!(c.derive("csrf", "tok"), c.derive("csrf", "tok"));
        assert_ne!(c.derive("csrf", "tok"), c.derive("device", "tok"));
        assert_ne!(c.derive("csrf", "tok"), c.derive("csrf", "tok2"));
        assert_ne!(
            c.derive("csrf", "tok"),
            Crypto::new(&[8u8; 40]).derive("csrf", "tok")
        );
    }
}
