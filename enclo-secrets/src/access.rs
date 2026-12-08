use serde::Deserialize;

use crate::store::router::{CompiledPattern, RequestName};

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "kebab-case")]
pub enum AccessMode {
    AllowAll,
    DenyAll,
}

impl Default for AccessMode {
    fn default() -> Self {
        Self::DenyAll
    }
}

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
pub struct AccessConfig {
    #[serde(default)]
    pub mode: AccessMode,
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default)]
    pub deny: Vec<String>,
}

pub struct AccessPolicy {
    mode: AccessMode,
    allow: Vec<CompiledPattern>,
    deny: Vec<CompiledPattern>,
}

impl AccessPolicy {
    /// Compiles allow and deny entries with the same syntax as route patterns,
    /// so `AWS_CREDENTIALS?profile=staging-*` constrains the decoded profile.
    pub fn new(config: &AccessConfig) -> anyhow::Result<Self> {
        if matches!(config.mode, AccessMode::AllowAll) && !config.allow.is_empty() {
            tracing::warn!(
                "access.allow is set but access.mode is \"allow-all\"; \
                 the allow list has no effect in allow-all mode"
            );
        }
        Ok(Self {
            mode: config.mode.clone(),
            allow: compile_list("allow", &config.allow)?,
            deny: compile_list("deny", &config.deny)?,
        })
    }

    /// Fails closed: a request whose query cannot be decoded matches no allow
    /// entry that inspects it, and matches every deny entry that inspects it.
    pub fn is_permitted(&self, name: &str) -> bool {
        let request = RequestName::new(name);
        let denied = self
            .deny
            .iter()
            .any(|pattern| pattern.matches(&request).unwrap_or(true));
        if denied {
            return false;
        }
        match self.mode {
            AccessMode::DenyAll => self
                .allow
                .iter()
                .any(|pattern| pattern.matches(&request).unwrap_or(false)),
            AccessMode::AllowAll => true,
        }
    }
}

pub(crate) fn validate(config: &AccessConfig) -> anyhow::Result<()> {
    compile_list("allow", &config.allow)?;
    compile_list("deny", &config.deny)?;
    Ok(())
}

fn compile_list(list: &str, patterns: &[String]) -> anyhow::Result<Vec<CompiledPattern>> {
    patterns
        .iter()
        .map(|pattern| {
            CompiledPattern::compile(pattern)
                .map_err(|error| anyhow::anyhow!("secrets.access.{list}: {error}"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(mode: AccessMode, allow: &[&str], deny: &[&str]) -> AccessPolicy {
        AccessPolicy::new(&AccessConfig {
            mode,
            allow: allow.iter().map(|s| s.to_string()).collect(),
            deny: deny.iter().map(|s| s.to_string()).collect(),
        })
        .unwrap()
    }

    #[test]
    fn parameterless_entries_ignore_the_query() {
        let policy = policy(AccessMode::DenyAll, &["AWS_CREDENTIALS"], &[]);
        assert!(policy.is_permitted("AWS_CREDENTIALS"));
        assert!(policy.is_permitted("AWS_CREDENTIALS?profile=admin"));
        assert!(!policy.is_permitted("GITHUB_TOKEN"));
    }

    #[test]
    fn allow_entries_constrain_query_parameters() {
        let policy = policy(
            AccessMode::DenyAll,
            &["AWS_CREDENTIALS?profile=staging-readonly-*"],
            &[],
        );
        assert!(policy.is_permitted("AWS_CREDENTIALS?profile=staging-readonly-eu"));
        assert!(policy.is_permitted("AWS_CREDENTIALS?region=eu&profile=staging%2Dreadonly-eu"));
        assert!(!policy.is_permitted("AWS_CREDENTIALS?profile=staging-readonly"));
        assert!(!policy.is_permitted("AWS_CREDENTIALS?profile=admin"));
        assert!(!policy.is_permitted("AWS_CREDENTIALS"));
        assert!(!policy.is_permitted("AWS_CREDENTIALS?profile=%GG"));
    }

    #[test]
    fn deny_entries_block_any_matching_value_and_fail_closed() {
        let policy = policy(
            AccessMode::AllowAll,
            &[],
            &["AWS_CREDENTIALS?profile=prod-*"],
        );
        assert!(policy.is_permitted("AWS_CREDENTIALS?profile=staging"));
        assert!(!policy.is_permitted("AWS_CREDENTIALS?profile=prod-eu"));
        assert!(!policy.is_permitted("AWS_CREDENTIALS?profile=staging&%70rofile=prod-eu"));
        assert!(!policy.is_permitted("AWS_CREDENTIALS?profile=%GG"));
        assert!(policy.is_permitted("GITHUB_TOKEN?x=%GG"));
    }

    #[test]
    fn deny_overrides_allow() {
        let policy = policy(
            AccessMode::DenyAll,
            &["AWS_CREDENTIALS"],
            &["AWS_CREDENTIALS?profile=*admin*"],
        );
        assert!(policy.is_permitted("AWS_CREDENTIALS?profile=dev"));
        assert!(!policy.is_permitted("AWS_CREDENTIALS?profile=org-admin"));
    }

    #[test]
    fn malformed_entries_are_rejected() {
        for entry in ["AWS_CREDENTIALS?", "AWS_CREDENTIALS?profile", "AWS_CREDENTIALS?profile=%GG"] {
            let config = AccessConfig {
                mode: AccessMode::DenyAll,
                allow: vec![entry.into()],
                deny: Vec::new(),
            };
            assert!(AccessPolicy::new(&config).is_err(), "{entry}");
            assert!(validate(&config).is_err(), "{entry}");
        }
    }
}
