//! Auth token generation and constant-time comparison.

use crate::error::{Error, Result};

/// Generate a random hex auth token (32 hex chars = 16 random bytes).
pub fn generate_token() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|err| Error::TokenGeneration(err.to_string()))?;
    Ok(hex::encode(bytes))
}

/// Constant-time byte comparison (does not short-circuit on content).
///
/// Length is not secret for our fixed-size tokens but mismatched lengths still
/// compare safely and return false.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let max_len = a.len().max(b.len());
    let mut diff: u8 = 0;
    for i in 0..max_len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= x ^ y;
    }
    let len_diff = a.len() ^ b.len();
    diff == 0 && len_diff == 0
}

/// Validate a presented token against the configured token, constant-time.
pub fn token_matches(presented: Option<&str>, expected: &str) -> bool {
    match presented {
        Some(value) if !expected.is_empty() => {
            constant_time_eq(value.as_bytes(), expected.as_bytes())
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_generation_is_hex_and_unique() {
        let a = generate_token().unwrap();
        let b = generate_token().unwrap();
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn constant_time_compare() {
        assert!(constant_time_eq(b"secret", b"secret"));
        assert!(!constant_time_eq(b"secret", b"secreT"));
        assert!(!constant_time_eq(b"secret", b"secre"));
        assert!(!constant_time_eq(b"", b"x"));
        assert!(constant_time_eq(b"", b""));
        assert!(!token_matches(None, "secret"));
        assert!(!token_matches(Some(""), "secret"));
        assert!(!token_matches(Some("secret"), ""));
        assert!(token_matches(Some("secret"), "secret"));
    }
}
