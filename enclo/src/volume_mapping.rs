//! Explicit shared mount declarations, used by both container backends.
use anyhow::{ensure, Result};
use serde::{Deserialize, Deserializer};

pub fn target(mapping: &str) -> Result<&str> {
    let parts: Vec<_> = mapping.split(':').collect();
    ensure!(
        (2..=3).contains(&parts.len())
            && !parts[0].is_empty()
            && !parts[1].is_empty()
            && !mapping.chars().any(char::is_control),
        "volume mappings require an explicit source and destination (SOURCE:/TARGET); use [[instance_volumes]] in host profiles for private storage"
    );
    ensure!(
        parts.len() != 3 || !parts[2].is_empty(),
        "volume mapping options must not be empty"
    );
    Ok(parts[1])
}

pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    let mappings = Vec::<String>::deserialize(deserializer)?;
    for mapping in &mappings {
        target(mapping).map_err(serde::de::Error::custom)?;
    }
    Ok(mappings)
}
