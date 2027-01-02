//! Pure validation rules shared by every surface.
//!
//! They live here so the HTTP, CLI and MCP surfaces cannot drift: the
//! dispatcher and the store both call the same functions.

/// Maximum length of a folder or topic name, in characters.
pub const MAX_NAME_CHARS: usize = 200;

/// Minimum length of an idempotency key, in visible ASCII characters.
pub const MIN_IDEMPOTENCY_KEY_LEN: usize = 1;

/// Maximum length of an idempotency key, in visible ASCII characters.
pub const MAX_IDEMPOTENCY_KEY_LEN: usize = 128;

/// Trim and validate a folder or topic name.
///
/// Returns the trimmed name on success, or a human-readable message naming
/// the rule that failed.
///
/// # Errors
///
/// Returns a message when the trimmed name is empty or longer than
/// [`MAX_NAME_CHARS`] characters.
pub fn normalize_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("name must not be empty".to_owned());
    }
    if trimmed.chars().count() > MAX_NAME_CHARS {
        return Err(format!("name must be at most {MAX_NAME_CHARS} characters"));
    }
    Ok(trimmed.to_owned())
}

/// Whether `key` is a valid idempotency key: 1–128 visible ASCII characters.
#[must_use]
pub fn valid_idempotency_key(key: &str) -> bool {
    (MIN_IDEMPOTENCY_KEY_LEN..=MAX_IDEMPOTENCY_KEY_LEN).contains(&key.len())
        && key.bytes().all(|byte| byte.is_ascii_graphic())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_trimmed_and_bounded() {
        assert_eq!(normalize_name("  Work  ").expect("valid"), "Work");
        assert!(normalize_name("   ").is_err());
        assert!(normalize_name(&"a".repeat(200)).is_ok());
        assert!(normalize_name(&"a".repeat(201)).is_err());
        assert_eq!(
            normalize_name(&"é".repeat(200))
                .expect("200 characters")
                .chars()
                .count(),
            200
        );
    }

    #[test]
    fn idempotency_keys_are_visible_ascii_and_bounded() {
        assert!(valid_idempotency_key("abc-123"));
        assert!(!valid_idempotency_key(""));
        assert!(!valid_idempotency_key("has space"));
        assert!(!valid_idempotency_key("tab\t"));
        assert!(!valid_idempotency_key(&"a".repeat(129)));
    }
}
