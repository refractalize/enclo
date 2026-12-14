use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
};
fn command(home: &std::path::Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_enclo-container-client"));
    cmd.env("HOME", home);
    for name in CLEARED {
        cmd.env_remove(name);
    }
    cmd
}
/// Variables of the test's own environment that would change the client's
/// behavior or the fixtures' output.
const CLEARED: &[&str] = &[
    "ENCLO_CONNECTION",
    "ENCLO_PROXY",
    "ENCLO_SECRETS_SOCKET",
    "ENCLO_WEB_SOCKET",
    "ENCLO_TUNNEL_SOCKET",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "http_proxy",
    "https_proxy",
    "NO_PROXY",
    "no_proxy",
    "SSL_CERT_FILE",
    "REQUESTS_CA_BUNDLE",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_CONFIG_DIR",
    "XDG_CONFIG_HOME",
];
fn install(
    home: &std::path::Path,
    name: &str,
    generation: &std::path::Path,
) -> std::process::Output {
    install_skills(home, name, generation, &[])
}
fn install_skills(
    home: &std::path::Path,
    name: &str,
    generation: &std::path::Path,
    directories: &[&str],
) -> std::process::Output {
    install_with(home, name, generation, directories, &[])
}
fn install_with(
    home: &std::path::Path,
    name: &str,
    generation: &std::path::Path,
    directories: &[&str],
    shims: &[&str],
) -> std::process::Output {
    let settings = serde_json::json!({"generation":generation,"env":{"ENCLO_PROXY":format!("http://fixture-{name}@127.0.0.1:18080")}, "skill_directories": directories, "shims": shims});
    install_json(home, name, &settings)
}
fn install_json(
    home: &std::path::Path,
    name: &str,
    settings: &serde_json::Value,
) -> std::process::Output {
    let mut child = command(home)
        .args(["service-install", name])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(settings.to_string().as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn generation() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("enclo-svc.")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .unwrap()
}
fn remove(home: &std::path::Path, name: &str, generation: &std::path::Path) {
    let result = command(home)
        .args(["service-remove", name])
        .arg(generation)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn skills_follow_the_active_connections_configuration() {
    let home = tempfile::tempdir().unwrap();
    let a = generation();
    let b = generation();
    let agents = home.path().join(".agents/skills/enclo/SKILL.md");
    let claude = home.path().join(".claude/skills/enclo/SKILL.md");
    let result = install_skills(
        home.path(),
        "work",
        a.path(),
        &[".agents/skills", ".claude/skills"],
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fs::read(&agents).unwrap(), fs::read(&claude).unwrap());
    assert!(!fs::read_to_string(&agents)
        .unwrap()
        .contains("fixture-work"));
    // Reinstall is idempotent; removing a destination reconciles just that path.
    assert!(
        install_skills(home.path(), "work", a.path(), &[".agents/skills"])
            .status
            .success()
    );
    assert!(agents.exists() && !claude.exists());
    // A replacing connection's configuration is the only one that counts.
    assert!(
        install_skills(home.path(), "other", b.path(), &[".claude/skills"])
            .status
            .success()
    );
    assert!(!agents.exists() && claude.exists());
    // The replaced connection cannot withdraw them.
    remove(home.path(), "work", a.path());
    assert!(claude.exists());
    assert!(install(home.path(), "other", b.path()).status.success());
    assert!(!claude.exists());
    assert!(
        install_skills(home.path(), "other", b.path(), &[".claude/skills"])
            .status
            .success()
    );
    remove(home.path(), "other", b.path());
    assert!(!claude.exists());
}

#[test]
fn skills_preserve_unmanaged_edited_and_symlinked_files() {
    let home = tempfile::tempdir().unwrap();
    let a = generation();
    let skill = home.path().join(".claude/skills/enclo/SKILL.md");
    fs::create_dir_all(skill.parent().unwrap()).unwrap();
    fs::write(&skill, "personal instructions").unwrap();
    assert!(!install_skills(
        home.path(),
        "work",
        a.path(),
        &[".agents/skills", ".claude/skills"]
    )
    .status
    .success());
    assert!(!home.path().join(".agents/skills/enclo/SKILL.md").exists());
    assert_eq!(fs::read_to_string(&skill).unwrap(), "personal instructions");
    fs::remove_file(&skill).unwrap();
    assert!(
        install_skills(home.path(), "work", a.path(), &[".claude/skills"])
            .status
            .success()
    );
    fs::write(&skill, "edited instructions").unwrap();
    assert!(
        !install_skills(home.path(), "work", a.path(), &[".claude/skills"])
            .status
            .success()
    );
    remove(home.path(), "work", a.path());
    assert_eq!(fs::read_to_string(&skill).unwrap(), "edited instructions");
    fs::remove_file(&skill).unwrap();
    let external = home.path().join("personal.md");
    fs::write(&external, "keep").unwrap();
    std::os::unix::fs::symlink(&external, &skill).unwrap();
    assert!(
        !install_skills(home.path(), "work", a.path(), &[".claude/skills"])
            .status
            .success()
    );
    assert_eq!(fs::read_to_string(&external).unwrap(), "keep");
    assert!(
        !install_skills(home.path(), "work", a.path(), &["../outside"])
            .status
            .success()
    );
}

#[test]
fn withdrawing_skills_preserves_an_edited_skill() {
    let home = tempfile::tempdir().unwrap();
    let a = generation();
    let b = generation();
    for (name, generation) in [("work", a.path()), ("other", b.path())] {
        assert!(
            install_skills(home.path(), name, generation, &[".agents/skills"])
                .status
                .success()
        );
    }
    let skill = home.path().join(".agents/skills/enclo/SKILL.md");
    fs::write(&skill, "personal edit").unwrap();
    remove(home.path(), "work", a.path());
    assert_eq!(fs::read_to_string(&skill).unwrap(), "personal edit");
    remove(home.path(), "other", b.path());
    assert_eq!(fs::read_to_string(&skill).unwrap(), "personal edit");
}

#[test]
fn skills_restore_missing_files_and_upgrade_owned_content() {
    let home = tempfile::tempdir().unwrap();
    let a = generation();
    let directories = &[".agents/skills"];
    assert!(install_skills(home.path(), "work", a.path(), directories)
        .status
        .success());
    let skill = home.path().join(".agents/skills/enclo/SKILL.md");
    let expected = fs::read(&skill).unwrap();
    let manifest = home.path().join(".local/state/enclo/installed-skills.json");
    fs::write(&skill, "previous release").unwrap();
    fs::write(
        &manifest,
        serde_json::to_vec(&serde_json::json!({".agents/skills": "previous release"})).unwrap(),
    )
    .unwrap();
    assert!(install_skills(home.path(), "work", a.path(), directories)
        .status
        .success());
    assert_eq!(fs::read(&skill).unwrap(), expected);
    fs::remove_file(&skill).unwrap();
    assert!(install_skills(home.path(), "work", a.path(), directories)
        .status
        .success());
    assert_eq!(fs::read(&skill).unwrap(), expected);
    fs::remove_file(&skill).unwrap();
    remove(home.path(), "work", a.path());
}
#[test]
fn installed_client_discovers_replaces_and_withdraws_settings() {
    let home = tempfile::tempdir().unwrap();
    let (a, b) = (generation(), generation());
    // Settings left by a version that allowed several connections per target.
    let legacy = home.path().join(".local/state/enclo/connections/old");
    fs::create_dir_all(&legacy).unwrap();
    for dir in [
        legacy.parent().unwrap(),
        legacy.parent().unwrap().parent().unwrap(),
        &legacy,
    ] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs::write(legacy.join("active.json"), "{}").unwrap();
    fs::set_permissions(
        legacy.join("active.json"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let result = install(home.path(), "work", a.path());
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(!legacy.parent().unwrap().exists());
    let binary = home.path().join(".local/bin/enclo");
    assert!(binary.exists());
    let active = home.path().join(".local/state/enclo/active.json");
    assert_eq!(
        fs::metadata(&active).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let env = |args: &[&str], extra: &[(&str, &str)]| {
        let mut cmd = command(home.path());
        cmd.args(args)
            .args(["proxy", "--env"])
            .envs(extra.iter().copied());
        let result = cmd.output().unwrap();
        if result.status.success() {
            String::from_utf8_lossy(&result.stdout).into_owned()
        } else {
            String::from_utf8_lossy(&result.stderr).into_owned()
        }
    };
    assert!(env(&[], &[]).contains("fixture-work"));
    // A replacing connection's settings take over.
    assert!(install(home.path(), "other", b.path()).status.success());
    assert!(env(&[], &[]).contains("fixture-other"));
    // Old selectors, and services inherited by an older shell, are ignored.
    assert!(env(&["--connection", "work"], &[]).contains("fixture-other"));
    assert!(env(
        &[],
        &[
            ("ENCLO_CONNECTION", "work"),
            ("ENCLO_PROXY", "http://fixture-work@127.0.0.1:18080")
        ]
    )
    .contains("fixture-other"));
    // The replaced connection cannot withdraw them, by any generation.
    for generation in [a.path(), b.path()] {
        remove(home.path(), "work", generation);
        assert!(active.exists());
    }
    remove(home.path(), "other", a.path());
    assert!(active.exists());
    remove(home.path(), "other", b.path());
    assert!(!active.exists());
    assert!(binary.exists());
    assert!(env(&[], &[]).contains("no active enclo services"));
}

#[test]
fn installer_preserves_unmanaged_client_and_rejects_unsafe_settings() {
    let home = tempfile::tempdir().unwrap();
    fs::create_dir_all(home.path().join(".local/bin")).unwrap();
    let binary = home.path().join(".local/bin/enclo");
    fs::write(&binary, "user's executable").unwrap();
    let generation = tempfile::Builder::new()
        .prefix("enclo-svc.")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .unwrap();
    let rejected = install(home.path(), "work", generation.path());
    assert!(!rejected.status.success());
    assert_eq!(fs::read_to_string(binary).unwrap(), "user's executable");
    assert!(!install(home.path(), "../escape", generation.path())
        .status
        .success());
}

#[test]
fn component_commands_use_the_selected_generation_and_preserve_arguments() {
    let home = tempfile::tempdir().unwrap();
    let generation = generation();
    let commands = generation.path().join("commands");
    fs::create_dir(&commands).unwrap();
    fs::set_permissions(&commands, fs::Permissions::from_mode(0o700)).unwrap();
    let executable = commands.join("enclo-example");
    fs::write(&executable, "#!/bin/sh\nprintf '<%s>\\n' \"$@\"\n").unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(install(home.path(), "work", generation.path())
        .status
        .success());
    let run = command(home.path())
        .args([
            "--connection",
            "work",
            "example",
            "two words",
            "--",
            "-x",
            "",
        ])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(run.stdout, b"<two words>\n<-->\n<-x>\n<>\n");
    let help = command(home.path())
        .args(["--connection=work", "--help"])
        .output()
        .unwrap();
    assert!(String::from_utf8(help.stdout)
        .unwrap()
        .contains("Available commands: example"));
    let unavailable = command(home.path())
        .args(["--connection", "work", "get", "TOKEN"])
        .output()
        .unwrap();
    assert!(!unavailable.status.success());
    assert!(String::from_utf8(unavailable.stderr)
        .unwrap()
        .contains("does not provide get"));
}

#[test]
fn installed_gh_shim_runs_the_real_gh_through_the_active_proxy() {
    let home = tempfile::tempdir().unwrap();
    let generation = generation();
    assert!(
        install_with(home.path(), "work", generation.path(), &[], &["gh"])
            .status
            .success()
    );
    let bin = home.path().join(".local/bin");
    assert_eq!(
        fs::read_link(bin.join("gh")).unwrap(),
        std::path::Path::new("../libexec/enclo/enclo-proxy-shim")
    );
    let real = tempfile::tempdir().unwrap();
    let gh = real.path().join("gh");
    fs::write(
        &gh,
        "#!/bin/sh\nprintf 'arg=<%s>\\n' \"$@\"\n\
         printf 'proxy=%s\\nhttps=%s\\nno_proxy=%s\\ntoken=%s\\n' \"$HTTP_PROXY\" \"$https_proxy\" \"$NO_PROXY\" \"$GH_TOKEN\"\n",
    )
    .unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}:/usr/bin:/bin", bin.display(), real.path().display());
    let run = |extra: &[(&str, &str)]| {
        let mut cmd = Command::new(bin.join("gh"));
        for name in CLEARED {
            cmd.env_remove(name);
        }
        cmd.env("HOME", home.path())
            .env("PATH", &path)
            .env("NO_PROXY", "github.com");
        for (k, v) in extra {
            cmd.env(k, v);
        }
        let output = cmd.args(["api", "two words", ""]).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        (
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };
    let (out, err) = run(&[]);
    let proxy = "http://fixture-work@127.0.0.1:18080";
    assert_eq!(
        out,
        format!("arg=<api>\narg=<two words>\narg=<>\nproxy={proxy}\nhttps={proxy}\nno_proxy=github.com,localhost,127.0.0.1,::1\ntoken=enclo-proxy-placeholder\n")
    );
    assert_eq!(err, "");
    // An existing gh login is left in charge.
    let (out, _) = run(&[("GH_TOKEN", "mine")]);
    assert!(out.contains("token=mine\n"), "{out}");
    // With the services gone (their generation removed without withdrawing the
    // settings) the real gh still runs, unproxied.
    fs::remove_dir(generation.path()).unwrap();
    let (out, err) = run(&[]);
    assert!(
        out.contains("proxy=\n")
            && out.contains("no_proxy=github.com\n")
            && out.contains("token=\n"),
        "{out}"
    );
    assert!(err.contains("running gh without the enclo proxy"), "{err}");
}

#[test]
fn installer_preserves_a_users_own_gh() {
    let home = tempfile::tempdir().unwrap();
    fs::create_dir_all(home.path().join(".local/bin")).unwrap();
    let gh = home.path().join(".local/bin/gh");
    fs::write(&gh, "user's gh").unwrap();
    let generation = generation();
    assert!(
        install_with(home.path(), "work", generation.path(), &[], &["gh"])
            .status
            .success()
    );
    assert_eq!(fs::read_to_string(&gh).unwrap(), "user's gh");
    remove(home.path(), "work", generation.path());
    assert_eq!(fs::read_to_string(gh).unwrap(), "user's gh");
}

#[test]
fn shim_links_follow_the_programs_the_active_connection_lists() {
    let home = tempfile::tempdir().unwrap();
    let bin = home.path().join(".local/bin");
    let link = |name: &str| fs::read_link(bin.join(name)).ok();
    let enclo = Some(std::path::PathBuf::from(
        "../libexec/enclo/enclo-proxy-shim",
    ));
    let (a, b) = (generation(), generation());
    assert!(install(home.path(), "work", a.path()).status.success());
    assert_eq!(link("gh"), None);
    assert!(
        install_with(home.path(), "work", a.path(), &[], &["gh", "npm"])
            .status
            .success()
    );
    assert_eq!((link("gh"), link("npm")), (enclo.clone(), enclo.clone()));
    // A replacing connection's list is the only one that counts.
    assert!(
        install_with(home.path(), "other", b.path(), &[], &["npm", "uv"])
            .status
            .success()
    );
    assert_eq!(
        (link("gh"), link("npm"), link("uv")),
        (None, enclo.clone(), enclo.clone())
    );
    assert!(install_with(home.path(), "other", b.path(), &[], &["uv"])
        .status
        .success());
    assert_eq!((link("npm"), link("uv")), (None, enclo.clone()));
    remove(home.path(), "other", b.path());
    assert_eq!(link("uv"), None);
    assert!(bin.join("enclo").is_file());
    let direct = Command::new(home.path().join(".local/libexec/enclo/enclo-proxy-shim"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(!direct.status.success());
    assert!(String::from_utf8_lossy(&direct.stderr).contains("through a link named after"));
    for bad in ["enclo", "enclo-web", "../escape"] {
        assert!(
            !install_with(home.path(), "work", a.path(), &[], &[bad])
                .status
                .success(),
            "{bad}"
        );
    }
}

#[test]
fn shim_runs_unlisted_programs_without_the_proxy() {
    let home = tempfile::tempdir().unwrap();
    let generation = generation();
    assert!(
        install_with(home.path(), "work", generation.path(), &[], &["gh"])
            .status
            .success()
    );
    let bin = home.path().join(".local/bin");
    // A link no connection asked for (for example left by an older client).
    std::os::unix::fs::symlink("../libexec/enclo/enclo-proxy-shim", bin.join("curl-test")).unwrap();
    let real = tempfile::tempdir().unwrap();
    let program = real.path().join("curl-test");
    fs::write(
        &program,
        "#!/bin/sh\nprintf 'proxy=%s\\nca=%s\\nno_proxy=%s\\n' \"$HTTPS_PROXY\" \"$SSL_CERT_FILE\" \"$NO_PROXY\"\n",
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let mut cmd = Command::new(bin.join("curl-test"));
    for name in CLEARED {
        cmd.env_remove(name);
    }
    // The user's own proxy and CA settings reach an unproxied program intact.
    let output = cmd
        .env("HOME", home.path())
        .env(
            "PATH",
            format!("{}:{}", bin.display(), real.path().display()),
        )
        .env("HTTPS_PROXY", "http://user-proxy:3128")
        .env("SSL_CERT_FILE", "/user/ca.pem")
        .env("NO_PROXY", "internal")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "proxy=http://user-proxy:3128\nca=/user/ca.pem\nno_proxy=internal\n"
    );
    assert!(output.stderr.is_empty());
}

fn euid() -> u32 {
    unsafe { libc::geteuid() }
}

/// A real program on PATH after the shims that prints the proxy it was given.
fn proxy_printer(dir: &std::path::Path, name: &str) {
    let program = dir.join(name);
    fs::write(
        &program,
        "#!/bin/sh\nprintf 'proxy=%s\\nca=%s\\n' \"$HTTPS_PROXY\" \"$SSL_CERT_FILE\"\n",
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
}

fn run_shim(
    home: &std::path::Path,
    real: &std::path::Path,
    name: &str,
    extra: &[(&str, &str)],
) -> (String, String) {
    let bin = home.join(".local/bin");
    let mut cmd = Command::new(bin.join(name));
    for var in CLEARED {
        cmd.env_remove(var);
    }
    cmd.env("HOME", home)
        .env("PATH", format!("{}:{}", bin.display(), real.display()));
    for (k, v) in extra {
        cmd.env(k, v);
    }
    let output = cmd.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    (
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

#[test]
fn shim_uses_the_active_connection_over_an_inherited_one() {
    let home = tempfile::tempdir().unwrap();
    let (a, b) = (generation(), generation());
    let ca = b.path().join("ca-bundle.pem");
    assert!(
        install_with(home.path(), "work", a.path(), &[], &["gh", "uv"])
            .status
            .success()
    );
    let real = tempfile::tempdir().unwrap();
    for name in ["gh", "npm", "uv"] {
        proxy_printer(real.path(), name);
    }
    let user = [("SSL_CERT_FILE", "/user/ca.pem")];
    let (out, err) = run_shim(home.path(), real.path(), "gh", &user);
    // work publishes no CA bundle, so the user's is withdrawn for its proxy.
    assert_eq!(out, "proxy=http://fixture-work@127.0.0.1:18080\nca=\n");
    assert_eq!(err, "");
    let other = serde_json::json!({
        "generation": b.path(),
        "env": {
            "ENCLO_PROXY": "http://fixture-other@127.0.0.1:18081",
            "SSL_CERT_FILE": ca,
        },
        "shims": ["npm", "uv"],
    });
    let result = install_json(home.path(), "other", &other);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    // A shell opened by the replaced connection still carries its services
    // and selection; the shim switches to the active connection silently.
    let inherited = [
        ("SSL_CERT_FILE", "/user/ca.pem"),
        ("ENCLO_CONNECTION", "work"),
        ("ENCLO_PROXY", "http://fixture-work@127.0.0.1:18080"),
    ];
    let expected = format!(
        "proxy=http://fixture-other@127.0.0.1:18081\nca={}\n",
        ca.display()
    );
    for program in ["npm", "uv"] {
        let (out, err) = run_shim(home.path(), real.path(), program, &inherited);
        assert_eq!(out, expected);
        assert_eq!(err, "");
    }
    // The active connection doesn't list gh (its link is gone).
    assert!(fs::read_link(home.path().join(".local/bin/gh")).is_err());
    // Once the active generation is gone, a session's own services are used.
    fs::remove_dir(b.path()).unwrap();
    let (out, err) = run_shim(home.path(), real.path(), "uv", &inherited);
    assert_eq!(
        out,
        "proxy=http://fixture-work@127.0.0.1:18080\nca=/user/ca.pem\n"
    );
    assert_eq!(err, "");
    let (out, err) = run_shim(home.path(), real.path(), "uv", &user);
    assert_eq!(out, "proxy=\nca=/user/ca.pem\n");
    assert!(err.contains("no active enclo services"), "{err}");
}

#[test]
fn installing_refuses_unsafe_published_settings() {
    let home = tempfile::tempdir().unwrap();
    let (a, b) = (generation(), generation());
    assert!(install_with(home.path(), "other", b.path(), &[], &["npm"])
        .status
        .success());
    let active = home.path().join(".local/state/enclo/active.json");
    fs::set_permissions(&active, fs::Permissions::from_mode(0o644)).unwrap();
    let result = install_with(home.path(), "work", a.path(), &[], &["gh"]);
    assert!(!result.status.success());
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("must be a private file"),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(fs::read_link(home.path().join(".local/bin/gh")).is_err());
}

/// The client's verdict on a generation.
fn selection(home: &std::path::Path) -> String {
    let o = command(home).args(["proxy", "--env"]).output().unwrap();
    if o.status.success() {
        String::from_utf8_lossy(&o.stdout).into_owned()
    } else {
        String::from_utf8_lossy(&o.stderr).into_owned()
    }
}

#[test]
fn generations_must_be_private_real_directories_owned_by_the_user() {
    let home = tempfile::tempdir().unwrap();
    let generation = generation();
    let path = generation.path();
    assert!(install(home.path(), "work", path).status.success());
    let trusted = |home: &std::path::Path| selection(home).contains("fixture-work");
    assert!(trusted(home.path()));
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    let verdict = selection(home.path());
    assert!(verdict.contains("no active enclo services"), "{verdict}");
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(trusted(home.path()));

    // The commands directory is held to the same standard.
    let commands = path.join("commands");
    fs::create_dir(&commands).unwrap();
    let example = commands.join("enclo-example");
    fs::write(&example, "#!/bin/sh\necho ran\n").unwrap();
    fs::set_permissions(&example, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&commands, fs::Permissions::from_mode(0o750)).unwrap();
    assert!(!trusted(home.path()));
    let run = command(home.path()).arg("example").output().unwrap();
    assert!(!run.status.success());
    assert!(!String::from_utf8_lossy(&run.stdout).contains("ran"));
    fs::set_permissions(&commands, fs::Permissions::from_mode(0o700)).unwrap();
    let run = command(home.path()).arg("example").output().unwrap();
    assert_eq!(run.stdout, b"ran\n");
    // A symlinked component is not run.
    fs::rename(&example, path.join("example")).unwrap();
    std::os::unix::fs::symlink(path.join("example"), &example).unwrap();
    let run = command(home.path()).arg("example").output().unwrap();
    assert!(String::from_utf8_lossy(&run.stderr).contains("does not provide example"));
    fs::remove_file(&example).unwrap();
    // A symlinked commands directory is rejected.
    let elsewhere = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    fs::remove_dir(&commands).unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), &commands).unwrap();
    assert!(!trusted(home.path()));
    fs::remove_file(&commands).unwrap();
    assert!(trusted(home.path()));

    // A symlink named like a generation, even to a private directory, is not one.
    let link = std::path::PathBuf::from(format!("{}-link", path.display()));
    std::os::unix::fs::symlink(path, &link).unwrap();
    let other = tempfile::tempdir().unwrap();
    assert!(install(other.path(), "work", &link).status.success());
    let verdict = selection(other.path());
    fs::remove_file(&link).unwrap();
    assert!(verdict.contains("no active enclo services"), "{verdict}");

    // A generation owned by someone else. Only root can create one here.
    if euid() == 0 {
        chown(path, 65534, 65534);
        assert!(!trusted(home.path()));
        chown(path, 0, 0);
        assert!(trusted(home.path()));
    }
}

fn chown(path: &std::path::Path, uid: u32, gid: u32) {
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::lchown(c.as_ptr(), uid, gid) }, 0);
}

#[test]
fn installation_accepts_symlinked_and_user_group_writable_directories() {
    let home = tempfile::tempdir().unwrap();
    let generation = generation();
    // ~/.claude managed from a dotfiles tree, as stow or home-manager do.
    let dotfiles = home.path().join("dotfiles/claude");
    fs::create_dir_all(&dotfiles).unwrap();
    std::os::unix::fs::symlink(&dotfiles, home.path().join(".claude")).unwrap();
    // umask 002 on a user-private-group system.
    let local = home.path().join(".local");
    fs::create_dir(&local).unwrap();
    fs::set_permissions(&local, fs::Permissions::from_mode(0o775)).unwrap();
    let result = install_skills(home.path(), "work", generation.path(), &[".claude/skills"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(dotfiles.join("skills/enclo/SKILL.md").is_file());
    remove(home.path(), "work", generation.path());
    assert!(!dotfiles.join("skills/enclo/SKILL.md").exists());

    // World-writable directories, directly or behind a link, are refused.
    fs::set_permissions(&dotfiles, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(
        !install_skills(home.path(), "work", generation.path(), &[".claude/skills"])
            .status
            .success()
    );
    fs::set_permissions(&dotfiles, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&local, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(!install(home.path(), "work", generation.path())
        .status
        .success());
    fs::set_permissions(&local, fs::Permissions::from_mode(0o775)).unwrap();
    assert!(install(home.path(), "work", generation.path())
        .status
        .success());

    // Group-writable through another group, or owned by someone else, is
    // refused. Only root can arrange that here.
    if euid() == 0 {
        chown(&local, 0, 65534);
        assert!(!install(home.path(), "work", generation.path())
            .status
            .success());
        fs::set_permissions(&local, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(install(home.path(), "work", generation.path())
            .status
            .success());
        chown(&dotfiles, 65534, 65534);
        assert!(
            !install_skills(home.path(), "work", generation.path(), &[".claude/skills"])
                .status
                .success()
        );
    }
}
#[test]
fn service_hold_claims_the_target_until_stdin_closes() {
    use std::io::{BufRead, BufReader};
    let home = tempfile::tempdir().unwrap();
    let hold = |name: &str, start: &str| {
        command(home.path())
            .args(["service-hold", name, "laptop", start])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let first_line = |child: &mut std::process::Child| {
        let mut line = String::new();
        BufReader::new(child.stdout.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        serde_json::from_str::<serde_json::Value>(&line).unwrap()
    };
    let mut owner = hold("work", "aa01");
    assert_eq!(first_line(&mut owner)["status"], "held");
    let root = home.path().join(".local/state/enclo");
    let record: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("owner.json")).unwrap()).unwrap();
    assert_eq!(record["connection"], "work");
    assert_eq!(record["computer"], "laptop");
    assert_eq!(
        fs::metadata(root.join("owner.lock"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );

    // A second connection is refused and told who owns the target.
    let mut other = hold("personal", "bb02");
    let reply = first_line(&mut other);
    assert_eq!(reply["status"], "busy");
    assert_eq!(reply["owner"]["connection"], "work");
    assert_eq!(reply["owner"]["computer"], "laptop");
    assert!(reply["owner"]["started"].as_u64().is_some());
    assert_eq!(other.wait().unwrap().code(), Some(3));

    // Closing stdin releases the claim and withdraws the record.
    drop(owner.stdin.take());
    assert!(owner.wait().unwrap().success());
    assert!(!root.join("owner.json").exists());
    let mut next = hold("personal", "cc03");
    assert_eq!(first_line(&mut next)["status"], "held");
    drop(next.stdin.take());
    assert!(next.wait().unwrap().success());

    // A killed holder still releases the lock; its stale record is replaced.
    let mut killed = hold("work", "dd04");
    assert_eq!(first_line(&mut killed)["status"], "held");
    killed.kill().unwrap();
    killed.wait().unwrap();
    let mut after = hold("personal", "ee05");
    assert_eq!(first_line(&mut after)["status"], "held");
    let record: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("owner.json")).unwrap()).unwrap();
    assert_eq!(record["start"], "ee05");
    drop(after.stdin.take());
    after.wait().unwrap();

    for args in [
        ["bad name", "laptop", "aa"],
        ["work", "", "aa"],
        ["work", "laptop", "not-hex"],
    ] {
        let output = command(home.path())
            .arg("service-hold")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(!output.status.success(), "{args:?}");
    }
}
#[test]
fn service_hold_replace_evicts_the_owner_gracefully_or_by_force() {
    use std::io::{BufRead, BufReader};
    let home = tempfile::tempdir().unwrap();
    let hold = |name: &str, start: &str, replace: bool| {
        let mut cmd = command(home.path());
        cmd.args(["service-hold", name, "laptop", start]);
        if replace {
            cmd.arg("--replace");
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let lines = |child: &mut std::process::Child| {
        BufReader::new(child.stdout.take().unwrap())
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(&line.unwrap()).unwrap())
    };
    let record = || -> serde_json::Value {
        serde_json::from_slice(
            &fs::read(home.path().join(".local/state/enclo/owner.json")).unwrap(),
        )
        .unwrap()
    };

    // The owner notices the eviction marker, reports who replaced it and exits.
    let mut owner = hold("work", "aa01", false);
    let mut owner_lines = lines(&mut owner);
    assert_eq!(owner_lines.next().unwrap()["status"], "held");
    let mut replacer = hold("personal", "bb02", true);
    let mut replacer_lines = lines(&mut replacer);
    assert_eq!(replacer_lines.next().unwrap()["status"], "held");
    let notice = owner_lines.next().unwrap();
    assert_eq!(notice["status"], "replaced");
    assert_eq!(notice["by"]["connection"], "personal");
    assert_eq!(notice["by"]["computer"], "laptop");
    assert!(owner.wait().unwrap().success());
    assert_eq!(record()["connection"], "personal");
    assert!(!home.path().join(".local/state/enclo/evicted.json").exists());

    // A holder that can't respond (stopped here) is killed after a grace period.
    let pid = record()["pid"].as_i64().unwrap() as i32;
    assert_eq!(pid as u32, replacer.id());
    unsafe { libc::kill(pid, libc::SIGSTOP) };
    let started = std::time::Instant::now();
    let mut forced = hold("work", "cc03", true);
    assert_eq!(lines(&mut forced).next().unwrap()["status"], "held");
    assert!(started.elapsed() >= std::time::Duration::from_secs(4));
    assert!(!replacer.wait().unwrap().success());
    assert_eq!(record()["connection"], "work");
    drop(forced.stdin.take());
    assert!(forced.wait().unwrap().success());
}
