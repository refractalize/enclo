pub mod backend;
pub mod cache;
pub mod config;
pub mod confirm;
pub mod router;
pub mod stack;

pub use stack::StoreStack;

/// A helper program installed beside this executable (enclo's libexec
/// directory, or a build tree), else the bare name for a PATH lookup.
pub fn helper(name: &str) -> std::path::PathBuf {
    std::env::current_exe()
        .and_then(|exe| exe.canonicalize())
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(name)))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| name.into())
}

/// Longest secret name accepted from a client.
pub const MAX_SECRET_NAME_LEN: usize = 4096;

/// Characters that could alter how text is laid out in an approval dialog:
/// control characters (including newlines) and invisible or bidirectional
/// formatting characters.
fn is_spoofing_char(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{2069}'
            | '\u{FEFF}')
}

/// Rejects secret names that could spoof approval dialog text, both as sent
/// and after percent-decoding (approval helpers display decoded parameters).
pub fn validate_secret_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty() {
        return Err("empty secret name");
    }
    if name.len() > MAX_SECRET_NAME_LEN {
        return Err("secret name too long");
    }
    let decoded = urlencoding::decode_binary(name.as_bytes());
    let decoded = String::from_utf8_lossy(&decoded);
    if name.chars().chain(decoded.chars()).any(is_spoofing_char) {
        return Err("secret name contains control or formatting characters");
    }
    Ok(())
}

/// Makes a caller-supplied label safe to display in an approval dialog.
pub fn sanitize_label(label: &str) -> String {
    label.chars().filter(|c| !is_spoofing_char(*c)).take(64).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_names_with_control_characters_are_rejected() {
        for name in [
            "A\nB",
            "A\rB",
            "A\u{1b}[2J",
            "A?x=%0Afake",
            "A?x=%0d",
            "A?x=%1B",
            "A?x=%E2%80%AE",
            "A\u{202E}B",
            "A%7f",
            "",
        ] {
            assert!(validate_secret_name(name).is_err(), "{name:?}");
        }
        assert!(validate_secret_name(&"A".repeat(MAX_SECRET_NAME_LEN + 1)).is_err());
    }

    #[test]
    fn ordinary_secret_names_are_accepted() {
        for name in ["GITHUB_TOKEN", "AWS_CREDENTIALS?profile=prod", "X?a=b%20c&d=%2F"] {
            assert!(validate_secret_name(name).is_ok(), "{name:?}");
        }
    }

    #[test]
    fn labels_lose_control_characters() {
        assert_eq!(sanitize_label("dev\nAllowed: yes"), "devAllowed: yes");
    }
}
