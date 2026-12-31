use std::time::SystemTime;

use rand::RngExt;
use totp_rs::{Algorithm, Builder, Totp};

use super::rng::get_crypto_rng;
use crate::types::Secret;

pub type OtpExposedSecretKey = Vec<u8>;
pub type OtpSecretKey = Secret<OtpExposedSecretKey>;

pub const OTP_DIGITS: usize = 6;

pub fn generate_key() -> OtpSecretKey {
    Secret::new(get_crypto_rng().random::<[u8; 32]>().into())
}

fn get_totp(key: &OtpSecretKey) -> Totp {
    Builder::new()
        .with_algorithm(Algorithm::SHA1)
        .with_digits(OTP_DIGITS as u8)
        .with_skew(1)
        .with_step_duration(30)
        .with_secret(key.expose_secret().clone())
        // `build` would refuse short keys that are already enrolled
        .build_noncompliant()
}

pub fn verify_totp(code: &str, key: &OtpSecretKey) -> bool {
    #[allow(clippy::unwrap_used)]
    let time = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    get_totp(key).check(code, time).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_rfc_6238_value() {
        let key = Secret::new(b"12345678901234567890".to_vec());
        assert!(get_totp(&key).check("287082", 59).is_some());
        assert!(get_totp(&key).check("000000", 59).is_none());
        assert!(get_totp(&key).check("28708", 59).is_none());
    }

    #[test]
    fn a_short_enrolled_key_still_verifies() {
        let key = Secret::new(vec![7; 10]);
        let code = get_totp(&key).generate(59).to_string();
        assert!(get_totp(&key).check(&code, 59).is_some());
    }
}
