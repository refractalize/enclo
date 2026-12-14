//! Per-user installation and discovery for ordinary SSH sessions.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        io::AsRawFd,
    },
    path::{Path, PathBuf},
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub generation: PathBuf,
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skill_directories: Vec<String>,
    /// Programs linked in `~/.local/bin` to run through this connection's proxy.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shims: Vec<String>,
    /// The connection that published these settings, recorded on install.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub connection: String,
}
/// The target's one set of published settings: only the connection holding
/// the target claim installs services.
const ACTIVE: &str = "active.json";
fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}
fn home() -> Result<PathBuf> {
    Ok(PathBuf::from(
        std::env::var_os("HOME")
            .filter(|s| !s.is_empty())
            .context("HOME is not set")?,
    ))
}
fn root() -> Result<PathBuf> {
    Ok(home()?.join(".local/state/enclo"))
}
/// The user's primary group from the password database, falling back to the
/// process's real group.
fn primary_gid() -> libc::gid_t {
    let uid = unsafe { libc::geteuid() };
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result = std::ptr::null_mut();
    let rc = unsafe { libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr(), buf.len(), &mut result) };
    if rc == 0 && !result.is_null() {
        pwd.pw_gid
    } else {
        unsafe { libc::getgid() }
    }
}
/// Whether directory metadata is safe to install into: owned by the user and
/// writable by nobody else. Private directories also allow no group or other
/// access. Shared directories may be group-writable only through the user's
/// primary group (user-private-group systems with umask 002).
fn safe_directory(m: &fs::Metadata, private: bool) -> bool {
    let mode = m.mode();
    m.is_dir()
        && m.uid() == unsafe { libc::geteuid() }
        && if private {
            mode & 0o077 == 0
        } else {
            mode & 0o002 == 0 && (mode & 0o020 == 0 || m.gid() == primary_gid())
        }
}
fn directory(path: &Path, private: bool) -> Result<()> {
    match fs::DirBuilder::new()
        .mode(if private { 0o700 } else { 0o755 })
        .create(path)
    {
        Ok(()) => (),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e.into()),
    }
    let m = fs::symlink_metadata(path)?;
    // A directory managed elsewhere (stow, home-manager) may be a symlink; its
    // resolved target must then pass the same checks.
    let safe = if m.file_type().is_symlink() {
        fs::canonicalize(path)
            .and_then(fs::symlink_metadata)
            .is_ok_and(|target| safe_directory(&target, private))
    } else {
        safe_directory(&m, private)
    };
    ensure!(safe, "unsafe installation directory: {}", path.display());
    Ok(())
}
/// Whether a published generation directory can be trusted: a real directory
/// (not a symlink) owned by the user with no group or other access, whose
/// `commands` directory, when present, is the same.
pub fn trusted_generation(generation: &Path) -> bool {
    let private = |path: &Path| {
        fs::symlink_metadata(path).is_ok_and(|m| {
            m.is_dir() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o077 == 0
        })
    };
    private(generation)
        && match fs::symlink_metadata(generation.join("commands")) {
            Ok(_) => private(&generation.join("commands")),
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        }
}
/// The component command `enclo-COMMAND` of a trusted generation: a regular
/// file owned by the user, not a symlink.
pub fn component(generation: &Path, command: &str) -> Option<PathBuf> {
    let path = generation.join("commands").join(format!("enclo-{command}"));
    fs::symlink_metadata(&path)
        .is_ok_and(|m| m.is_file() && m.uid() == unsafe { libc::geteuid() })
        .then_some(path)
}
fn read(path: &Path) -> Result<Settings> {
    let m = fs::symlink_metadata(path)?;
    ensure!(
        m.is_file() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o077 == 0,
        "service settings must be a private file owned by you"
    );
    let settings: Settings = serde_json::from_slice(&fs::read(path)?)?;
    validate(&settings)?;
    Ok(settings)
}
fn validate(settings: &Settings) -> Result<()> {
    for directory in &settings.skill_directories {
        ensure!(
            [".agents/skills", ".claude/skills", ".cline/skills"].contains(&directory.as_str()),
            "invalid agent skill directory"
        );
    }
    for name in &settings.shims {
        ensure!(crate::shim::name_ok(name), "invalid shim program name");
    }
    let generation = settings
        .generation
        .to_str()
        .context("invalid service generation")?;
    ensure!(
        generation.starts_with("/tmp/enclo-svc.")
            && generation[5..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)),
        "invalid service generation directory"
    );
    for (key, value) in &settings.env {
        // Sockets and CA bundles are files of the generation itself.
        if !key.contains("PROXY") && !key.contains("proxy") {
            let path = Path::new(value);
            ensure!(
                path.parent() == Some(&settings.generation)
                    && path.file_name().is_some_and(|n| n != ".."),
                "service paths must be inside the service generation"
            );
        }
        ensure!(
            [
                "ENCLO_TUNNEL_SOCKET",
                "ENCLO_WEB_SOCKET",
                "ENCLO_SECRETS_SOCKET",
                "ENCLO_PROXY",
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "http_proxy",
                "https_proxy",
                "SSL_CERT_FILE",
                "REQUESTS_CA_BUNDLE",
                "CURL_CA_BUNDLE",
                "GIT_SSL_CAINFO",
                "AWS_CA_BUNDLE",
                "NODE_EXTRA_CA_CERTS"
            ]
            .contains(&key.as_str())
                && !value.contains('\0'),
            "invalid service environment setting"
        );
    }
    Ok(())
}
fn lock(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    ensure!(
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0,
        "cannot lock client installation"
    );
    Ok(file)
}
fn atomic(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    file.write_all(bytes)?;
    file.persist(path).map_err(|e| e.error)?;
    Ok(())
}
pub fn install(name: &str, mut settings: Settings) -> Result<()> {
    ensure!(name_ok(name), "invalid connection name");
    validate(&settings)?;
    settings.connection = name.to_owned();
    let home = home()?;
    directory(&home.join(".local"), false)?;
    directory(&home.join(".local/bin"), false)?;
    directory(&home.join(".local/state"), false)?;
    let root = root()?;
    directory(&root, true)?;
    let _lock = lock(&root.join("install.lock"))?;
    // The caller holds the target claim, so any other published settings belong
    // to a connection that has already been replaced.
    let path = root.join(ACTIVE);
    if fs::symlink_metadata(&path).is_ok() {
        read(&path)?;
    }
    let binary = home.join(".local/bin/enclo");
    let marker = root.join("installed-client");
    if let Ok(meta) = fs::symlink_metadata(&binary) {
        ensure!(
            meta.is_file()
                && meta.uid() == unsafe { libc::geteuid() }
                && meta.mode() & 0o022 == 0
                && fs::read_to_string(&marker).is_ok_and(|s| s == "enclo-container-client\n"),
            "refusing to overwrite an unmanaged ~/.local/bin/enclo"
        );
    }
    let client = fs::read(std::env::current_exe()?)?;
    atomic(&binary, &client, 0o700)?;
    atomic(&marker, b"enclo-container-client\n", 0o600)?;
    directory(&home.join(".local/libexec"), false)?;
    directory(&home.join(".local/libexec/enclo"), false)?;
    atomic(
        &home.join(".local/libexec/enclo").join(crate::shim::BINARY),
        &client,
        0o700,
    )?;
    skills::reconcile(&home, &root, Some(&settings))?;
    atomic(&path, &serde_json::to_vec(&settings)?, 0o600)?;
    reconcile_shims(&home.join(".local/bin"), Some(&settings))?;
    remove_legacy(&root);
    Ok(())
}
/// Keep `~/.local/bin/NAME -> ../libexec/enclo/enclo-proxy-shim` links for
/// exactly the programs the published settings shim. Only links to the shim
/// are managed; a program the user installed under the same name is never
/// replaced or removed.
fn reconcile_shims(bin: &Path, settings: Option<&Settings>) -> Result<()> {
    let wanted: std::collections::BTreeSet<_> =
        settings.into_iter().flat_map(|s| s.shims.iter()).collect();
    for entry in fs::read_dir(bin)? {
        let entry = entry?;
        let name = entry.file_name();
        let managed =
            fs::read_link(entry.path()).is_ok_and(|t| t == Path::new(crate::shim::LINK_TARGET));
        if managed
            && !name
                .to_str()
                .is_some_and(|n| wanted.contains(&n.to_owned()))
        {
            fs::remove_file(entry.path())?;
        }
    }
    for name in wanted {
        match std::os::unix::fs::symlink(crate::shim::LINK_TARGET, bin.join(name)) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            result => result?,
        }
    }
    Ok(())
}
/// Remove per-connection settings left by versions that allowed several
/// connections on one target. Only the private directories they created, and
/// the settings file inside, are removed.
fn remove_legacy(root: &Path) {
    let connections = root.join("connections");
    if directory(&connections, true).is_err() {
        return;
    }
    let Ok(entries) = fs::read_dir(&connections) else {
        return;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if entry.file_name().to_str().is_some_and(name_ok) && directory(&dir, true).is_ok() {
            let file = dir.join(ACTIVE);
            if fs::symlink_metadata(&file).is_ok_and(|m| m.is_file()) {
                let _ = fs::remove_file(&file);
            }
            let _ = fs::remove_dir(&dir);
        }
    }
    let _ = fs::remove_dir(&connections);
}
/// Withdraw the published settings, if `name` still publishes `generation`.
pub fn remove(name: &str, generation: &Path) -> Result<()> {
    ensure!(name_ok(name), "invalid connection name");
    let root = root()?;
    if !root.exists() {
        return Ok(());
    }
    directory(&root, true)?;
    let _lock = lock(&root.join("install.lock"))?;
    let path = root.join(ACTIVE);
    if fs::symlink_metadata(&path).is_ok() {
        let settings = read(&path)?;
        if settings.connection == name && settings.generation == generation {
            skills::reconcile(&home()?, &root, None)?;
            fs::remove_file(path)?;
            reconcile_shims(&home()?.join(".local/bin"), None)?;
        }
    }
    Ok(())
}

