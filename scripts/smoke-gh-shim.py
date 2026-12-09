#!/usr/bin/env python3
"""Opt-in check of the gh proxy shim over plain SSH to an existing enclo host.

The connection must list gh in [services.shims] programs.

Unlike smoke-local-machine.py this targets a host you already run (for example
`--ssh enclo-forbes`) with its connection services started, because the point
is to see what ordinary SSH logins from other tools get. It changes nothing
unless asked:

  --install-client PATH   reinstall the container client in the host from PATH
                          (a Linux build), reusing the connection's published
                          settings, as a services reload with that client would.
  --restart-sshd NAME     restart enclo-sshd in the systemd-mode container NAME
                          after validating its configuration. Run `enclo host
                          start HOST` with the new enclo first so the bootstrap
                          files are current. Open SSH sessions are kept.

Then, over fresh non-interactive SSH sessions, it checks that ~/.local/bin leads
PATH (also for a login shell), `gh` resolves to the shim, the shim finds the real
gh, and unless --offline that `gh api user` reaches GitHub through the proxy (the
host may ask you to approve the GitHub token).
"""
import argparse
from pathlib import Path
import shlex
import subprocess
import sys

PODMAN = ['podman'] + (['--remote=false'] if sys.platform.startswith('linux') else [])


def ssh(target, script, stdin=None, timeout=60):
    result = subprocess.run(['ssh', '-T', '-o', 'BatchMode=yes', target, script], input=stdin,
                            capture_output=True, timeout=timeout)
    return result.returncode, result.stdout.decode().strip(), result.stderr.decode().strip()


def check(name, ok, detail=''):
    print(f"{'ok  ' if ok else 'FAIL'} {name}" + (f': {detail}' if detail and not ok else ''))
    return ok


def install_client(target, connection, client):
    active = f'"$HOME/.local/state/enclo/connections/{connection}/active.json"'
    script = ('set -e; t=$(mktemp); trap \'rm -f "$t"\' EXIT; cat > "$t"; chmod 700 "$t"; '
              f'"$t" service-install {shlex.quote(connection)} < {active}')
    code, _, err = ssh(target, script, stdin=client.read_bytes(), timeout=120)
    if code:
        sys.exit(f'client installation failed: {err}')


def restart_sshd(container):
    script = ('set -e; grep -q sshd-path.sh /etc/systemd/system/enclo-sshd.service || '
              '{ echo "enclo-sshd.service predates the gh shim; run enclo host start first" >&2; exit 1; }; '
              'sh /run/enclo-ssh/sshd-path.sh; /usr/sbin/sshd -t -f /run/enclo-ssh/sshd_config; '
              'systemctl restart enclo-sshd.service')
    result = subprocess.run([*PODMAN, 'exec', '--user=0', container, 'sh', '-c', script],
                            capture_output=True, text=True, timeout=120)
    if result.returncode:
        sys.exit(f'sshd restart failed: {result.stderr.strip()}')


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--ssh', required=True, help='SSH destination of the host, e.g. enclo-forbes')
    parser.add_argument('--connection', help='connection name for --install-client (default: --ssh without enclo-)')
    parser.add_argument('--install-client', type=Path, metavar='PATH')
    parser.add_argument('--restart-sshd', metavar='CONTAINER')
    parser.add_argument('--offline', action='store_true', help='skip the GitHub request through the proxy')
    args = parser.parse_args()
    if args.install_client:
        install_client(args.ssh, args.connection or args.ssh.removeprefix('enclo-'), args.install_client)
    if args.restart_sshd:
        restart_sshd(args.restart_sshd)

    passed = True
    _, home, _ = ssh(args.ssh, 'printf %s "$HOME"')
    shim = f'{home}/.local/bin/gh'
    _, path, _ = ssh(args.ssh, 'printf %s "$PATH"')
    passed &= check('~/.local/bin leads PATH for SSH commands', path.startswith(f'{home}/.local/bin:'), path)
    _, found, _ = ssh(args.ssh, 'command -v gh; readlink "$(command -v gh)"')
    passed &= check('gh resolves to the shim', found == f'{shim}\n../libexec/enclo/enclo-proxy-shim', found)
    _, login, err = ssh(args.ssh, 'exec "$SHELL" -lc "command -v gh" </dev/null')
    passed &= check('gh resolves to the shim in a login shell', login == shim, login or err)
    code, version, err = ssh(args.ssh, 'gh --version')
    passed &= check('shim runs the real gh', code == 0 and version.startswith('gh version'), err)
    if not args.offline:
        code, user, err = ssh(args.ssh, 'gh api user --jq .login', timeout=180)
        passed &= check('gh api reaches GitHub through the proxy', code == 0 and bool(user), err)
    sys.exit(0 if passed else 1)


if __name__ == '__main__':
    main()
