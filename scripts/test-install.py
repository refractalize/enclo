#!/usr/bin/env python3
"""Exercise the installer with fake artifacts and isolated homes on both OS paths."""
from pathlib import Path
import os
import shutil
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).with_name('install.sh')
HOST_HELPERS = ['enclo-secret-store-pass', 'enclo-secret-store-aws-vault',
                'enclo-secret-store-github', 'enclo-secret-store-codex', 'enclo-secrets']
TARGET_PROGRAMS = ['enclo-container-client', 'enclo-web', 'enclo-tunnel', 'enclo-aws-credentials']
MUSL = 'aarch64-unknown-linux-musl'

class InstallerTest(unittest.TestCase):
    def test_platforms_do_not_register_or_control_daemons(self):
        for platform in ['Linux', 'Darwin']:
            with self.subTest(platform=platform), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                (root / 'scripts').mkdir()
                shutil.copyfile(SCRIPT, root / 'scripts/install.sh')
                helpers = list(HOST_HELPERS)
                if platform == 'Darwin':
                    helpers += ['enclo-secret-store-keychain', 'enclo-secret-approve-macos']
                    targets = {MUSL: [f'targets/{MUSL}/{p}' for p in TARGET_PROGRAMS]}
                else:
                    targets = {'x86_64-unknown-linux-gnu': list(TARGET_PROGRAMS)}
                artifacts = ['enclo'] + helpers + [a for built in targets.values() for a in built]
                for name in artifacts:
                    path = root / 'target/release' / name
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_text('#!/bin/sh\nexit 0\n')
                    path.chmod(0o755)
                fakebin = root / 'bin'
                fakebin.mkdir()
                uname = f'[ "$1" = -m ] && echo x86_64 || echo {platform}'
                for name, body in [('uname', uname), ('systemctl', 'exit 99'),
                                   ('launchctl', 'exit 99')]:
                    path = fakebin / name
                    path.write_text(f'#!/bin/sh\n{body}\n')
                    path.chmod(0o755)
                install_home = root / 'home'
                installed = install_home / '.local/bin/enclo'
                installed.parent.mkdir(parents=True)
                installed.write_text('previous binary')
                env = dict(os.environ, HOME=str(install_home), PATH=f'{fakebin}:/usr/bin:/bin')
                # Missing artifacts must not partially overwrite an installation.
                required = root / 'target/release/enclo-secrets'
                required.chmod(0o644)
                result = subprocess.run(['bash', str(root / 'scripts/install.sh')], env=env,
                                        capture_output=True, text=True)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(installed.read_text(), 'previous binary')
                required.chmod(0o755)
                result = subprocess.run(['bash', str(root / 'scripts/install.sh')], env=env,
                                        capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stderr)
                local = install_home / '.local'
                self.assertEqual(sorted(p.name for p in (local / 'bin').iterdir()), ['enclo'])
                for name in helpers:
                    self.assertTrue((local / 'libexec/enclo' / name).is_file(), name)
                for triple in targets:
                    for name in TARGET_PROGRAMS:
                        self.assertTrue((local / 'share/enclo/targets' / triple / name).is_file(), name)
                self.assertFalse((install_home / '.config/systemd').exists())
                self.assertFalse((install_home / '.local/share/dbus-1').exists())
                self.assertFalse((install_home / 'Library/LaunchAgents').exists())

if __name__ == '__main__':
    unittest.main()