/// Hold the target's ownership lock for connection `name` until stdin closes,
/// which happens when the connection's SSH transport ends. Prints one JSON line:
/// `{"status":"held"}`, or `{"status":"busy","owner":...}` with the current
/// owner's record (exit status 3). The kernel releases the lock however this
/// process ends, so a dead connection never keeps the target.
///
/// With `replace`, a busy target is taken over: the owner is asked to leave
/// through an eviction marker, and is forced out if it doesn't. A holder that
/// finds itself evicted prints `{"status":"replaced","by":...}` and exits.
pub fn hold(name: &str, computer: &str, start: &str, replace: bool) -> Result<()> {
    ensure!(name_ok(name), "invalid connection name");
    ensure!(
        !computer.is_empty() && computer.len() <= 255 && computer.chars().all(|c| !c.is_control()),
        "invalid computer name"
    );
    ensure!(
        !start.is_empty() && start.len() <= 64 && start.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid start id"
    );
    let home = home()?;
    directory(&home.join(".local"), false)?;
    directory(&home.join(".local/state"), false)?;
    let root = root()?;
    directory(&root, true)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(root.join(OWNER_LOCK))?;
    let meta = lock.metadata()?;
    ensure!(
        meta.is_file() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
        "the target ownership lock must be a private file owned by you"
    );
    let record = root.join(OWNER_RECORD);
    let marker = root.join(EVICTION_MARKER);
    let mut out = std::io::stdout().lock();
    if !try_lock(&lock)? {
        // Only a message: the lock, not this record, decides ownership.
        let owner = read_private_json(&record);
        if !replace {
            let owner = owner.unwrap_or(serde_json::Value::Null);
            writeln!(
                out,
                "{}",
                serde_json::json!({"status": "busy", "owner": owner})
            )?;
            out.flush()?;
            std::process::exit(3);
        }
        let owner = owner.context("the target is locked, but its owner left no record")?;
        evict(&lock, &marker, &owner, name, computer)?;
        withdraw(&owner);
    }
    let _ = fs::remove_file(&marker);
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    // The SSH session this holder runs in, forced out if this connection is
    // replaced while its network is gone. Recorded only when it is sshd.
    let session = Some(std::os::unix::process::parent_id()).filter(|&pid| is_sshd(pid));
    let generation = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.parent()?.to_path_buf()));
    let owner = serde_json::json!({
        "connection": name,
        "computer": computer,
        "start": start,
        "started": started,
        "pid": std::process::id(),
        "session": session,
        "session_started": session.and_then(process_start),
        "generation": generation,
    });
    atomic(&record, &serde_json::to_vec(&owner)?, 0o600)?;
    writeln!(out, "{}", serde_json::json!({"status": "held"}))?;
    out.flush()?;
    loop {
        let mut poll = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut poll, 1, 1000) };
        if ready > 0 {
            let mut buf = [0u8; 256];
            let n = unsafe { libc::read(libc::STDIN_FILENO, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
        } else if ready < 0
            && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
        {
            break;
        }
        if let Some(evicted) = read_private_json(&marker).filter(|m| m["start"] == start) {
            // The new owner takes over the record; tell our host who replaced us.
            writeln!(
                out,
                "{}",
                serde_json::json!({"status": "replaced", "by": evicted["by"]})
            )?;
            out.flush()?;
            return Ok(());
        }
    }
    // Withdraw the record only if it is still ours.
    if read_private_json(&record).is_some_and(|o| o["start"] == start) {
        let _ = fs::remove_file(&record);
    }
    drop(lock);
    Ok(())
}
const OWNER_LOCK: &str = "owner.lock";
const OWNER_RECORD: &str = "owner.json";
const EVICTION_MARKER: &str = "evicted.json";
fn try_lock(lock: &File) -> Result<bool> {
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    ensure!(
        error.kind() == std::io::ErrorKind::WouldBlock,
        "lock the target: {error}"
    );
    Ok(false)
}
fn wait_until(
    timeout: std::time::Duration,
    mut done: impl FnMut() -> Result<bool>,
) -> Result<bool> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if done()? {
            return Ok(true);
        }
        if std::time::Instant::now() >= deadline {
            return Ok(false);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}
