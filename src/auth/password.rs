// SPDX-License-Identifier: AGPL-3.0-only
//! Argon2id password hashing.
//!
//! Each hash costs ~19 MiB and tens of milliseconds of CPU. Handlers use the `*_async`
//! variants, which run on the blocking pool behind a semaphore, so a burst of logins can
//! neither stall the async runtime nor exhaust memory.

use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use argon2::Argon2;

pub const MIN_PASSWORD_LEN: usize = 10;

#[derive(Debug, thiserror::Error)]
#[error("password hashing failed")]
pub struct HashError;

/// Concurrent Argon2 computations allowed (the rest wait their turn).
fn limiter() -> &'static tokio::sync::Semaphore {
    static SEM: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
    SEM.get_or_init(|| {
        let n = std::thread::available_parallelism().map_or(2, |n| n.get());
        tokio::sync::Semaphore::new(n.clamp(1, 4))
    })
}

/// Run `f` on the blocking pool, holding an Argon2 permit.
async fn run<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, HashError> {
    let _permit = limiter().acquire().await.map_err(|_| HashError)?;
    tokio::task::spawn_blocking(f).await.map_err(|_| HashError)
}

pub async fn hash_async(password: &str) -> Result<String, HashError> {
    let p = password.to_owned();
    run(move || hash(&p)).await?
}

pub async fn verify_async(password: &str, phc: &str) -> bool {
    let (p, h) = (password.to_owned(), phc.to_owned());
    run(move || verify(&p, &h)).await.unwrap_or(false)
}

pub async fn dummy_verify_async(password: &str) {
    let p = password.to_owned();
    let _ = run(move || dummy_verify(&p)).await;
}

/// Index of the first hash in `phcs` that `password` matches, checked in one blocking task.
pub async fn find_match_async(password: &str, phcs: Vec<String>) -> Option<usize> {
    let p = password.to_owned();
    run(move || phcs.iter().position(|h| verify(&p, h)))
        .await
        .ok()
        .flatten()
}

/// Hash several secrets (e.g. recovery codes) in one blocking task.
pub async fn hash_many_async(secrets: Vec<String>) -> Result<Vec<String>, HashError> {
    run(move || {
        secrets
            .iter()
            .map(|s| hash(s))
            .collect::<Result<Vec<_>, _>>()
    })
    .await?
}

pub fn hash(password: &str) -> Result<String, HashError> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|h| h.to_string())
        .map_err(|_| HashError)
}

pub fn verify(password: &str, phc: &str) -> bool {
    PasswordHash::new(phc).ok().is_some_and(|h| {
        Argon2::default()
            .verify_password(password.as_bytes(), &h)
            .is_ok()
    })
}

/// A hash to verify against when the account does not exist, so timing doesn't reveal it.
pub fn dummy_verify(password: &str) {
    static DUMMY: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    if let Some(h) = DUMMY.get_or_init(|| hash("rankd-dummy-password").ok()) {
        let _ = verify(password, h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_and_verify() {
        let h = hash("correct horse battery").unwrap();
        assert!(h.starts_with("$argon2id$"));
        assert!(verify("correct horse battery", &h));
        assert!(!verify("wrong", &h));
        assert!(!verify("x", "not a hash"));
    }
}
