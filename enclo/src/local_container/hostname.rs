use anyhow::{Context, Result};

pub(super) fn default_for(profile: &str) -> Result<String> {
    // Read the kernel hostname rather than an inherited HOSTNAME environment
    // variable, which may describe a different machine.
    let mut bytes = [0u8; 256];
    let result = unsafe { libc::gethostname(bytes.as_mut_ptr().cast(), bytes.len()) };
    if result != 0 {
        return Err(std::io::Error::last_os_error()).context("read host hostname");
    }
    let end = bytes
        .iter()
        .position(|b| *b == 0)
        .context("host hostname is too long")?;
    Ok(generate(&String::from_utf8_lossy(&bytes[..end]), profile))
}

fn label(value: &str, fallback: &str) -> String {
    let normalized: String = value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = normalized.trim_matches('-');
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn generate(host: &str, profile: &str) -> String {
    let host = label(host.split('.').next().unwrap_or_default(), "host");
    let profile = label(profile, "container");
    // Profile names are limited to 32 ASCII bytes. Shorten only the machine
    // component to keep the resulting single DNS label within 63 bytes.
    let budget = 63 - "enclo--".len() - profile.len();
    let host = host[..host.len().min(budget)].trim_end_matches('-');
    format!("enclo-{host}-{profile}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_use_short_host_and_host_profile_names() {
        assert_eq!(generate("oak", "default"), "enclo-oak-default");
        assert_eq!(generate("oak.example.com", "dev"), "enclo-oak-dev");
        assert_eq!(generate("Oak_Node", "Dev_Test"), "enclo-oak-node-dev-test");
        assert_eq!(generate("", "dev"), "enclo-host-dev");
        let long = generate(&"a".repeat(100), &"b".repeat(32));
        assert_eq!(long.len(), 63);
        assert!(long.ends_with(&format!("-{}", "b".repeat(32))));
    }
}