/// Take the lock from its current owner. The owner's holder notices the marker
/// within a second and its connection tears itself down; a holder that doesn't
/// (a hung process, or a connection whose network is gone) is killed, along
/// with its SSH session, so its forwards don't block ours.
fn evict(
    lock: &File,
    marker: &Path,
    owner: &serde_json::Value,
    name: &str,
    computer: &str,
) -> Result<()> {
    let by = serde_json::json!({"connection": name, "computer": computer});
    atomic(
        marker,
        &serde_json::to_vec(&serde_json::json!({"start": owner["start"], "by": by}))?,
        0o600,
    )?;
    let start = owner["start"].as_str().unwrap_or_default();
    if !wait_until(std::time::Duration::from_secs(5), || try_lock(lock))? {
        if let Some(pid) = owner["pid"].as_i64().and_then(|p| i32::try_from(p).ok()) {
            if is_holder(pid, start) {
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
        ensure!(
            wait_until(std::time::Duration::from_secs(3), || try_lock(lock))?,
            "the current owner of the target did not release it"
        );
    }
    // The old connection's forwards (such as the proxy port) must be gone
    // before ours are added. Its own host normally closes it; force it after a grace period.
    let session = owner["session"]
        .as_i64()
        .and_then(|p| i32::try_from(p).ok());
    let started = owner["session_started"].as_u64();
    if let (Some(session), Some(started)) = (session, started) {
        let alive = || process_start(session as u32) == Some(started) && is_sshd(session as u32);
        if !wait_until(std::time::Duration::from_secs(10), || Ok(!alive()))? {
            unsafe { libc::kill(session, libc::SIGTERM) };
            if !wait_until(std::time::Duration::from_secs(3), || Ok(!alive()))? {
                unsafe { libc::kill(session, libc::SIGKILL) };
            }
        }
    }
    Ok(())
}
/// Withdraw the replaced connection's published settings and service directory,
/// if its own host didn't.
fn withdraw(owner: &serde_json::Value) {
    let (Some(connection), Some(generation)) =
        (owner["connection"].as_str(), owner["generation"].as_str())
    else {
        return;
    };
    let generation = Path::new(generation);
    if let Err(error) = remove(connection, generation) {
        eprintln!(
            "enclo: could not withdraw settings of replaced connection {connection}: {error:#}"
        );
    }
    let name = generation.to_string_lossy();
    if name.starts_with("/tmp/enclo-svc.")
        && generation.parent() == Some(Path::new("/tmp"))
        && trusted_generation(generation)
    {
        let _ = fs::remove_dir_all(generation);
    }
}
/// Whether `pid` is a `service-hold` for this start id: our own process, which
/// we may kill. Only checkable through /proc; elsewhere nothing is killed.
fn is_holder(pid: i32, start: &str) -> bool {
    let Ok(cmdline) = fs::read(format!("/proc/{pid}/cmdline")) else {
        return false;
    };
    let args: Vec<&[u8]> = cmdline.split(|&b| b == 0).collect();
    args.contains(&&b"service-hold"[..]) && args.contains(&start.as_bytes())
}
fn is_sshd(pid: u32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|comm| comm.starts_with("sshd"))
}
/// A process's start time (clock ticks since boot), to recognize it again
/// without trusting a recycled PID. Linux only.
fn process_start(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(19)?.parse().ok()
}
fn read_private_json(path: &Path) -> Option<serde_json::Value> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } || meta.len() > 4096 {
        return None;
    }
    serde_json::from_reader(file).ok()
}

