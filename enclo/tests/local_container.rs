//! Provider contract tests: fake Podman/SSH, real keys, no host services.
use rand_core::RngCore;
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Output},
};
struct Fixture {
    dir: PathBuf,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}
impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("elc-{:x}", rand_core::OsRng.next_u64()));
        for sub in ["bin", "config/hosts", "config/connections"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        // macOS temp_dir() is under /var, a symlink to /private/var; enclo resolves it.
        let dir = dir.canonicalize().unwrap();
        fs::write(dir.join("config/hosts/dev.toml"), "[container]\nimage='fixture:latest'\nvolumes=['volume:/home/dev']\n[ssh]\nuser='dev'\n").unwrap();
        fs::write(
            dir.join("config/connections/work.toml"),
            "[target]\nhost='dev'\n",
        )
        .unwrap();
        fs::write(dir.join("bin/podman"), r#"#!/usr/bin/python3
import sys, os, json, subprocess
from pathlib import Path
root = Path(os.environ['FIXTURE'])
a = sys.argv[1:]
# Linux pins the local engine; the macOS client always uses its Podman machine.
if sys.platform.startswith('linux'): assert a.pop(0) == '--remote=false', a
else: assert a[:1] != ['--remote=false'], a  # nested podman inside the container may pin it
if a[:1] == ['info']:
    print(json.dumps({'host': {'security': {'rootless': True}, 'idMappings': {'uidmap': [
        {'container_id': 0, 'host_id': os.getuid(), 'size': 1}]}}}))
    sys.exit(0)
with (root/'calls').open('a') as f: f.write(json.dumps(a)+'\n')
def volume_file(name):
    if name.startswith('enclo-home-') and name.endswith('-dev'): return root/'volume.json'
    return root/('volume-'+name+'.json')
def volume_data(name):
    if name.startswith('enclo-home-') and name.endswith('-dev'): return root/'home'
    return root/('data-'+name)
p = root/'machine.json'
v = json.loads(p.read_text()) if p.exists() else None
if a[:2] == ['container','exists']: sys.exit(0 if v and v.get('Name',a[2])==a[2] else 1)
if a[:2] == ['image','inspect']:
    if a[2] == 'missing:latest': sys.exit(125)
    print('{}')
elif a[:2] == ['image','exists']:
    # remote:latest is present only once pulled; missing:latest never is.
    sys.exit(1 if a[2] == 'missing:latest' or (a[2] == 'remote:latest' and not (root/'pulled').exists()) else 0)
elif a[0] == 'pull':
    if a[1] != 'remote:latest': print('Error: unauthorized', file=sys.stderr); sys.exit(125)
    print('Copying blob 0123456789ab done', file=sys.stderr)
    (root/'pulled').touch(); print('sha256:0123456789abcdef')
elif a[:2] == ['volume','ls']:
    scope=a[a.index('--filter')+1].split('=',2)[2]
    found=[json.loads(f.read_text()) for f in root.glob('volume*.json')]
    print(json.dumps([d for d in found if d['Labels'].get('io.enclo.scope')==scope]))
elif a[:2] == ['volume','export']:
    import tarfile
    with tarfile.open(fileobj=sys.stdout.buffer, mode='w|') as t: t.add(volume_data(a[2]), arcname='.')
elif a[:2] == ['volume','import']:
    import tarfile
    assert a[3] == '-' and volume_file(a[2]).exists()
    if (root/'fail-import').exists(): sys.stdin.buffer.read(); sys.exit(3)
    with tarfile.open(fileobj=sys.stdin.buffer, mode='r|') as t: t.extractall(volume_data(a[2]))
elif a[:2] == ['volume','rm']:
    import shutil
    volume_file(a[2]).unlink(); shutil.rmtree(volume_data(a[2]), ignore_errors=True)
elif a[0] == 'volume':
    vp=volume_file(a[-1])
    if a[1]=='exists': sys.exit(0 if vp.exists() else 1)
    if a[1]=='create':
        labels=dict(a[i+1].split('=',1) for i,x in enumerate(a) if x=='--label')
        vp.write_text(json.dumps({'Name':a[-1],'Labels':labels})); print(a[-1])
    elif a[1]=='inspect': print('['+vp.read_text()+']')
elif a[0]=='run' and '--rm' in a:
    assert '--network=none' in a
    if '--entrypoint=getent' in a:
        print('root:x:0:0::/root:/bin/sh' if a[-1]=='root' else f'dev:x:{os.getuid()}:{os.getgid()}::/home/dev:/bin/sh')
    else: volume_data(a[a.index('--volume')+1].split(':')[0]).mkdir(exist_ok=True)
elif a[0] == 'rm':
    if (root/'fail-rm').exists(): print('Error: removal failed', file=sys.stderr); sys.exit(125)
    assert '--volumes' not in a and '-v' not in a
    assert a[-1] == v['Id']
    assert not v['State']['Running'] or '--force' in a
    p.unlink()
elif a[0] == 'inspect': print(json.dumps([v]))
elif a[0] == 'run':
    assert '--detach' in a and '--userns=keep-id' in a
    assert ('--systemd=always' in a and '--init' not in a) or ('--systemd=false' in a and '--init' in a)
    publish=next(x for x in a if x.startswith('--publish='))
    assert publish.startswith('--publish=127.0.0.1:') and publish.endswith(':22') and '--network=bridge' in a
    if (root/'port-busy').exists(): print('bind: address already in use',file=sys.stderr); sys.exit(125)
    published_port=publish.split(':')[1] or ((root/'ssh_port').read_text().strip() if (root/'ssh_port').exists() else '23456')
    assert a[-1] == '/run/enclo-ssh/boot.sh'
    assert a[a.index('--entrypoint')+1] == '/bin/sh'
    labels = dict(a[i+1].split('=',1) for i,x in enumerate(a) if x == '--label')
    mount = a[a.index('--volume')+1].split(':')[0]
    counter = root/'count'
    count = int(counter.read_text())+1 if counter.exists() else 1
    counter.write_text(str(count))
    v = {'Name':a[a.index('--name')+1], 'Id':format(0xabc122+count,'x'), 'State':{'Running':True}, 'Config':{'Labels':labels}, 'Mounts':[{'Source':mount,'Destination':'/run/enclo-ssh'}], 'NetworkSettings':{'Ports':{'22/tcp':[{'HostIp':'127.0.0.1','HostPort':published_port}]}}}
    v['HostConfig'] = {'PidsLimit': next((int(x.split('=')[1]) for x in a if x.startswith('--pids-limit=')), 2048)}
    if 'io.enclo.home' in labels:
        home=json.loads(labels['io.enclo.home'])
        assert home['volume']+':'+home['path']+':nocopy' in a
        v['Mounts'].append({'Type':'volume','Name':home['volume'],'Destination':home['path']})
    for mount in json.loads(labels.get('io.enclo.instance-volumes','[]')):
        assert mount['volume']+':'+mount['path']+':nocopy' in a
        if not any(m.get('Name')==mount['volume'] for m in v['Mounts']):
            v['Mounts'].append({'Type':'volume','Name':mount['volume'],'Destination':mount['path']})
    p.write_text(json.dumps(v)); print('abc123')
elif a[0] in ['start','stop']:
    v['State']['Running'] = a[0] == 'start'
    if a[0] == 'start': v['NetworkSettings']['Ports']['22/tcp'][0]['HostPort']=(root/'ssh_port').read_text().strip() if (root/'ssh_port').exists() else '23457'
    p.write_text(json.dumps(v))
elif a[0] == 'ps': print(json.dumps([v] if v else []))
elif a[0] == 'exec':
    if 'getent' in a:
        print('root:x:0:0::/root:/bin/sh' if a[-1] == 'root' else f'dev:x:{os.getuid()}:{os.getgid()}::/home/dev:/bin/sh')
    elif '/run/enclo-sshd-path-skipped' in a: sys.exit(0 if (root/'sshd-path-skipped').exists() else 1)
    elif 'enclo-container-checkpoint' in a:
        args=a[a.index('sh'):]
        args[3]=args[3].replace('/var/lib/enclo',str(root/'checkpoint'))
        sys.exit(subprocess.run(args).returncode)
    elif 'enclo-container-init' in a:
        work=root/'init-work'; work.mkdir(exist_ok=True)
        assert '--workdir' in a and a[a.index('--workdir')+1]=='/'
        (root/'hook-user').write_text(a[a.index('--user')+1])
        sys.exit(subprocess.run(a[a.index('sh'):],cwd=work).returncode)
    elif 'enclo-volume-init' in a:
        assert '--workdir' in a
        dest=a[a.index('--workdir')+1]
        mount=next(m for m in v['Mounts'] if m['Destination']==dest)
        sys.exit(subprocess.run(a[a.index('sh'):], cwd=volume_data(mount['Name'])).returncode)
    elif 'is-system-running' in a: print('running')
    elif 'python3' in a:
        assert 'cap_setuid=ep' in a[a.index('-c')+1]
        (root/'nested-ready').touch()
        if (root/'fail-nested').exists(): sys.exit(7)
    elif 'unshare' in a:
        assert (root/'nested-ready').exists() and '--remote=false' in a
        assert 'HOME=/home/dev' in a and f'{os.getuid()}:{os.getgid()}' in a
        assert f'XDG_RUNTIME_DIR=/run/user/{os.getuid()}' in a
        assert '--mount-proc' in a[-1] or 'mount --rbind /proc' in a[-1]
        if (root/'fail-proc').exists(): sys.exit(9)
    elif 'id' in a: print(os.getuid())
    elif 'cat' in a: print((root/'host.pub').read_text() if (root/'host.pub').exists() else 'ssh-ed25519 AAAATEST fixture')
    elif 'sh' in a:
        assert 'enclo-sshd.service' in a[-1]
        unit=sys.stdin.read()
        if not (root/'unit').exists() or (root/'unit').read_text() != unit:
            (root/'unit').write_text(unit); print('changed')
    elif 'ssh-keygen' in a or 'systemctl' in a or 'test' in a: pass
    else: raise Exception(a)
else: raise Exception(a)
"#).unwrap();
        fs::write(
            dir.join("bin/ssh"),
            r#"#!/usr/bin/python3
import sys, os
from pathlib import Path
a=sys.argv[1:]
if '-G' in a:
    # Resolve aliases from FIXTURE/ssh-aliases ("alias port" lines) to loopback.
    aliases=Path(os.environ['FIXTURE'],'ssh-aliases')
    known=dict(l.split() for l in aliases.read_text().splitlines()) if aliases.exists() else {}
    print(f"hostname {'127.0.0.1' if a[-1] in known else a[-1]}\nport {known.get(a[-1],'22')}")
    sys.exit(0)
config=Path(a[a.index('-F')+1]).read_text()
assert 'StrictHostKeyChecking yes' in config
assert 'HostKeyAlias enclo-abc' in config
assert 'IdentitiesOnly yes' in config
assert 'HostName 127.0.0.1' in config
assert a[-1]=='true'
"#,
        )
        .unwrap();
        for name in ["ssh", "podman"] {
            fs::set_permissions(
                dir.join("bin").join(name),
                fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }
        Self { dir }
    }
    fn state(&self) -> PathBuf {
        let scope = format!(
            "{:x}",
            Sha256::digest(
                self.dir
                    .join("config")
                    .canonicalize()
                    .unwrap()
                    .as_os_str()
                    .as_encoded_bytes()
            )
        );
        self.dir
            .join("state/containers")
            .join(&scope[..12])
            .join("dev")
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_enclo"));
        cmd.env("ENCLO_LOG_TARGET", "file");
        cmd.args(args)
            .env("FIXTURE", &self.dir)
            .env("ENCLO_CONFIG_DIR", self.dir.join("config"))
            .env("ENCLO_RUNTIME_DIR", self.dir.join("runtime"))
            .env("ENCLO_STATE_DIR", self.dir.join("state"))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.dir.join("bin").display()),
            );
        cmd
    }
    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }
    fn ok(&self, args: &[&str]) -> serde_json::Value {
        let result = self.run(args);
        assert!(
            result.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        serde_json::from_slice(&result.stdout).unwrap()
    }
}
#[test]
fn independent_machine_lifecycle_and_fresh_endpoint_discovery() {
    let fixture = Fixture::new();
    assert!(fixture.ok(&["host", "status", "dev"]).is_null());
    let endpoint = fixture.ok(&["host", "start", "dev"]);
    assert_eq!(endpoint["port"], 23456);
    let runtime = fixture.dir.join("runtime/containers/dev");
    assert!(fixture.state().join("client_ed25519").exists());
    assert!(!fixture.state().join("bootstrap/client_ed25519").exists());
    assert!(!fixture.dir.join("unit").exists());
    assert!(!fs::read_to_string(fixture.dir.join("calls"))
        .unwrap()
        .contains("systemctl"));
    assert!(
        fs::read_to_string(fixture.state().join("bootstrap/boot.sh"))
            .unwrap()
            .contains("exec /usr/sbin/sshd -D")
    );
    // Idempotent start doesn't create a second machine or change its key.
    let key = fs::read(fixture.state().join("client_ed25519")).unwrap();
    fixture.ok(&["host", "start", "dev"]);
    assert_eq!(
        key,
        fs::read(fixture.state().join("client_ed25519")).unwrap()
    );
    assert_eq!(fixture.ok(&["host", "list"]).as_array().unwrap().len(), 1);
    let config_path = fixture.dir.join("config/hosts/dev.toml");
    let original = fs::read_to_string(&config_path).unwrap();
    fs::write(&config_path, format!("{original}\n# comment only\n")).unwrap();
    fixture.ok(&["host", "start", "dev"]);
    let bootstrap_before = fs::read(fixture.state().join("bootstrap/sshd_config")).unwrap();
    fs::write(&config_path, original.replace("user='dev'", "user='other'")).unwrap();
    let changed = fixture.run(&["host", "start", "dev"]);
    assert!(!changed.status.success());
    assert!(String::from_utf8_lossy(&changed.stderr).contains("configuration changed"));
    assert_eq!(
        bootstrap_before,
        fs::read(fixture.state().join("bootstrap/sshd_config")).unwrap()
    );
    fs::write(&config_path, original).unwrap();
    fixture.ok(&["host", "stop", "dev"]);
    assert_eq!(fixture.ok(&["host", "status", "dev"])["running"], false);
    assert_eq!(fixture.ok(&["host", "start", "dev"])["port"], 23457);
    assert!(runtime.join("ssh_config-abc123-23457").exists());
    let calls = fs::read_to_string(fixture.dir.join("calls")).unwrap();
    assert_eq!(
        calls.lines().filter(|l| l.starts_with("[\"run\"")).count(),
        1
    );
}
#[test]
fn rejects_foreign_containers_and_wrong_state_without_stopping_them() {
    let fixture = Fixture::new();
    fixture.ok(&["host", "start", "dev"]);
    let result = fixture.run(&[
        "host",
        "start",
        "dev",
        "--state-dir",
        fixture.dir.join("other").to_str().unwrap(),
    ]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("persistent state directory"));
    let path = fixture.dir.join("machine.json");
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    value["Config"]["Labels"]["io.enclo.scope"] = "foreign".into();
    fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
    let result = fixture.run(&["host", "stop", "dev", "--force"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("not owned"));
    assert!(!fs::read_to_string(fixture.dir.join("calls"))
        .unwrap()
        .lines()
        .any(|l| l.starts_with("[\"stop\"")));
}

#[test]
#[ignore = "requires temporary local sshd and permission to bind fixture sockets"]
fn container_services_and_sessions_use_real_ssh() {
    use std::{
        net::{TcpListener, TcpStream},
        process::{Child, Stdio},
        time::{Duration, Instant},
    };
    struct Children(Vec<Child>);
    impl Drop for Children {
        fn drop(&mut self) {
            for child in self.0.iter_mut().rev() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
    fn wait(mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !condition() {
            assert!(Instant::now() < deadline, "fixture readiness timed out");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let fixture = Fixture::new();
    let mut children = Children(vec![]);
    fs::remove_file(fixture.dir.join("bin/ssh")).unwrap();
    let user = String::from_utf8(Command::new("id").arg("-un").output().unwrap().stdout).unwrap();
    fs::write(
        fixture.dir.join("config/hosts/dev.toml"),
        format!(
            "[container]\nimage='fixture'\n[ssh]\nuser='{}'\n",
            user.trim()
        ),
    )
    .unwrap();
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    fs::write(fixture.dir.join("ssh_port"), port.to_string()).unwrap();
    assert!(Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(fixture.dir.join("host"))
        .status()
        .unwrap()
        .success());
    fs::write(fixture.dir.join("sshd_config"),format!("Port {port}\nListenAddress 127.0.0.1\nHostKey {root}/host\nPidFile {root}/sshd.pid\nAuthorizedKeysFile {state}/bootstrap/authorized_keys\nStrictModes no\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nUsePAM no\nAllowTcpForwarding yes\n",root=fixture.dir.display(), state=fixture.state().display())).unwrap();
    children.0.push(
        Command::new("/usr/sbin/sshd")
            .args(["-D", "-e", "-f"])
            .arg(fixture.dir.join("sshd_config"))
            .stderr(Stdio::from(
                fs::File::create(fixture.dir.join("sshd.log")).unwrap(),
            ))
            .spawn()
            .unwrap(),
    );
    wait(|| TcpStream::connect(("127.0.0.1", port)).is_ok());
    children.0.push(
        fixture
            .command(&["connections", "run", "work"])
            .stderr(Stdio::from(
                fs::File::create(fixture.dir.join("services.log")).unwrap(),
            ))
            .spawn()
            .unwrap(),
    );
    wait(|| {
        if let Some(status) = children.0[1].try_wait().unwrap() {
            panic!(
                "services failed {status}: {}",
                fs::read_to_string(fixture.dir.join("services.log")).unwrap()
            );
        }
        fixture.dir.join("runtime/connections/work/ready").exists()
    });
    assert_eq!(
        fixture.ok(&["connections", "status", "work"])["transport_ready"],
        true
    );
    let result = fixture.run(&[
        "session",
        "work",
        "--",
        "printf",
        "%s",
        "literal ' ; $(false)",
    ]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(result.stdout, b"literal ' ; $(false)");
    children.0.push(
        fixture
            .command(&["session", "work", "--", "sleep", "20"])
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait(|| {
        !fixture
            .ok(&["sessions", "list"])
            .as_array()
            .unwrap()
            .is_empty()
    });
    let result = fixture.run(&["host", "stop", "dev"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("active sessions"));
    fixture.ok(&["connections", "stop", "work"]);
    assert!(children.0[2].try_wait().unwrap().is_none());
    assert_eq!(fixture.ok(&["host", "status", "dev"])["running"], true);
    let result = fixture.run(&["sessions", "stop", "--connection", "work", "--all"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    fixture.ok(&["host", "stop", "dev"]);
    struct Stop(Command);
    impl Drop for Stop {
        fn drop(&mut self) {
            let _ = self.0.output();
        }
    }
    let _stop = Stop(fixture.command(&["connections", "stop", "work"]));
    let result = fixture.run(&["session", "work", "--", "true"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fixture.ok(&["host", "status", "dev"])["running"], true);
    assert_eq!(
        fixture.ok(&["connections", "status", "work"])["transport_ready"],
        true
    );
    // Restore every running connection, including a profile outside config/.
    let external = fixture.dir.join("external.toml");
    fs::write(&external, "[target]\nhost='dev'\n").unwrap();
    let external_str = external.to_str().unwrap();
    fixture.ok(&["connections", "--profile", external_str, "start"]);
    let _external_stop = Stop(fixture.command(&["connections", "--profile", external_str, "stop"]));
    fs::write(
        fixture.dir.join("config/connections/inactive.toml"),
        "[target]\nhost='dev'\n",
    )
    .unwrap();
    let before = fixture.ok(&["connections", "status", "work"]);
    fixture.ok(&["host", "restart", "dev"]);
    let restarted = fixture.ok(&["connections", "status", "work"]);
    assert_eq!(restarted["transport_ready"], true);
    assert_ne!(before["supervisor_pid"], restarted["supervisor_pid"]);
    assert_eq!(
        fixture.ok(&["connections", "--profile", external_str, "status"])["transport_ready"],
        true
    );
    assert_eq!(
        fixture.ok(&["connections", "status", "inactive"])["supervisor_running"],
        false
    );
    // Refusing recreation must leave service supervisors untouched.
    assert!(!fixture.run(&["host", "recreate", "dev"]).status.success());
    assert_eq!(
        fixture.ok(&["connections", "status", "work"])["supervisor_pid"],
        restarted["supervisor_pid"]
    );
    fixture.ok(&["host", "recreate", "dev", "--force"]);
    let recreated = fixture.ok(&["connections", "status", "work"]);
    assert_eq!(recreated["transport_ready"], true);
    assert_ne!(recreated["supervisor_pid"], restarted["supervisor_pid"]);
    assert_eq!(
        fixture.ok(&["connections", "--profile", external_str, "status"])["target"],
        "enclo-abc124"
    );
    assert_eq!(
        fixture.ok(&["connections", "status", "inactive"])["supervisor_running"],
        false
    );
    let result = fixture.run(&["session", "work", "--", "true"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        fixture.ok(&["connections", "status", "work"])["target"],
        "enclo-abc124"
    );
    fixture.ok(&["connections", "stop", "work"]);
    fixture.ok(&["host", "stop", "dev"]);
}

#[test]
fn systemd_is_opt_in_and_masks_are_applied_before_init() {
    let fixture = Fixture::new();
    let path = fixture.dir.join("config/hosts/dev.toml");
    let original = fs::read_to_string(&path).unwrap();
    fs::write(&path, format!("{original}\n[systemd]\nenabled=true\nmask=['systemd-oomd.service','systemd-oomd.socket']\n")).unwrap();
    fixture.ok(&["host", "start", "dev"]);
    let boot = fs::read_to_string(fixture.state().join("bootstrap/boot.sh")).unwrap();
    assert!(boot.contains(
        "systemctl --root=/ mask -- 'sshd.service' 'sshd.socket' 'ssh.service' 'ssh.socket' 'systemd-oomd.service' 'systemd-oomd.socket'\nexec /sbin/init"
    ));
    assert!(fs::read_to_string(fixture.dir.join("unit"))
        .unwrap()
        .contains("KillMode=process"));
}

#[test]
fn invalid_mask_configuration_never_touches_podman() {
    let fixture = Fixture::new();
    let path = fixture.dir.join("config/hosts/dev.toml");
    let original = fs::read_to_string(&path).unwrap();
    for section in [
        "[systemd]\nmask=['a.service']",
        "[systemd]\nenabled=true\nmask=['../a.service']",
        "[systemd]\nenabled=true\nmask=['a.service;touch bad']",
        "[systemd]\nenabled=true\nmask=['--help.service']",
        "[systemd]\nenabled=true\nmask=['enclo-sshd.service']",
    ] {
        fs::write(&path, format!("{original}\n{section}\n")).unwrap();
        let result = fixture.run(&["host", "start", "dev"]);
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("mask"));
        assert!(!fixture.dir.join("calls").exists());
    }
}

#[test]
fn runtime_is_disposable_and_recreation_preserves_identity() {
    let fixture = Fixture::new();
    let first = fixture.ok(&["host", "start", "dev"]);
    let state = fixture.state();
    let key = fs::read(state.join("client_ed25519")).unwrap();
    let pin = fs::read(state.join("instances/abc123/known_hosts")).unwrap();
    fs::remove_dir_all(fixture.dir.join("runtime")).unwrap();
    assert_eq!(
        fixture.ok(&["host", "start", "dev"])["container_id"],
        first["container_id"]
    );
    assert_eq!(key, fs::read(state.join("client_ed25519")).unwrap());
    assert_eq!(
        pin,
        fs::read(state.join("instances/abc123/known_hosts")).unwrap()
    );
    fixture.ok(&[
        "host",
        "start",
        "dev",
        "--runtime-dir",
        fixture.dir.join("alternate").to_str().unwrap(),
    ]);
    for operation in ["remove", "recreate"] {
        let result = fixture.run(&["host", operation, "dev"]);
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("container is running"));
    }
    let config = fixture.dir.join("config/hosts/dev.toml");
    let original = fs::read_to_string(&config).unwrap();
    fs::write(&config, "invalid toml [").unwrap();
    assert!(!fixture
        .run(&["host", "recreate", "dev", "--force"])
        .status
        .success());
    fs::write(
        &config,
        original.replace("fixture:latest", "missing:latest"),
    )
    .unwrap();
    let missing = fixture.run(&["host", "recreate", "dev", "--force"]);
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("existing container retained"));
    assert_eq!(
        fixture.ok(&["host", "status", "dev"])["container_id"],
        first["container_id"]
    );
    fs::write(&config, original.replace("fixture:latest", "fixture:v2")).unwrap();
    let replacement = fixture.ok(&["host", "recreate", "dev", "--force"]);
    assert_ne!(replacement["container_id"], first["container_id"]);
    assert_eq!(key, fs::read(state.join("client_ed25519")).unwrap());
    assert!(state.join("instances/abc124/known_hosts").exists());
    fixture.ok(&["host", "stop", "dev"]);
    fs::remove_file(config).unwrap();
    assert!(fixture.ok(&["host", "remove", "dev"]).is_null());
    assert!(fixture.ok(&["host", "remove", "dev"]).is_null());
    assert!(fixture.ok(&["host", "status", "dev"]).is_null());
    assert_eq!(key, fs::read(state.join("client_ed25519")).unwrap());
    let calls = fs::read_to_string(fixture.dir.join("calls")).unwrap();
    assert!(!calls.contains("--volumes"));
}

#[test]
fn pinned_host_key_cannot_be_silently_replaced() {
    let fixture = Fixture::new();
    fixture.ok(&["host", "start", "dev"]);
    let pin = fixture.state().join("instances/abc123/known_hosts");
    fs::write(&pin, "enclo-abc123 ssh-ed25519 DIFFERENT\n").unwrap();
    let result = fixture.run(&["host", "start", "dev"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("host key changed"));
    assert!(fs::read_to_string(pin).unwrap().contains("DIFFERENT"));
}

#[test]
fn recreation_imports_legacy_runtime_identity() {
    let fixture = Fixture::new();
    fixture.ok(&["host", "start", "dev"]);
    let key_path = fixture.state().join("client_ed25519");
    let key = fs::read(&key_path).unwrap();
    let legacy = fixture.dir.join("runtime/containers/dev/client_ed25519");
    fs::rename(&key_path, &legacy).unwrap();
    fixture.ok(&["host", "recreate", "dev", "--force"]);
    assert_eq!(key, fs::read(&key_path).unwrap());
}

#[test]
fn state_root_precedence_and_private_permissions() {
    for mode in ["flag", "env", "xdg", "home", "relative"] {
        let fixture = Fixture::new();
        let home = fixture.dir.join("home");
        let xdg = fixture.dir.join("xdg");
        let explicit = fixture.dir.join("flag");
        let mut command = fixture.command(&["host", "start", "dev"]);
        command.env("HOME", &home).env("XDG_STATE_HOME", &xdg);
        let expected = match mode {
            "flag" => {
                command.arg("--state-dir").arg(&explicit);
                explicit
            }
            "env" => fixture.dir.join("state"),
            "xdg" => {
                command.env("ENCLO_STATE_DIR", "");
                xdg.join("enclo")
            }
            "home" => {
                command
                    .env_remove("ENCLO_STATE_DIR")
                    .env_remove("XDG_STATE_HOME");
                home.join(".local/state/enclo")
            }
            "relative" => {
                command
                    .current_dir(&fixture.dir)
                    .args(["--state-dir", "relative-state"]);
                fixture.dir.join("relative-state")
            }
            _ => unreachable!(),
        };
        let result = command.output().unwrap();
        assert!(
            result.status.success(),
            "{}: {}",
            mode,
            String::from_utf8_lossy(&result.stderr)
        );
        let endpoint: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        let state = PathBuf::from(endpoint["state_directory"].as_str().unwrap());
        assert!(state.starts_with(expected));
        assert_eq!(
            fs::metadata(&state).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(state.join("client_ed25519"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}

#[test]
fn lifecycle_lock_is_shared_across_runtime_directories() {
    use std::os::fd::AsRawFd;
    let fixture = Fixture::new();
    fixture.ok(&["host", "start", "dev"]);
    let lock = fs::File::open(fixture.state().join("lifecycle.lock")).unwrap();
    assert_eq!(
        unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    // Another operation, even from another runtime directory, waits for the
    // lock instead of failing, and proceeds once it is released.
    let calls = fs::read_to_string(fixture.dir.join("calls")).unwrap();
    let child = fixture
        .command(&[
            "host",
            "start",
            "dev",
            "--runtime-dir",
            fixture.dir.join("another-runtime").to_str().unwrap(),
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1500));
    // Nothing touched the machine while the lock was held.
    assert_eq!(
        calls,
        fs::read_to_string(fixture.dir.join("calls")).unwrap()
    );
    drop(lock);
    let result = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(result.status.success(), "{stderr}");
    assert!(stderr.contains("Waiting for another lifecycle operation on host 'dev'"));
    assert_ne!(
        calls,
        fs::read_to_string(fixture.dir.join("calls")).unwrap()
    );
}

#[test]
fn first_start_pulls_a_missing_image_with_progress_on_stderr() {
    let f = Fixture::new();
    let path = f.dir.join("config/hosts/dev.toml");
    let original = fs::read_to_string(&path).unwrap();
    fs::write(
        &path,
        format!(
            "{}[home]\nenabled=true\n",
            original
                .replace("fixture:latest", "remote:latest")
                .replace("volumes=['volume:/home/dev']\n", "")
        ),
    )
    .unwrap();
    let result = f.run(&["host", "start", "dev"]);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(result.status.success(), "{stderr}");
    assert!(stderr.contains("Pulling image remote:latest"));
    assert!(stderr.contains("Copying blob"));
    // Podman's pull output never reaches the JSON on stdout.
    let endpoint: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(endpoint["running"], true);
    let calls = fs::read_to_string(f.dir.join("calls")).unwrap();
    let position = |prefix: &str| calls.lines().position(|l| l.starts_with(prefix)).unwrap();
    // Pulled before the image is probed for accounts or run.
    assert!(position("[\"pull\"") < position("[\"run\", \"--rm\""));
    assert!(position("[\"pull\"") < position("[\"run\", \"--detach\""));
    f.ok(&["host", "start", "dev"]);
    let calls = fs::read_to_string(f.dir.join("calls")).unwrap();
    assert_eq!(
        calls.lines().filter(|l| l.starts_with("[\"pull\"")).count(),
        1
    );

    // A failed pull creates nothing.
    let g = Fixture::new();
    let path = g.dir.join("config/hosts/dev.toml");
    let original = fs::read_to_string(&path).unwrap();
    fs::write(&path, original.replace("fixture:latest", "missing:latest")).unwrap();
    let result = g.run(&["host", "start", "dev"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("could not pull image missing:latest"));
    let calls = fs::read_to_string(g.dir.join("calls")).unwrap();
    assert!(!calls.lines().any(|l| l.starts_with("[\"run\"")));
}

#[test]
fn systemd_unit_is_upgraded_on_start_and_sshd_restarted_only_when_changed() {
    let f = Fixture::new();
    let path = f.dir.join("config/hosts/dev.toml");
    let original = fs::read_to_string(&path).unwrap();
    fs::write(&path, format!("{original}\n[systemd]\nenabled=true\n")).unwrap();
    let restarts = || {
        fs::read_to_string(f.dir.join("calls"))
            .unwrap()
            .lines()
            .filter(|l| l.contains("\"restart\", \"enclo-sshd.service\""))
            .count()
    };
    f.ok(&["host", "start", "dev"]);
    let unit = fs::read_to_string(f.dir.join("unit")).unwrap();
    assert!(unit.contains("ExecStartPre=/bin/sh /run/enclo-ssh/sshd-path.sh\n"));
    assert!(unit.contains("ExecStart=/usr/sbin/sshd -D -e -f /run/enclo-sshd_config\n"));
    assert_eq!(restarts(), 1);
    f.ok(&["host", "start", "dev"]);
    assert_eq!(restarts(), 1);
    // A container provisioned by an older enclo keeps its old unit in the
    // writable layer; the next start replaces it and restarts sshd.
    fs::write(
        f.dir.join("unit"),
        unit.replace("/run/enclo-sshd_config", "/run/enclo-ssh/sshd_config"),
    )
    .unwrap();
    f.ok(&["host", "stop", "dev"]);
    f.ok(&["host", "start", "dev"]);
    assert_eq!(fs::read_to_string(f.dir.join("unit")).unwrap(), unit);
    assert_eq!(restarts(), 2);
}

#[test]
fn old_sshd_without_setenv_is_reported_on_start() {
    let f = Fixture::new();
    let first = f.run(&["host", "start", "dev"]);
    assert!(first.status.success());
    assert!(!String::from_utf8_lossy(&first.stderr).contains("OpenSSH 7.8"));
    fs::write(f.dir.join("sshd-path-skipped"), "").unwrap();
    let second = f.run(&["host", "start", "dev"]);
    assert!(second.status.success());
    assert!(String::from_utf8_lossy(&second.stderr).contains("older than OpenSSH 7.8"));
    let script = fs::read_to_string(f.state().join("bootstrap/sshd-path.sh")).unwrap();
    assert!(script.contains("/usr/sbin/sshd' -t -f"));
    assert!(!fs::read_to_string(f.state().join("bootstrap/sshd_config"))
        .unwrap()
        .contains("Include"));
}

#[test]
fn managed_home_persists_and_initialization_is_explicit_and_retryable() {
    let f = Fixture::new();
    let path = f.dir.join("config/hosts/dev.toml");
    let config = "[container]\nimage='fixture:latest'\n[ssh]\nuser='dev'\n[home]\nenabled=true\n[home.init]\ntimeout_secs=1\ncommand='echo initial >> count'\n";
    fs::write(&path, config).unwrap();
    let first = f.ok(&["host", "start", "dev"]);
    assert_eq!(first["home"]["path"], "/home/dev");
    f.ok(&["host", "start", "dev"]);
    f.ok(&["host", "recreate", "dev", "--force"]);
    assert_eq!(
        fs::read_to_string(f.dir.join("home/count")).unwrap(),
        "initial\n"
    );
    fs::write(&path, config.replace("echo initial", "echo changed")).unwrap();
    f.ok(&["host", "start", "dev"]);
    assert_eq!(
        fs::read_to_string(f.dir.join("home/count")).unwrap(),
        "initial\n"
    );
    f.ok(&["host", "home-init", "dev", "--rerun"]);
    assert_eq!(
        fs::read_to_string(f.dir.join("home/count")).unwrap(),
        "initial\nchanged\n"
    );
    fs::write(&path, config.replace("echo initial >> count", "exit 42")).unwrap();
    let failed = f.run(&["host", "home-init", "dev", "--rerun"]);
    assert!(!failed.status.success());
    assert_eq!(f.ok(&["host", "status", "dev"])["running"], false);
    assert!(!f.dir.join("home/.enclo-init/central").exists());
    fs::write(&path, config).unwrap();
    f.ok(&["host", "start", "dev"]);
    f.ok(&["host", "remove", "dev", "--force"]);
    let next = f.ok(&["host", "start", "dev"]);
    assert_eq!(first["home"], next["home"]);
    assert_eq!(
        fs::read_to_string(f.dir.join("home/count")).unwrap(),
        "initial\nchanged\ninitial\n"
    );
    fs::write(
        &path,
        config.replace("echo initial >> count", "exec sleep 2"),
    )
    .unwrap();
    assert!(!f
        .run(&["host", "home-init", "dev", "--rerun"])
        .status
        .success());
    assert_eq!(f.ok(&["host", "status", "dev"])["running"], false);
}

#[test]
fn managed_home_rejects_mount_conflicts_and_foreign_volumes() {
    let f = Fixture::new();
    let path = f.dir.join("config/hosts/dev.toml");
    let original = fs::read_to_string(&path).unwrap();
    fs::write(&path, format!("{original}\n[home]\nenabled=true\n")).unwrap();
    assert!(!f.run(&["host", "start", "dev"]).status.success());
    assert!(!f.dir.join("machine.json").exists());
    fs::write(
        &path,
        format!(
            "{}\n[home]\nenabled=true\n",
            original.replace("volumes=['volume:/home/dev']", "")
        ),
    )
    .unwrap();
    fs::write(f.dir.join("volume.json"), r#"{"Labels":{}}"#).unwrap();
    assert!(!f.run(&["host", "start", "dev"]).status.success());
    assert!(!f.dir.join("machine.json").exists());
}

#[test]
#[cfg(target_os = "linux")]
fn machine_features_wire_devices_setup_and_local_desktop_without_host_services() {
    for systemd in [false, true] {
        let f = Fixture::new();
        let path = f.dir.join("config/hosts/dev.toml");
        let config = format!("[container]\nimage='fixture:latest'\n[ssh]\nuser='dev'\n[home]\nenabled=true\n[nested_podman]\nenabled=true\n[gpu]\nnvidia=['all']\ndrm=true\ndrm_nodes=['renderD128']\n[desktop]\nwayland=true\n[desktop.dbus]\nenabled=true\ntalk=['org.example.Test']\n[systemd]\nenabled={systemd}\n");
        fs::write(&path, config).unwrap();
        f.ok(&["host", "start", "dev"]);
        let calls: Vec<Vec<String>> = fs::read_to_string(f.dir.join("calls"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let run = calls
            .iter()
            .find(|a| a.contains(&"--detach".into()))
            .unwrap();
        for flag in [
            "--device=nvidia.com/gpu=all",
            "--device=/dev/dri/renderD128",
            "--group-add=keep-groups",
            "--device=/dev/fuse",
            "--security-opt=seccomp=unconfined",
            "--security-opt=unmask=ALL",
            "--unsetenv=CONTAINER_HOST",
        ] {
            assert!(run.contains(&flag.into()), "{flag}");
        }
        assert!(f.dir.join("nested-ready").exists());
        assert!(!run.iter().any(|arg| arg.starts_with("--tmpfs")));
        assert!(f.state().join("desktop/sockets").is_dir());
        let machine: serde_json::Value =
            serde_json::from_slice(&fs::read(f.dir.join("machine.json")).unwrap()).unwrap();
        let env: serde_json::Value = serde_json::from_str(
            machine["Config"]["Labels"]["io.enclo.session-env"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(env["WAYLAND_DISPLAY"], "/run/enclo-desktop/wayland");
        assert_eq!(
            env["XDG_RUNTIME_DIR"],
            format!("/run/user/{}", unsafe { libc::geteuid() })
        );
        // No host compositor, D-Bus or proxy is started by container start.
        assert!(!f.state().join("desktop/sockets/bus").exists());
        fs::write(f.dir.join("fail-nested"), "").unwrap();
        assert!(!f.run(&["host", "start", "dev"]).status.success());
        assert_eq!(f.ok(&["host", "status", "dev"])["running"], false);
    }
}
#[test]
fn nested_podman_without_systemd_warns_only_on_start() {
    for nested in [false, true] {
        for systemd in [false, true] {
            let f = Fixture::new();
            fs::write(
                f.dir.join("config/hosts/dev.toml"),
                format!("[container]\nimage='fixture:latest'\n[ssh]\nuser='dev'\n[nested_podman]\nenabled={nested}\n[systemd]\nenabled={systemd}\n"),
            ).unwrap();
            let result = f.run(&["host", "start", "dev"]);
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            let stderr = String::from_utf8_lossy(&result.stderr);
            assert_eq!(
                stderr.contains("enables nested Podman without systemd"),
                nested && !systemd
            );
            let endpoint: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
            assert_eq!(endpoint["running"], true);
            let status = f.run(&["host", "status", "dev"]);
            assert!(status.status.success());
            assert!(!String::from_utf8_lossy(&status.stderr)
                .contains("enables nested Podman without systemd"));
        }
    }
}

#[test]
fn nested_proc_mode_is_explicit_and_probe_failure_stops_machine() {
    for mode in ["private", "host"] {
        let f = Fixture::new();
        fs::write(f.dir.join("config/hosts/dev.toml"), format!(
            "[container]\nimage='fixture:latest'\n[ssh]\nuser='dev'\n[home]\nenabled=true\n[nested_podman]\nenabled=true\nproc_mount='{mode}'\n"
        )).unwrap();
        f.ok(&["host", "start", "dev"]);
        let calls: Vec<Vec<String>> = fs::read_to_string(f.dir.join("calls"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let setup = calls
            .iter()
            .find(|args| args.contains(&"python3".into()))
            .unwrap();
        assert_eq!(setup.last().unwrap(), mode);
        let probe = calls
            .iter()
            .find(|args| args.contains(&"unshare".into()))
            .unwrap();
        assert_eq!(
            probe.last().unwrap().contains("--mount-proc"),
            mode == "private"
        );
        fs::write(f.dir.join("fail-proc"), "").unwrap();
        let failure = f.run(&["host", "start", "dev"]);
        assert!(!failure.status.success());
        assert!(String::from_utf8_lossy(&failure.stderr).contains("proc mount check failed"));
        assert_eq!(f.ok(&["host", "status", "dev"])["running"], false);
    }
}

#[test]
fn nested_podman_supports_unmanaged_homes() {
    for mount in [
        "",
        "volumes=['/tmp/dev-home:/home/dev']",
        "volumes=['volume:/home/dev']",
    ] {
        let f = Fixture::new();
        fs::write(f.dir.join("config/hosts/dev.toml"), format!(
            "[container]\nimage='fixture:latest'\n{mount}\n[ssh]\nuser='dev'\n[nested_podman]\nenabled=true\nproc_mount='host'\n"
        )).unwrap();
        f.ok(&["host", "start", "dev"]);
        assert!(f.dir.join("nested-ready").exists());
        assert!(!f.dir.join("volume.json").exists());
        f.ok(&["host", "recreate", "dev", "--force"]);
        assert!(f.dir.join("nested-ready").exists());
    }
}

#[test]
fn nested_podman_rejects_root_account_and_stops_machine() {
    let f = Fixture::new();
    fs::write(
        f.dir.join("config/hosts/dev.toml"),
        "[container]\nimage='fixture:latest'\n[ssh]\nuser='root'\n[nested_podman]\nenabled=true\n",
    )
    .unwrap();
    let result = f.run(&["host", "start", "dev"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("must be non-root"));
    assert!(!f.dir.join("nested-ready").exists());
    assert_eq!(f.ok(&["host", "status", "dev"])["running"], false);
}

#[test]
#[cfg(not(target_os = "linux"))]
fn gpu_and_desktop_are_rejected_off_linux_before_podman() {
    for extra in [
        "[gpu]\nnvidia=['all']",
        "[desktop]\nwayland=true",
        "[desktop.dbus]\nenabled=true",
    ] {
        let f = Fixture::new();
        let path = f.dir.join("config/hosts/dev.toml");
        let original = fs::read_to_string(&path).unwrap();
        fs::write(path, format!("{original}\n{extra}\n")).unwrap();
        let result = f.run(&["host", "start", "dev"]);
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("requires a Linux host"));
        assert!(!f.dir.join("calls").exists());
    }
}

#[test]
fn machine_features_reject_conflicts_before_podman() {
    for extra in [
        "[nested_podman]\nproc_mount='host'",
        "[nested_podman]\nproc_mount='invalid'",
        "[gpu]\nnvidia=['all --privileged']",
        "[desktop.dbus]\ntalk=['org.example.Test']",
        "[desktop.dbus]\nenabled=true\ncall=['bad rule']",
    ] {
        let f = Fixture::new();
        let path = f.dir.join("config/hosts/dev.toml");
        let original = fs::read_to_string(&path).unwrap();
        fs::write(path, format!("{original}\n{extra}\n")).unwrap();
        assert!(!f.run(&["host", "start", "dev"]).status.success());
        assert!(!f.dir.join("calls").exists());
    }
}

#[test]
fn ssh_export_uses_persistent_trust_and_add_updates_only_its_block() {
    let f = Fixture::new();
    let home = f.dir.join("export-home");
    fs::create_dir_all(home.join(".ssh")).unwrap();
    let config = home.join(".ssh/config");
    let original =
        "# unrelated configuration\nHost *\n Port 2222\nHost other\n HostName example.org\n";
    fs::write(&config, original).unwrap();
    f.ok(&["host", "start", "dev"]);
    let export = f.run(&["host", "export", "dev"]);
    assert!(
        export.status.success(),
        "{}",
        String::from_utf8_lossy(&export.stderr)
    );
    let text = String::from_utf8(export.stdout).unwrap();
    assert!(text.starts_with("Host enclo-dev\n"));
    assert!(text.contains("StrictHostKeyChecking yes"));
    assert!(text.contains("HostKeyAlias enclo-"));
    assert!(!text.contains("HostKeyAlias enclo-abc123"));
    assert!(!text.contains("/runtime/"));
    assert_eq!(fs::read_to_string(&config).unwrap(), original);
    let add = || {
        f.command(&["host", "export", "dev", "--add"])
            .env("HOME", &home)
            .output()
            .unwrap()
    };
    assert!(add().status.success());
    let first = fs::read_to_string(&config).unwrap();
    assert!(first.ends_with(original));
    assert_eq!(
        fs::metadata(&config).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(add().status.success());
    assert_eq!(fs::read_to_string(&config).unwrap(), first);
    let effective = Command::new("/usr/bin/ssh")
        .args(["-G", "-F"])
        .arg(&config)
        .arg("enclo-dev")
        .output()
        .unwrap();
    assert!(effective.status.success());
    assert!(String::from_utf8_lossy(&effective.stdout).contains("port 23456\n"));
    // The target file is updated while a dotfile-manager symlink is preserved.
    let target = home.join("dotfile");
    fs::rename(&config, &target).unwrap();
    std::os::unix::fs::symlink(&target, &config).unwrap();
    f.ok(&["host", "recreate", "dev", "--force"]);
    assert!(add().status.success());
    assert!(fs::symlink_metadata(&config)
        .unwrap()
        .file_type()
        .is_symlink());
    let updated = fs::read_to_string(&config).unwrap();
    assert_eq!(updated.matches("Host enclo-dev\n").count(), 1);
    assert_eq!(updated, first);
    assert!(!updated.contains("HostKeyAlias enclo-abc123"));
    assert!(updated.ends_with(original));
    let custom = f.run(&["host", "export", "dev", "--ssh-alias", "enclo-work"]);
    assert!(custom.status.success());
    assert!(custom.stdout.starts_with(b"Host enclo-work\n"));
    assert!(!f
        .run(&["host", "export", "dev", "--ssh-alias", "bad\nHost *"])
        .status
        .success());
    fs::write(&target, "Host enclo-dev\n HostName user-managed.example\n").unwrap();
    assert!(!add().status.success());
    assert!(fs::read_to_string(&target)
        .unwrap()
        .contains("user-managed.example"));
    f.ok(&["host", "stop", "dev"]);
    let stopped = f.run(&["host", "export", "dev"]);
    assert!(!stopped.status.success());
    assert!(String::from_utf8_lossy(&stopped.stderr).contains("container is stopped"));
}

#[test]
fn fixed_ssh_port_and_stable_export_trust_survive_recreation() {
    let f = Fixture::new();
    let config = f.dir.join("config/hosts/dev.toml");
    let original = fs::read_to_string(&config).unwrap();
    fs::write(&config, format!("{original}host_port=2222\n")).unwrap();
    assert_eq!(f.ok(&["host", "start", "dev"])["port"], 2222);
    let before = f.run(&["host", "export", "dev"]);
    assert!(before.status.success());
    let pin = f.state().join("known_hosts");
    let first = fs::read_to_string(&pin).unwrap();
    // A changed key for the same instance remains forbidden, including export trust.
    fs::write(f.dir.join("host.pub"), "ssh-ed25519 AAAANEW fixture").unwrap();
    assert!(!f.run(&["host", "start", "dev"]).status.success());
    assert_eq!(fs::read_to_string(&pin).unwrap(), first);
    assert_eq!(f.ok(&["host", "recreate", "dev", "--force"])["port"], 2222);
    assert!(fs::read_to_string(&pin).unwrap().contains("AAAANEW"));
    assert_eq!(f.run(&["host", "export", "dev"]).stdout, before.stdout);
    assert!(
        fs::read_to_string(f.state().join("instances/abc123/known_hosts"))
            .unwrap()
            .contains("AAAATEST")
    );
    fs::write(&config, format!("{original}host_port=2223\n")).unwrap();
    assert!(!f.run(&["host", "start", "dev"]).status.success());
    fs::write(f.dir.join("port-busy"), "").unwrap();
    let failure = f.run(&["host", "recreate", "dev", "--force"]);
    assert!(!failure.status.success());
    let error = String::from_utf8_lossy(&failure.stderr);
    assert!(error.contains("127.0.0.1:2223") && error.contains("address already in use"));
}

#[test]
fn invalid_host_ports_are_rejected_before_podman() {
    for value in ["0", "65536", "-1", "'2222'"] {
        let f = Fixture::new();
        let config = f.dir.join("config/hosts/dev.toml");
        let original = fs::read_to_string(&config).unwrap();
        fs::write(&config, format!("{original}host_port={value}\n")).unwrap();
        assert!(!f.run(&["host", "start", "dev"]).status.success());
        assert!(!f.dir.join("calls").exists());
    }
}

#[test]
fn container_init_follows_home_and_tracks_instance_not_home_lifetime() {
    let f = Fixture::new();
    let path = f.dir.join("config/hosts/dev.toml");
    let config = "[container]\nimage='fixture:latest'\n[container.init]\ncommand='test -f ../home/count; echo init >> count'\n[ssh]\nuser='dev'\n[home]\nenabled=true\n[home.init]\ncommand='echo home >> count'\n";
    fs::write(&path, config).unwrap();
    f.ok(&["host", "start", "dev"]);
    assert_eq!(fs::read_to_string(f.dir.join("hook-user")).unwrap(), "0:0");
    f.ok(&["host", "start", "dev"]);
    f.ok(&["host", "init", "dev"]);
    f.ok(&["host", "stop", "dev"]);
    f.ok(&["host", "start", "dev"]);
    assert_eq!(
        fs::read_to_string(f.dir.join("init-work/count")).unwrap(),
        "init\n"
    );
    fs::write(&path, config.replace("echo init", "echo changed")).unwrap();
    f.ok(&["host", "start", "dev"]);
    assert_eq!(
        fs::read_to_string(f.dir.join("init-work/count")).unwrap(),
        "init\n"
    );
    f.ok(&["host", "init", "dev", "--rerun"]);
    f.ok(&["host", "recreate", "dev", "--force"]);
    assert_eq!(
        fs::read_to_string(f.dir.join("init-work/count")).unwrap(),
        "init\nchanged\nchanged\n"
    );
    assert_eq!(
        fs::read_to_string(f.dir.join("home/count")).unwrap(),
        "home\n"
    );
}

#[test]
fn container_init_failure_and_timeout_stop_machine_and_are_retryable() {
    for script in ["echo intentional >&2; exit 42", "sleep 2"] {
        let f = Fixture::new();
        let path = f.dir.join("config/hosts/dev.toml");
        let config = format!("[container]\nimage='fixture:latest'\n[container.init]\nuser='dev'\ntimeout_secs=1\ncommand='{script}'\n[ssh]\nuser='dev'\n");
        fs::write(&path, &config).unwrap();
        let out = f.run(&["host", "start", "dev"]);
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("container initialization"));
        assert_eq!(f.ok(&["host", "status", "dev"])["running"], false);
        assert!(!f.dir.join("checkpoint/container-init").exists());
        fs::write(&path, config.replace(script, "echo success >> count")).unwrap();
        f.ok(&["host", "start", "dev"]);
        assert_eq!(
            fs::read_to_string(f.dir.join("hook-user")).unwrap(),
            format!("{}:{}", unsafe { libc::geteuid() }, unsafe {
                libc::getegid()
            })
        );
        assert!(f.dir.join("checkpoint/container-init").exists());
        fs::write(&path, config).unwrap();
        assert!(!f.run(&["host", "init", "dev", "--rerun"]).status.success());
        assert!(!f.dir.join("checkpoint/container-init").exists());
    }
}

#[test]
fn container_init_rejects_invalid_configuration() {
    for options in [
        "timeout_secs=0",
        "user='--root'",
        "command=\"bad\\u0000command\"",
    ] {
        let f = Fixture::new();
        fs::write(f.dir.join("config/hosts/dev.toml"), format!("[container]\nimage='fixture:latest'\n[container.init]\n{options}\n[ssh]\nuser='dev'\n")).unwrap();
        assert!(!f.run(&["host", "start", "dev"]).status.success());
        assert!(!f.dir.join("calls").exists());
    }
}

#[test]
fn hostname_is_passed_to_podman_and_changes_require_recreation() {
    let f = Fixture::new();
    let path = f.dir.join("config/hosts/dev.toml");
    let original = fs::read_to_string(&path).unwrap();
    f.ok(&["host", "start", "dev"]);
    let initial_calls = fs::read_to_string(f.dir.join("calls")).unwrap();
    let initial: Vec<Vec<String>> = initial_calls
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let run = initial.iter().find(|args| args[0] == "run").unwrap();
    let hostname = &run[run.iter().position(|arg| arg == "--hostname").unwrap() + 1];
    assert!(hostname.starts_with("enclo-"));
    assert!(hostname.ends_with("-dev"));
    assert!(hostname.len() <= 63);
    fs::write(
        &path,
        original.replace("[container]", "[container]\nhostname='forbes'"),
    )
    .unwrap();
    let changed = f.run(&["host", "start", "dev"]);
    assert!(!changed.status.success());
    assert!(String::from_utf8_lossy(&changed.stderr).contains("configuration changed"));
    f.ok(&["host", "recreate", "dev", "--force"]);
    let calls: Vec<Vec<String>> = fs::read_to_string(f.dir.join("calls"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let run = calls.iter().rev().find(|args| args[0] == "run").unwrap();
    assert_eq!(
        run[run.iter().position(|arg| arg == "--hostname").unwrap() + 1],
        "forbes"
    );
    assert!(!run.iter().any(|arg| arg.starts_with("--privileged")));
}

#[test]
fn managed_timezone_defaults_to_local_and_accepts_explicit_zones() {
    // Off Linux, Podman would resolve "local" in its VM, so enclo resolves it first.
    let local = if cfg!(target_os = "linux") {
        "local".to_owned()
    } else {
        let link = fs::read_link("/etc/localtime").unwrap();
        link.to_str()
            .unwrap()
            .rsplit_once("zoneinfo/")
            .unwrap()
            .1
            .to_owned()
    };
    for (setting, expected) in [
        (None, local.as_str()),
        (Some("UTC"), "UTC"),
        (Some("Europe/Paris"), "Europe/Paris"),
    ] {
        let f = Fixture::new();
        let path = f.dir.join("config/hosts/dev.toml");
        if let Some(zone) = setting {
            let config = fs::read_to_string(&path).unwrap();
            fs::write(
                &path,
                config.replace("[container]", &format!("[container]\ntimezone='{zone}'")),
            )
            .unwrap();
        }
        f.ok(&["host", "start", "dev"]);
        let calls = fs::read_to_string(f.dir.join("calls")).unwrap();
        let run = calls
            .lines()
            .map(|line| serde_json::from_str::<Vec<String>>(line).unwrap())
            .find(|args| args[0] == "run")
            .unwrap();
        assert!(run.windows(2).any(|args| args == ["--tz", expected]));
    }
}

#[test]
fn pids_limit_accepts_live_update_and_is_passed_on_recreation() {
    let f = Fixture::new();
    f.ok(&["host", "start", "dev"]);
    let profile = f.dir.join("config/hosts/dev.toml");
    let config = fs::read_to_string(&profile).unwrap();
    fs::write(
        &profile,
        config.replace("[container]", "[container]\npids_limit=8192"),
    )
    .unwrap();
    let mismatch = f.run(&["host", "start", "dev"]);
    assert!(!mismatch.status.success());
    assert!(String::from_utf8_lossy(&mismatch.stderr).contains("podman update --pids-limit 8192"));

    let path = f.dir.join("machine.json");
    let mut machine: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    machine["HostConfig"]["PidsLimit"] = 8192.into();
    fs::write(&path, serde_json::to_vec(&machine).unwrap()).unwrap();
    f.ok(&["host", "start", "dev"]);
    f.ok(&["host", "recreate", "dev", "--force"]);
    let recreated: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_ne!(machine["Id"], recreated["Id"]);
    assert_eq!(recreated["HostConfig"]["PidsLimit"], 8192);
}

#[test]
fn invalid_hostnames_are_rejected_before_podman() {
    for name in [
        "",
        "-bad",
        "bad-",
        "two words",
        "a..b",
        "a/b",
        "forbes\nother",
        "é",
        &"a".repeat(65),
    ] {
        let f = Fixture::new();
        let path = f.dir.join("config/hosts/dev.toml");
        fs::write(
            &path,
            format!(
                "[container]\nimage='fixture:latest'\nhostname={}\n[ssh]\nuser='dev'\n",
                serde_json::to_string(name).unwrap()
            ),
        )
        .unwrap();
        assert!(!f.run(&["host", "start", "dev"]).status.success());
        assert!(!f.dir.join("calls").exists());
    }
}

#[test]
fn instance_volumes_are_private_persistent_and_initialized_independently() {
    let f = Fixture::new();
    let config = r#"
[container]
image = "fixture:latest"
volumes = ["shared-cache:/cache", "/tmp/shared-projects:/projects"]
[ssh]
user = "dev"
[[instance_volumes]]
name = "home"
target = { home = true }
[instance_volumes.init]
command = "echo home >> count"
[[instance_volumes]]
name = "workspace"
target = { path = "/workspace" }
owner = "root"
[instance_volumes.init]
command = "echo workspace >> count"
"#;
    fs::write(f.dir.join("config/hosts/dev.toml"), config).unwrap();
    let first = f.ok(&["host", "start", "dev"]);
    let volumes = first["instance_volumes"].as_array().unwrap();
    assert_eq!(volumes.len(), 2);
    assert_eq!(volumes[0]["path"], "/home/dev");
    assert_eq!(volumes[1]["path"], "/workspace");
    assert_eq!(volumes[1]["uid"], 0);
    let workspace = volumes[1]["volume"].as_str().unwrap();
    let count = f.dir.join(format!("data-{workspace}/count"));
    assert_eq!(fs::read_to_string(&count).unwrap(), "workspace\n");
    f.ok(&["host", "start", "dev"]);
    let recreated = f.ok(&["host", "recreate", "dev", "--force"]);
    assert_eq!(first["instance_volumes"], recreated["instance_volumes"]);
    assert_ne!(first["container_id"], recreated["container_id"]);
    assert_eq!(
        fs::read_to_string(&count).unwrap(),
        "workspace
"
    );
    f.ok(&["host", "volume-init", "dev", "workspace", "--rerun"]);
    assert_eq!(
        fs::read_to_string(&count).unwrap(),
        "workspace
workspace
"
    );
    assert_eq!(
        fs::read_to_string(f.dir.join("home/count")).unwrap(),
        "home
"
    );
    // A new host using the same declaration gets new volumes, not copied data.
    f.ok(&["host", "remove", "dev", "--force"]);
    fs::write(f.dir.join("config/hosts/other.toml"), config).unwrap();
    let other = f.ok(&["host", "start", "other"]);
    for (original, new) in volumes
        .iter()
        .zip(other["instance_volumes"].as_array().unwrap())
    {
        assert_ne!(original["volume"], new["volume"]);
    }
    let other_workspace = other["instance_volumes"][1]["volume"].as_str().unwrap();
    assert_eq!(
        fs::read_to_string(f.dir.join(format!("data-{other_workspace}/count"))).unwrap(),
        "workspace
"
    );
    let calls = fs::read_to_string(f.dir.join("calls")).unwrap();
    assert!(calls.contains("shared-cache:/cache"));
    assert!(calls.contains("/tmp/shared-projects:/projects"));
    assert!(!calls.contains("--volumes"));
}

#[test]
fn home_declaration_migrates_without_recreation_or_reinitialization() {
    let f = Fixture::new();
    let path = f.dir.join("config/hosts/dev.toml");
    let base = "[container]
image='fixture:latest'
[ssh]
user='dev'
";
    fs::write(
        &path,
        format!(
            "{base}[home]
enabled=true
[home.init]
command='echo once >> count'
"
        ),
    )
    .unwrap();
    let old = f.ok(&["host", "start", "dev"]);
    // Simulate a container created before instance-volume metadata existed.
    let machine_path = f.dir.join("machine.json");
    let mut machine: serde_json::Value =
        serde_json::from_slice(&fs::read(&machine_path).unwrap()).unwrap();
    machine["Config"]["Labels"]
        .as_object_mut()
        .unwrap()
        .remove("io.enclo.instance-volumes");
    fs::write(&machine_path, serde_json::to_vec(&machine).unwrap()).unwrap();
    fs::write(
        &path,
        format!(
            "{base}[[instance_volumes]]
name='home'
target={{home=true}}
[instance_volumes.init]
command='echo once >> count'
"
        ),
    )
    .unwrap();
    let migrated = f.ok(&["host", "start", "dev"]);
    assert_eq!(old["container_id"], migrated["container_id"]);
    assert_eq!(old["home"], migrated["home"]);
    assert_eq!(old["instance_volumes"], migrated["instance_volumes"]);
    assert_eq!(
        fs::read_to_string(f.dir.join("home/count")).unwrap(),
        "once
"
    );
    let recreated = f.ok(&["host", "recreate", "dev", "--force"]);
    assert_eq!(old["home"], recreated["home"]);
    assert_eq!(
        fs::read_to_string(f.dir.join("home/count")).unwrap(),
        "once
"
    );
}

#[test]
fn volume_declarations_reject_ambiguous_mappings_and_duplicate_names_before_podman() {
    for mapping in [
        "/data",
        "cache",
        ":/data",
        "cache:",
        "cache:relative",
        "cache:/data:",
        "cache:/data:rw:extra",
    ] {
        let f = Fixture::new();
        fs::write(
            f.dir.join("config/hosts/dev.toml"),
            format!(
                "[container]
image='fixture:latest'
volumes=[{mapping:?}]
[ssh]
user='dev'
"
            ),
        )
        .unwrap();
        assert!(
            !f.run(&["host", "start", "dev"]).status.success(),
            "{mapping}"
        );
        assert!(!f.dir.join("calls").exists(), "{mapping}");
    }
    for declarations in [
        "[[instance_volumes]]
name='data'
target={path='/data'}
[[instance_volumes]]
name='data'
target={path='/other'}",
        "[home]
enabled=true
[[instance_volumes]]
name='home'
target={home=true}",
        "[[instance_volumes]]
name='data'
target={home=false}",
        "[[instance_volumes]]
name='data'
target={home=true,path='/data'}",
        "[[instance_volumes]]
name='../data'
target={path='/data'}",
        "[[instance_volumes]]
name='data'
target={path='/data/../etc'}",
    ] {
        let f = Fixture::new();
        fs::write(
            f.dir.join("config/hosts/dev.toml"),
            format!(
                "[container]
image='fixture:latest'
[ssh]
user='dev'
{declarations}
"
            ),
        )
        .unwrap();
        assert!(
            !f.run(&["host", "start", "dev"]).status.success(),
            "{declarations}"
        );
        assert!(!f.dir.join("calls").exists(), "{declarations}");
    }
}

#[test]
fn instance_volume_failure_retries_and_destination_conflicts_are_rejected() {
    let f = Fixture::new();
    let path = f.dir.join("config/hosts/dev.toml");
    let config = "[container]
image='fixture:latest'
[ssh]
user='dev'
[[instance_volumes]]
name='data'
target={path='/data'}
[instance_volumes.init]
command='echo partial >> count; exit 42'
";
    fs::write(&path, config).unwrap();
    assert!(!f.run(&["host", "start", "dev"]).status.success());
    let stopped = f.ok(&["host", "status", "dev"]);
    assert_eq!(stopped["running"], false);
    let volume = stopped["instance_volumes"][0]["volume"].as_str().unwrap();
    let data = f.dir.join(format!("data-{volume}"));
    assert!(!data.join(".enclo-init/central").exists());
    fs::write(
        &path,
        config.replace("echo partial >> count; exit 42", "echo success >> count"),
    )
    .unwrap();
    f.ok(&["host", "start", "dev"]);
    assert_eq!(
        fs::read_to_string(data.join("count")).unwrap(),
        "partial
success
"
    );

    for extra in [
        "[[instance_volumes]]
name='other'
target={path='/data'}",
        "[[instance_volumes]]
name='other'
target={path='/data/nested'}",
    ] {
        let f = Fixture::new();
        fs::write(
            f.dir.join("config/hosts/dev.toml"),
            format!(
                "{config}
{extra}
"
            ),
        )
        .unwrap();
        assert!(!f.run(&["host", "start", "dev"]).status.success());
        assert!(!f.dir.join("machine.json").exists());
    }
}

#[test]
fn overview_lists_only_running_hosts_and_preserves_partial_results() {
    let f = Fixture::new();
    let empty = f.ok(&["status", "--json"]);
    assert_eq!(empty["hosts"], serde_json::json!([]));
    assert_eq!(empty["services"], serde_json::json!([]));
    assert_eq!(empty["sessions"], serde_json::json!([]));
    assert_eq!(empty["errors"], serde_json::json!([]));
    f.ok(&["host", "start", "dev"]);
    assert_eq!(
        f.ok(&["status", "--json"])["hosts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let text = f.run(&["status"]);
    assert!(text.status.success());
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains("Running hosts (1)"));
    assert!(text.contains("dev  running"));
    assert!(text.contains("Running services (0)"));
    assert!(text.contains("Running sessions (0)"));
    f.ok(&["host", "stop", "dev"]);
    assert_eq!(f.ok(&["status", "--json"])["hosts"], serde_json::json!([]));
    // Failure to query hosts must still return valid JSON for other sources.
    fs::write(f.dir.join("bin/podman"), "#!/bin/sh\nexit 125\n").unwrap();
    let failed = f.run(&["status", "--json"]);
    assert!(!failed.status.success());
    let status: serde_json::Value = serde_json::from_slice(&failed.stdout).unwrap();
    assert!(status["errors"][0].as_str().unwrap().starts_with("hosts:"));
    assert_eq!(status["services"], serde_json::json!([]));
    assert_eq!(status["sessions"], serde_json::json!([]));
}

#[tokio::test]
#[ignore = "binds local supervisor and session sockets"]
async fn overview_discovers_live_services_and_sessions_without_profiles() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let f = Fixture::new();
    let runtime = f.dir.join("runtime");
    let profile = std::path::Path::new("external.toml");
    let dir = enclo::connection_runtime::directory(profile, Some(&runtime)).unwrap();
    enclo::connection_runtime::prepare(&dir).unwrap();
    let listener = tokio::net::UnixListener::bind(dir.join("supervisor.sock")).unwrap();
    let supervisor = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = String::new();
        stream.read_to_string(&mut request).await.unwrap();
        assert_eq!(request, "status");
        stream.write_all(br#"{"status":{"supervisor_running":true,"supervisor_pid":123,"transport_ready":false,"target":"remote","last_error":"SSH disconnected","secrets":{"running":true,"pid":456}},"error":null}"#).await.unwrap();
    });
    let registration = enclo::session_registry::Registry::resolve(profile, Some(&runtime))
        .unwrap()
        .register("remote".into())
        .unwrap();
    let id = registration.info.id.clone();
    let session = tokio::spawn(async move {
        registration.next_request().await.unwrap();
    });
    let output = tokio::process::Command::from(f.command(&["status", "--json"]))
        .output()
        .await
        .unwrap();
    supervisor.await.unwrap();
    session.await.unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let status: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(status["services"][0]["connection"], "external");
    assert_eq!(status["services"][0]["transport_ready"], false);
    assert_eq!(status["services"][0]["secrets"]["pid"], 456);
    assert_eq!(status["sessions"][0]["id"], id);
    assert_eq!(status["sessions"][0]["connection"], "external");
    assert_eq!(status["errors"], serde_json::json!([]));
    // Overview must never start hosts, services, or a daemon.
    let calls = fs::read_to_string(f.dir.join("calls")).unwrap();
    assert_eq!(calls.lines().count(), 1);
    assert!(calls.contains("\"ps\""));
}

#[tokio::test]
#[ignore = "binds local supervisor and session sockets"]
async fn overview_keeps_sessions_when_services_stop_or_time_out() {
    for stalled in [false, true] {
        let f = Fixture::new();
        let runtime = f.dir.join("runtime");
        let profile = std::path::Path::new("work.toml");
        let registration = enclo::session_registry::Registry::resolve(profile, Some(&runtime))
            .unwrap()
            .register("remote".into())
            .unwrap();
        let id = registration.info.id.clone();
        let session = tokio::spawn(async move {
            registration.next_request().await.unwrap();
        });
        let dir = enclo::connection_runtime::directory(profile, Some(&runtime)).unwrap();
        let listener = tokio::net::UnixListener::bind(dir.join("supervisor.sock")).unwrap();
        let supervisor = if stalled {
            Some(tokio::spawn(async move {
                let (_stream, _) = listener.accept().await.unwrap();
                std::future::pending::<()>().await;
            }))
        } else {
            // A stale socket remains after a supervisor exits.
            drop(listener);
            None
        };
        let started = std::time::Instant::now();
        let output = tokio::process::Command::from(f.command(&["status", "--json"]))
            .output()
            .await
            .unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(8));
        if let Some(supervisor) = supervisor {
            supervisor.abort();
        }
        session.await.unwrap();
        assert_eq!(output.status.success(), !stalled);
        let status: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(status["sessions"][0]["id"], id);
        assert_eq!(status["services"], serde_json::json!([]));
        if stalled {
            assert_eq!(status["errors"][0], "services/work: status query timed out");
        } else {
            assert_eq!(status["errors"], serde_json::json!([]));
        }
    }
}

#[test]
fn overview_times_out_podman_without_losing_other_sections() {
    let f = Fixture::new();
    fs::write(f.dir.join("bin/podman"), "#!/bin/sh\nexec sleep 30\n").unwrap();
    let started = std::time::Instant::now();
    let output = f.run(&["status", "--json"]);
    assert!(started.elapsed() < std::time::Duration::from_secs(12));
    assert!(!output.status.success());
    let status: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(status["errors"][0], "hosts: Podman query timed out");
    assert_eq!(status["services"], serde_json::json!([]));
    assert_eq!(status["sessions"], serde_json::json!([]));
}

#[test]
fn rename_copies_volumes_moves_identity_and_retargets_connections() {
    let f = Fixture::new();
    let config = r#"
[container]
image = "fixture:latest"
[ssh]
user = "dev"
[[instance_volumes]]
name = "home"
target = { home = true }
[instance_volumes.init]
command = "echo home >> count"
[[instance_volumes]]
name = "workspace"
target = { path = "/workspace" }
[instance_volumes.init]
command = "echo workspace >> count"
"#;
    fs::write(f.dir.join("config/hosts/dev.toml"), config).unwrap();
    fs::write(
        f.dir.join("config/connections/work.toml"),
        "# keep me\n[target]\nhost = \"dev\" # inline\n",
    )
    .unwrap();
    fs::write(
        f.dir.join("config/connections/other.toml"),
        "[target]\nhost='elsewhere'\n",
    )
    .unwrap();
    let first = f.ok(&["host", "start", "dev"]);
    let old: Vec<String> = first["instance_volumes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["volume"].as_str().unwrap().to_owned())
        .collect();
    fs::write(f.dir.join("home/notes"), "keep").unwrap();
    let key = fs::read(f.state().join("client_ed25519")).unwrap();

    // A running host is never renamed, and nothing is changed.
    let running = f.run(&["host", "rename", "dev", "forbes"]);
    assert!(!running.status.success());
    let stderr = String::from_utf8_lossy(&running.stderr);
    assert!(stderr.contains("stop it first"), "{stderr}");
    assert!(f.dir.join("config/hosts/dev.toml").exists());

    f.ok(&["host", "stop", "dev"]);
    // A failed copy leaves no partial volumes and the old host can be retried.
    fs::write(f.dir.join("fail-import"), "").unwrap();
    assert!(!f.run(&["host", "rename", "dev", "forbes"]).status.success());
    assert!(fs::read_dir(&f.dir).unwrap().all(|e| !e
        .unwrap()
        .file_name()
        .to_string_lossy()
        .contains("forbes")));
    assert!(f.dir.join("config/hosts/dev.toml").exists());
    fs::remove_file(f.dir.join("fail-import")).unwrap();

    let report = f.ok(&["host", "rename", "dev", "forbes"]);
    assert_eq!(report["volumes"].as_array().unwrap().len(), 2);
    assert!(!f.dir.join("config/hosts/dev.toml").exists());
    assert_eq!(
        fs::read_to_string(f.dir.join("config/hosts/forbes.toml")).unwrap(),
        config
    );
    assert_eq!(
        fs::read_to_string(f.dir.join("config/connections/work.toml")).unwrap(),
        "# keep me\n[target]\nhost = \"forbes\" # inline\n"
    );
    assert_eq!(
        fs::read_to_string(f.dir.join("config/connections/other.toml")).unwrap(),
        "[target]\nhost='elsewhere'\n"
    );
    let new_state = f.state().parent().unwrap().join("forbes");
    assert!(!f.state().exists());
    assert_eq!(fs::read(new_state.join("client_ed25519")).unwrap(), key);
    // Originals are retained.
    assert!(f.dir.join("volume.json").exists());
    assert!(f.dir.join(format!("volume-{}.json", old[1])).exists());
    assert_eq!(
        fs::read_to_string(f.dir.join("home/notes")).unwrap(),
        "keep"
    );

    let started = f.ok(&["host", "start", "forbes"]);
    let new: Vec<&str> = started["instance_volumes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["volume"].as_str().unwrap())
        .collect();
    assert!(new[0].ends_with("-forbes"));
    assert!(new[1].ends_with("-6-forbes-workspace"));
    for (volume, report) in new.iter().zip(report["volumes"].as_array().unwrap()) {
        assert_eq!(report["to"], *volume);
    }
    // Data and initialization checkpoints travel with the volumes.
    let home = f.dir.join(format!("data-{}", new[0]));
    assert_eq!(fs::read_to_string(home.join("notes")).unwrap(), "keep");
    assert_eq!(fs::read_to_string(home.join("count")).unwrap(), "home\n");
    assert_eq!(
        fs::read_to_string(f.dir.join(format!("data-{}/count", new[1]))).unwrap(),
        "workspace\n"
    );
    assert_eq!(fs::read(new_state.join("client_ed25519")).unwrap(), key);
    // Renaming onto an existing host profile is refused.
    fs::write(f.dir.join("config/hosts/dev.toml"), config).unwrap();
    f.ok(&["host", "stop", "forbes"]);
    let taken = f.run(&["host", "rename", "forbes", "dev"]);
    assert!(String::from_utf8_lossy(&taken.stderr).contains("already exists"));
}

#[test]
fn rename_leaves_externally_managed_profiles_alone() {
    let f = Fixture::new();
    let config = "[container]\nimage='fixture:latest'\n[ssh]\nuser='dev'\n[home]\nenabled=true\n";
    let source = f.dir.join("dotfiles");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("dev.toml"), config).unwrap();
    fs::write(source.join("work.toml"), "[target]\nhost='dev'\n").unwrap();
    fs::remove_file(f.dir.join("config/hosts/dev.toml")).unwrap();
    fs::remove_file(f.dir.join("config/connections/work.toml")).unwrap();
    std::os::unix::fs::symlink(source.join("dev.toml"), f.dir.join("config/hosts/dev.toml"))
        .unwrap();
    std::os::unix::fs::symlink(
        source.join("work.toml"),
        f.dir.join("config/connections/work.toml"),
    )
    .unwrap();
    f.ok(&["host", "start", "dev"]);
    fs::write(f.dir.join("home/notes"), "keep").unwrap();
    f.ok(&["host", "stop", "dev"]);
    // The dotfiles source was renamed first: the new profile already exists.
    fs::write(source.join("forbes.toml"), config).unwrap();
    std::os::unix::fs::symlink(
        source.join("forbes.toml"),
        f.dir.join("config/hosts/forbes.toml"),
    )
    .unwrap();
    fs::remove_file(f.dir.join("config/hosts/dev.toml")).unwrap();
    let result = f.run(&["host", "rename", "dev", "forbes"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["profile_moved"], false);
    assert_eq!(report["connections"], serde_json::json!([]));
    assert_eq!(report["unchanged_connections"].as_array().unwrap().len(), 1);
    assert!(String::from_utf8_lossy(&result.stderr).contains("still targets host 'dev'"));
    assert_eq!(
        fs::read_to_string(source.join("work.toml")).unwrap(),
        "[target]\nhost='dev'\n"
    );
    assert!(
        fs::symlink_metadata(f.dir.join("config/connections/work.toml"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    let started = f.ok(&["host", "start", "forbes"]);
    let home = started["home"]["volume"].as_str().unwrap();
    assert!(home.ends_with("-forbes"));
    assert_eq!(
        fs::read_to_string(f.dir.join(format!("data-{home}/notes"))).unwrap(),
        "keep"
    );
}

#[test]
fn failed_rename_is_undone_and_can_be_retried() {
    let f = Fixture::new();
    let config = "[container]\nimage='fixture:latest'\n[ssh]\nuser='dev'\n[home]\nenabled=true\n";
    fs::write(f.dir.join("config/hosts/dev.toml"), config).unwrap();
    f.ok(&["host", "start", "dev"]);
    fs::write(f.dir.join("home/notes"), "keep").unwrap();
    let key = fs::read(f.state().join("client_ed25519")).unwrap();
    // An exported ~/.ssh/config entry for the old name.
    let home = f.dir.join("user-home");
    fs::create_dir_all(home.join(".ssh")).unwrap();
    let exported = f
        .command(&["host", "export", "dev", "--add"])
        .env("HOME", &home)
        .output()
        .unwrap();
    assert!(exported.status.success());
    f.ok(&["host", "stop", "dev"]);
    let volumes = || {
        let mut names: Vec<_> = fs::read_dir(&f.dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("volume"))
            .collect();
        names.sort();
        names
    };
    let before = volumes();
    let new_state = f.state().parent().unwrap().join("forbes");

    // The last step, removing the old container, fails: everything is undone.
    fs::write(f.dir.join("fail-rm"), "").unwrap();
    let failed = f
        .command(&["host", "rename", "dev", "forbes"])
        .env("HOME", &home)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(!failed.status.success());
    assert!(stderr.contains("failed and was undone"), "{stderr}");
    assert_eq!(volumes(), before);
    assert!(f.dir.join("config/hosts/dev.toml").exists());
    assert!(!f.dir.join("config/hosts/forbes.toml").exists());
    assert_eq!(fs::read(f.state().join("client_ed25519")).unwrap(), key);
    assert!(!new_state.exists());
    assert_eq!(f.ok(&["host", "status", "dev"])["running"], false);
    assert_eq!(
        fs::read_to_string(f.dir.join("config/connections/work.toml")).unwrap(),
        "[target]\nhost='dev'\n"
    );

    // A leftover lock-only state directory does not block the retry.
    fs::create_dir_all(&new_state).unwrap();
    fs::set_permissions(&new_state, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(new_state.join("lifecycle.lock"), "").unwrap();
    fs::remove_file(f.dir.join("fail-rm")).unwrap();
    let renamed = f
        .command(&["host", "rename", "dev", "forbes"])
        .env("HOME", &home)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&renamed.stderr);
    assert!(renamed.status.success(), "{stderr}");
    let report: serde_json::Value = serde_json::from_slice(&renamed.stdout).unwrap();
    assert_eq!(
        report["exported_ssh_aliases"],
        serde_json::json!(["enclo-dev"])
    );
    assert!(
        stderr.contains("enclo host export forbes --add"),
        "{stderr}"
    );
    assert!(!f.state().exists());
    assert_eq!(fs::read(new_state.join("client_ed25519")).unwrap(), key);
    assert!(f.ok(&["host", "status", "forbes"]).is_null());
    let started = f.ok(&["host", "start", "forbes"]);
    let volume = started["home"]["volume"].as_str().unwrap();
    assert_eq!(
        fs::read_to_string(f.dir.join(format!("data-{volume}/notes"))).unwrap(),
        "keep"
    );

    // Real state for the new name is still refused before anything changes.
    let g = Fixture::new();
    g.ok(&["host", "start", "dev"]);
    g.ok(&["host", "stop", "dev"]);
    let taken = g.state().parent().unwrap().join("forbes");
    fs::create_dir_all(&taken).unwrap();
    fs::write(taken.join("client_ed25519"), "other").unwrap();
    let refused = g.run(&["host", "rename", "dev", "forbes"]);
    assert!(String::from_utf8_lossy(&refused.stderr).contains("already exists"));
    assert!(g.ok(&["host", "status", "dev"]).is_object());
}

/// Serve a live session owner that answers status queries until dropped.
fn serve_session(
    runtime: &std::path::Path,
    connection: &str,
    target: &str,
) -> (String, tokio::task::JoinHandle<()>) {
    let registration = enclo::session_registry::Registry::resolve(
        std::path::Path::new(&format!("{connection}.toml")),
        Some(runtime),
    )
    .unwrap()
    .register(target.into())
    .unwrap();
    let id = registration.info.id.clone();
    let task = tokio::spawn(async move { while registration.next_request().await.is_ok() {} });
    (id, task)
}

#[tokio::test]
#[ignore = "binds local session sockets"]
async fn host_stop_finds_sessions_through_exported_aliases_and_unresponsive_owners() {
    use std::os::unix::fs::DirBuilderExt;
    let f = Fixture::new();
    let runtime = f.dir.join("runtime");
    let endpoint = f.ok(&["host", "start", "dev"]);
    let port = endpoint["port"].as_u64().unwrap();
    let stop = || async {
        tokio::process::Command::from(f.command(&["host", "stop", "dev"]))
            .output()
            .await
            .unwrap()
    };
    // A session elsewhere does not block stopping.
    let (_, other) = serve_session(&runtime, "remote", "server.example");
    // The default exported alias, and any alias that resolves to the port.
    for target in ["enclo-dev", "work-box"] {
        fs::write(f.dir.join("ssh-aliases"), format!("work-box {port}\n")).unwrap();
        let (id, task) = serve_session(&runtime, "manual", target);
        let result = stop().await;
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success());
        assert!(stderr.contains("active sessions"), "{stderr}");
        assert!(stderr.contains(&id), "{stderr}");
        task.abort();
        let _ = task.await;
    }
    // An owner that never answers is listed as an error by status and blocks
    // a stop unless its connection profile targets another host.
    let dir =
        enclo::connection_runtime::directory(std::path::Path::new("stuck.toml"), Some(&runtime))
            .unwrap();
    enclo::connection_runtime::prepare(&dir).unwrap();
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(dir.join("sessions"))
        .unwrap();
    let stuck = "0123456789abcdef0123456789abcdef";
    let listener = tokio::net::UnixListener::bind(dir.join("sessions").join(stuck)).unwrap();
    let hold = tokio::spawn(async move {
        let mut streams = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            streams.push(stream);
        }
    });
    let status = tokio::process::Command::from(f.command(&["status", "--json"]))
        .output()
        .await
        .unwrap();
    let status: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status["sessions"].as_array().unwrap().len(), 1);
    assert!(status["errors"][0]
        .as_str()
        .unwrap()
        .starts_with(&format!("sessions/stuck/{stuck}")));
    let result = stop().await;
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(!result.status.success());
    assert!(stderr.contains("did not answer"), "{stderr}");
    fs::write(
        f.dir.join("config/connections/stuck.toml"),
        "[target]\nhost='other'\n",
    )
    .unwrap();
    let result = stop().await;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    hold.abort();
    other.abort();
}
