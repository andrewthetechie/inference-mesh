//! Agent token hashing and constant-time verification.

use hmac::{Hmac, Mac};
use rand::RngCore;
use sha2::Sha256;

/// Plaintext token prefix (`llmr_agent_` + opaque suffix).
pub const TOKEN_PREFIX: &str = "llmr_agent_";

/// Minimum CSPRNG entropy for the opaque suffix (bytes).
pub const MIN_RANDOM_BYTES: usize = 32;

type HmacSha256 = Hmac<Sha256>;

/// Returns true when `token` begins with [`TOKEN_PREFIX`].
pub fn has_token_prefix(token: &str) -> bool {
    token.starts_with(TOKEN_PREFIX)
}

/// Generate a new plaintext agent token (`llmr_agent_` + hex-encoded random suffix).
pub fn generate_plaintext_token() -> String {
    let mut random = [0u8; MIN_RANDOM_BYTES];
    rand::rngs::OsRng.fill_bytes(&mut random);
    format!("{TOKEN_PREFIX}{}", encode_hex(&random))
}

/// Compute `HMAC-SHA256(pepper, plaintext_token)` as a lowercase hex digest.
pub fn hash_token(pepper: &str, plaintext_token: &str) -> String {
    let mut mac = HmacSha256::new_from_slice(pepper.as_bytes())
        .expect("HMAC accepts keys of any length");
    mac.update(plaintext_token.as_bytes());
    encode_hex(&mac.finalize().into_bytes())
}

/// Constant-time compare of a plaintext token's digest against a stored hex digest.
pub fn verify_token_hash(pepper: &str, plaintext_token: &str, stored_hash: &str) -> bool {
    let computed = hash_token(pepper, plaintext_token);
    constant_time_eq(computed.as_bytes(), stored_hash.as_bytes())
}

fn encode_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (left, right) in a.iter().zip(b.iter()) {
        diff |= left ^ right;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_token_has_prefix_and_minimum_entropy() {
        let token = generate_plaintext_token();
        assert!(token.starts_with(TOKEN_PREFIX));
        let suffix = &token[TOKEN_PREFIX.len()..];
        assert_eq!(suffix.len(), MIN_RANDOM_BYTES * 2, "suffix is hex-encoded");
        assert!(suffix.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn hash_is_deterministic_for_fixed_pepper_and_plaintext() {
        let pepper = "test-pepper";
        let plaintext = "llmr_agent_deadbeef";
        let first = hash_token(pepper, plaintext);
        let second = hash_token(pepper, plaintext);
        assert_eq!(first, second);
        assert_eq!(first.len(), 64);
    }

    #[test]
    fn verify_token_hash_uses_constant_time_compare() {
        let pepper = "test-pepper";
        let plaintext = generate_plaintext_token();
        let digest = hash_token(pepper, &plaintext);
        assert!(verify_token_hash(pepper, &plaintext, &digest));
        let wrong = format!("{}{}", &digest[..63], "0");
        assert!(!verify_token_hash(pepper, &plaintext, &wrong));
    }
}
