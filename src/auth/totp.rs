// SPDX-License-Identifier: AGPL-3.0-only
//! TOTP (RFC 6238) with ±1 step tolerance and replay protection, plus recovery codes.

use rand::Rng;
use totp_rs::{Algorithm, Builder, Secret, Totp};

pub const RECOVERY_CODE_COUNT: usize = 10;
const ISSUER: &str = "Rankd";

#[derive(Debug, thiserror::Error)]
pub enum TotpError {
    #[error("invalid TOTP secret")]
    Secret,
}

/// Generate a new random 160-bit secret, returned as base32.
pub fn new_secret() -> String {
    let mut bytes = [0u8; 20];
    rand::rng().fill_bytes(&mut bytes);
    Secret::from(bytes.to_vec()).to_base32()
}

fn build(secret_b32: &str, account: &str) -> Result<Totp, TotpError> {
    let secret = Secret::try_from_base32(secret_b32).map_err(|_| TotpError::Secret)?;
    Builder::new()
        .with_algorithm(Algorithm::SHA1)
        .with_digits(6)
        .with_skew(1)
        .with_step_duration(30)
        .with_secret(secret)
        .with_account_name(account)
        .with_issuer(Some(ISSUER))
        .build()
        .map_err(|_| TotpError::Secret)
}

/// `otpauth://` URL for the QR code.
pub fn provisioning_url(secret_b32: &str, account: &str) -> Result<String, TotpError> {
    build(secret_b32, account)?
        .to_url()
        .map_err(|_| TotpError::Secret)
}

/// Outcome of a code check. `Valid(step)` carries the step to persist as `totp_last_step`.
#[derive(Debug, PartialEq, Eq)]
pub enum Check {
    Valid(u64),
    Invalid,
    Replayed,
}

/// Verify `code` at unix time `now`, rejecting any step at or before `last_step`.
pub fn check(
    secret_b32: &str,
    code: &str,
    now: u64,
    last_step: Option<u64>,
) -> Result<Check, TotpError> {
    let totp = build(secret_b32, "user")?;
    let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(Check::Invalid);
    }
    Ok(match totp.check(&code, now) {
        None => Check::Invalid,
        Some(step) if last_step.is_some_and(|last| step <= last) => Check::Replayed,
        Some(step) => Check::Valid(step),
    })
}

/// Generate recovery codes formatted as `xxxxx-xxxxx` (lowercase base32-like alphabet).
pub fn new_recovery_codes() -> Vec<String> {
    const ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
    let mut rng = rand::rng();
    (0..RECOVERY_CODE_COUNT)
        .map(|_| {
            let mut s = String::with_capacity(11);
            for i in 0..10 {
                if i == 5 {
                    s.push('-');
                }
                let idx = (rng.next_u32() as usize) % ALPHABET.len();
                s.push(ALPHABET[idx] as char);
            }
            s
        })
        .collect()
}

/// Normalize user input before hashing/comparing a recovery code.
pub fn normalize_recovery_code(input: &str) -> String {
    let compact: String = input
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if compact.len() == 10 {
        format!("{}-{}", &compact[..5], &compact[5..])
    } else {
        compact
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code_at(secret: &str, t: u64) -> String {
        build(secret, "x").unwrap().generate(t).to_string()
    }

    #[test]
    fn accepts_current_and_adjacent_steps() {
        let s = new_secret();
        let now = 1_800_000_000;
        assert!(matches!(
            check(&s, &code_at(&s, now), now, None).unwrap(),
            Check::Valid(_)
        ));
        assert!(matches!(
            check(&s, &code_at(&s, now - 30), now, None).unwrap(),
            Check::Valid(_)
        ));
        assert!(matches!(
            check(&s, &code_at(&s, now + 30), now, None).unwrap(),
            Check::Valid(_)
        ));
        assert_eq!(
            check(&s, &code_at(&s, now - 90), now, None).unwrap(),
            Check::Invalid
        );
        assert_eq!(check(&s, "abc", now, None).unwrap(), Check::Invalid);
    }

    #[test]
    fn rejects_replay() {
        let s = new_secret();
        let now = 1_800_000_000;
        let code = code_at(&s, now);
        let Check::Valid(step) = check(&s, &code, now, None).unwrap() else {
            panic!("expected valid");
        };
        assert_eq!(check(&s, &code, now, Some(step)).unwrap(), Check::Replayed);
        // An older (still in-window) code is also rejected once a newer step was used.
        assert_eq!(
            check(&s, &code_at(&s, now - 30), now, Some(step)).unwrap(),
            Check::Replayed
        );
        // The next step is fine.
        assert!(matches!(
            check(&s, &code_at(&s, now + 30), now + 30, Some(step)).unwrap(),
            Check::Valid(_)
        ));
    }

    #[test]
    fn recovery_codes() {
        let codes = new_recovery_codes();
        assert_eq!(codes.len(), 10);
        assert!(codes
            .iter()
            .all(|c| c.len() == 11 && c.as_bytes()[5] == b'-'));
        assert_eq!(normalize_recovery_code(" ABCDE fghjk "), "abcde-fghjk");
        assert_eq!(normalize_recovery_code(&codes[0].to_uppercase()), codes[0]);
    }

    #[test]
    fn provisioning() {
        let url = provisioning_url(&new_secret(), "alice").unwrap();
        assert!(url.starts_with("otpauth://totp/Rankd:alice?"));
    }
}
