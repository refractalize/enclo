use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
};
fn command(home: &std::path::Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_enclo-container-client"));
    cmd.env("HOME", home);
    for name in ["ENCLO_CONNECTION", "ENCLO_PROXY", "ENCLO_SECRETS_SOCKET"] {
        cmd.env_remove(name);
    }
    cmd
}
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
    let mut child = command(home)
        .args(["service-install", name])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let settings = serde_json::json!({"generation":generation,"env":{"ENCLO_PROXY":format!("http://fixture-{name}@127.0.0.1:18080")}, "skill_directories": directories, "shims": shims});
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
fn skills_follow_configuration_and_shared_generation_ownership() {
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
    assert!(
        install_skills(home.path(), "other", b.path(), &[".agents/skills"])
            .status
            .success()
    );
    // Reinstall is idempotent; removing a destination reconciles just that path.
    assert!(
        install_skills(home.path(), "work", a.path(), &[".agents/skills"])
            .status
            .success()
    );
    assert!(!claude.exists());
    remove(home.path(), "work", b.path());
    assert!(agents.exists());
    remove(home.path(), "work", a.path());
    assert!(
        agents.exists(),
        "another connection still needs the shared skill"
    );
    // Removing the skill configuration from the final owner removes the file.
    assert!(install(home.path(), "other", b.path()).status.success());
    assert!(!agents.exists());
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
fn removing_one_connection_does_not_rewrite_another_connections_edited_skill() {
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
fn installed_client_discovers_selects_refreshes_and_withdraws_settings() {
    let home = tempfile::tempdir().unwrap();
    let a = tempfile::Builder::new()
        .prefix("enclo-svc.")
        .tempdir_in("/tmp")
        .unwrap();
    let b = tempfile::Builder::new()
        .prefix("enclo-svc.")
        .tempdir_in("/tmp")
        .unwrap();
    assert!(install(home.path(), "work", a.path()).status.success());
    let binary = home.path().join(".local/bin/enclo");
    assert!(binary.exists());
    let active = home
        .path()
        .join(".local/state/enclo/connections/work/active.json");
    assert_eq!(
        fs::metadata(&active).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let result = command(home.path())
        .args(["proxy", "--env"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(String::from_utf8_lossy(&result.stdout).contains("fixture-work"));
    assert!(install(home.path(), "other", b.path()).status.success());
    let ambiguous = command(home.path())
        .args(["proxy", "--env"])
        .output()
        .unwrap();
    assert!(!ambiguous.status.success());
    assert!(String::from_utf8_lossy(&ambiguous.stderr).contains("multiple active"));
    let selected = command(home.path())
        .args(["--connection", "work", "proxy", "--env"])
        .output()
        .unwrap();
    assert!(selected.status.success());
    assert!(String::from_utf8_lossy(&selected.stdout).contains("fixture-work"));
    // An old owner cannot withdraw another generation's settings.
    assert!(command(home.path())
        .args(["service-remove", "work"])
        .arg(b.path())
        .status()
        .unwrap()
        .success());
    assert!(active.exists());
    assert!(command(home.path())
        .args(["service-remove", "work"])
        .arg(a.path())
        .status()
        .unwrap()
        .success());
    assert!(!active.exists());
    assert!(binary.exists());
    assert!(command(home.path())
        .args(["service-remove", "other"])
        .arg(b.path())
        .status()
        .unwrap()
        .success());
    let stopped = command(home.path())
        .args(["proxy", "--env"])
        .output()
        .unwrap();
    assert!(!stopped.status.success());
    assert!(String::from_utf8_lossy(&stopped.stderr).contains("no active enclo services"));
}
#[test]
fn installer_preserves_unmanaged_client_and_rejects_unsafe_settings() {
    let home = tempfile::tempdir().unwrap();
    fs::create_dir_all(home.path().join(".local/bin")).unwrap();
    let binary = home.path().join(".local/bin/enclo");
    fs::write(&binary, "user's executable").unwrap();
    let generation = tempfile::Builder::new()
        .prefix("enclo-svc.")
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
        cmd.env("HOME", home.path())
            .env("PATH", &path)
            .env("NO_PROXY", "github.com");
        for name in [
            "ENCLO_CONNECTION",
            "ENCLO_PROXY",
            "ENCLO_SECRETS_SOCKET",
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "GH_CONFIG_DIR",
            "XDG_CONFIG_HOME",
        ] {
            cmd.env_remove(name);
        }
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
        format!("arg=<api>\narg=<two words>\narg=<>\nproxy={proxy}\nhttps={proxy}\nno_proxy=\ntoken=enclo-proxy-placeholder\n")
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
fn shim_links_follow_the_programs_active_connections_list() {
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
    assert!(
        install_with(home.path(), "other", b.path(), &[], &["npm", "uv"])
            .status
            .success()
    );
    assert_eq!(
        (link("gh"), link("npm"), link("uv")),
        (enclo.clone(), enclo.clone(), enclo.clone())
    );
    // Republishing without gh withdraws only gh; other still wants npm.
    assert!(install_with(home.path(), "work", a.path(), &[], &[])
        .status
        .success());
    assert_eq!((link("gh"), link("npm")), (None, enclo.clone()));
    remove(home.path(), "other", b.path());
    assert_eq!((link("npm"), link("uv")), (None, None));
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
        "#!/bin/sh\nprintf 'proxy=%s\\n' \"$HTTPS_PROXY\"\n",
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let output = Command::new(bin.join("curl-test"))
        .env("HOME", home.path())
        .env(
            "PATH",
            format!("{}:{}", bin.display(), real.path().display()),
        )
        .env_remove("ENCLO_PROXY")
        .env_remove("ENCLO_CONNECTION")
        .env_remove("HTTPS_PROXY")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"proxy=\n");
}
