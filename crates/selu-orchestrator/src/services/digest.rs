//! Small hashing and token helpers shared by devices, providers and the
//! inbound door.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{
    digest::{SHA256, digest},
    rand::{SecureRandom, SystemRandom},
};

/// Lower-case hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    digest(&SHA256, bytes)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// `len` random bytes from the system RNG.
pub fn random_bytes(len: usize) -> anyhow::Result<Vec<u8>> {
    let mut bytes = vec![0u8; len];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("system random number generator failed"))?;
    Ok(bytes)
}

/// A URL-safe random token carrying `len` bytes of entropy.
pub fn random_token(len: usize) -> anyhow::Result<String> {
    Ok(URL_SAFE_NO_PAD.encode(random_bytes(len)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn tokens_are_random() {
        let first = random_token(32).unwrap();
        let second = random_token(32).unwrap();
        assert_ne!(first, second);
    }
}
