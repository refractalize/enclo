//! Reconcile user-level skills while holding the service installation lock.
use super::*;
use std::collections::BTreeSet;

const SKILL: &str = include_str!("../../skills/enclo/SKILL.md");
const ROOTS: &[&str] = &[".agents/skills", ".claude/skills", ".cline/skills"];

// Store the previous bytes as well as ownership, so upgrades can distinguish
// an older generated skill from a user edit without another hashing dependency.
pub(super) fn reconcile(
    home: &Path,
    root: &Path,
    connection: &str,
    replacement: Option<&Settings>,
) -> Result<()> {
    for (name, body, manifest) in [
        ("enclo", SKILL, "installed-skills.json"),
        (
            "enclo-tunnel",
            include_str!("../../skills/enclo-tunnel/SKILL.md"),
            "installed-tunnel-skills.json",
        ),
        (
            "enclo-web",
            include_str!("../../skills/enclo-web/SKILL.md"),
            "installed-web-skills.json",
        ),
    ] {
        reconcile_skill(home, root, connection, replacement, name, body, manifest)?;
    }
    Ok(())
}
fn reconcile_skill(
    home: &Path,
    root: &Path,
    connection: &str,
    replacement: Option<&Settings>,
    skill: &str,
    body: &str,
    manifest: &str,
) -> Result<()> {
    let enabled = |settings: &Settings| {
        if skill == "enclo-tunnel" {
            settings.env.contains_key("ENCLO_TUNNEL_SOCKET")
        } else if skill == "enclo-web" {
            settings.env.contains_key("ENCLO_WEB_SOCKET")
        } else {
            (!settings.env.contains_key("ENCLO_WEB_SOCKET")
                && !settings.env.contains_key("ENCLO_TUNNEL_SOCKET"))
                || settings.env.contains_key("ENCLO_SECRETS_SOCKET")
        }
    };
    let mut desired = BTreeSet::new();
    // Unreadable settings of another connection are skipped (reconciling shims warns);
    // their destinations are unknown, so every owned destination is then left
    // in place as if that connection still wanted it.
    let mut complete = true;
    for (_, settings) in other_settings(root, connection, false)? {
        match settings {
            Some(settings) if enabled(&settings) => desired.extend(settings.skill_directories),
            Some(_) => (),
            None => complete = false,
        }
    }
    let requested: BTreeSet<_> = replacement
        .filter(|s| enabled(s))
        .into_iter()
        .flat_map(|settings| settings.skill_directories.iter().cloned())
        .collect();
    desired.extend(requested.iter().cloned());
    let manifest = root.join(manifest);
    let mut owned: BTreeMap<String, String> = match fs::symlink_metadata(&manifest) {
        Ok(meta) => {
            ensure!(
                meta.is_file()
                    && meta.uid() == unsafe { libc::geteuid() }
                    && meta.mode() & 0o077 == 0,
                "unsafe agent skill manifest"
            );
            serde_json::from_slice(&fs::read(&manifest)?)?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        owned.keys().all(|p| ROOTS.contains(&p.as_str())),
        "invalid agent skill manifest directory"
    );
    if !complete {
        desired.extend(owned.keys().filter(|p| !requested.contains(*p)).cloned());
    }

    // Preflight every destination before changing any skill. Never adopt a
    // pre-existing file merely because its content happens to match ours.
    let directories: BTreeSet<_> = desired.iter().chain(owned.keys()).cloned().collect();
    let mut current = BTreeMap::new();
    for relative in &directories {
        if desired.contains(relative) && !requested.contains(relative) {
            continue; // Another connection owns this destination; leave it alone.
        }
        let mut path = home.to_owned();
        for part in relative.split('/').chain(std::iter::once(skill)) {
            path.push(part);
            if desired.contains(relative) || path.symlink_metadata().is_ok() {
                directory(&path, false)?;
            }
        }
        let file = path.join("SKILL.md");
        let contents = match fs::symlink_metadata(&file) {
            Ok(meta) if meta.is_file() && meta.uid() == unsafe { libc::geteuid() } => {
                Some(fs::read(&file)?)
            }
            Ok(_) => {
                ensure!(
                    !desired.contains(relative),
                    "refusing to overwrite unmanaged skill {}",
                    file.display()
                );
                // Preserve symlinks and other user replacements during removal.
                current.insert(relative.clone(), None);
                continue;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        if desired.contains(relative) && contents.is_some() {
            ensure!(
                owned.get(relative).map(|s| s.as_bytes()) == contents.as_deref(),
                "refusing to overwrite unmanaged or edited skill {}",
                file.display()
            );
        }
        current.insert(relative.clone(), contents);
    }
    for relative in directories {
        if desired.contains(&relative) && !requested.contains(&relative) {
            continue;
        }
        let dir = home.join(&relative).join(skill);
        let file = dir.join("SKILL.md");
        if desired.contains(&relative) {
            atomic(&file, body.as_bytes(), 0o600)?;
            owned.insert(relative, body.to_owned());
        } else {
            if current.get(&relative).and_then(|v| v.as_deref())
                == owned.get(&relative).map(|s| s.as_bytes())
            {
                fs::remove_file(&file)?;
                // Only remove our now-empty skill folder, never sibling files.
                let _ = fs::remove_dir(&dir);
            } else if file.symlink_metadata().is_ok() {
                eprintln!("Preserving edited or replaced skill {}", file.display());
            }
            owned.remove(&relative);
        }
    }
    atomic(&manifest, &serde_json::to_vec(&owned)?, 0o600)?;
    Ok(())
}