mod skills;
pub fn load() -> Result<Option<PathBuf>> {
    Ok(load_settings()?.map(|settings| settings.generation))
}
const MANAGED_ENV: &[&str] = &[
    "ENCLO_TUNNEL_SOCKET",
    "ENCLO_WEB_SOCKET",
    "ENCLO_SECRETS_SOCKET",
    "ENCLO_PROXY",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "http_proxy",
    "https_proxy",
    "SSL_CERT_FILE",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "GIT_SSL_CAINFO",
    "AWS_CA_BUNDLE",
    "NODE_EXTRA_CA_CERTS",
];
/// Read the published settings and apply their environment.
pub fn load_settings() -> Result<Option<Settings>> {
    let settings = select()?;
    if let Some(settings) = &settings {
        for key in MANAGED_ENV {
            std::env::remove_var(key);
        }
        for (key, value) in &settings.env {
            std::env::set_var(key, value);
        }
    }
    Ok(settings)
}
/// Apply a connection's environment to a command rather than this process.
pub fn apply(settings: &Settings, cmd: &mut std::process::Command) {
    for key in MANAGED_ENV {
        cmd.env_remove(key);
    }
    cmd.envs(&settings.env);
}
/// What a program shim should run with.
pub enum ShimSelection {
    /// The explicit legacy environment of a session without an installation.
    Environment,
    /// The published settings, which list the program.
    Connection(Settings),
    /// Services are published but do not list the program.
    Unlisted,
}
/// Select what a shimmed `program` runs with, without changing this process's
/// environment.
pub fn select_for_shim(program: &str) -> Result<ShimSelection> {
    match select()? {
        Some(s) if s.shims.iter().any(|p| p == program) => Ok(ShimSelection::Connection(s)),
        Some(_) => Ok(ShimSelection::Unlisted),
        None if legacy_environment() => Ok(ShimSelection::Environment),
        None => anyhow::bail!("no active enclo services; start services on the host"),
    }
}
fn legacy_environment() -> bool {
    std::env::var_os("ENCLO_SECRETS_SOCKET").is_some() || std::env::var_os("ENCLO_PROXY").is_some()
}
/// The published settings, when their generation is present and trusted.
/// They take precedence over services inherited through the environment, which
/// may belong to a connection that has since been replaced.
fn select() -> Result<Option<Settings>> {
    let root = root()?;
    let path = root.join(ACTIVE);
    if fs::symlink_metadata(&path).is_ok() {
        directory(&root, true)?;
        let settings = read(&path)?;
        if trusted_generation(&settings.generation) {
            return Ok(Some(settings));
        }
    }
    // Without published services, an installed client has nothing to use
    // unless the session environment carries services itself.
    ensure!(
        legacy_environment() || fs::symlink_metadata(root.join("installed-client")).is_err(),
        "no active enclo services; start services on the host"
    );
    Ok(None)
}
