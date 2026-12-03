#!/usr/bin/env python3
"""Exercise the installer with fake artifacts and isolated homes on both OS paths."""
from pathlib import Path
import os
import shutil
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).with_name('install.sh')
BINARIES = ['enclo', 'enclo-secret-store-pass', 'enclo-secret-store-aws-vault',
            'enclo-secret-store-github', 'enclo-secret-store-codex', 'enclo-secrets',
            'enclo-container-client', 'enclo-web', 'enclo-tunnel', 'enclo-aws-credentials']

class InstallerTest(unittest.TestCase):
    def test_platforms_do_not_register_or_control_daemons(self):
        for platform in ['Linux', 'Darwin']:
            with self.subTest(platform=platform), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                (root / 'scripts').mkdir()
                shutil.copyfile(SCRIPT, root / 'scripts/install.sh')
                artifacts = list(BINARIES)
                if platform == 'Darwin':
                    artifacts += ['enclo-secret-store-keychain', 'enclo-secret-approve-macos',
                                  'linux/enclo-container-client', 'linux/enclo-web', 'linux/enclo-tunnel', 'linux/enclo-aws-credentials']
                for name in artifacts:
                    path = root / 'target/release' / name
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_text('#!/bin/sh\nexit 0\n')
                    path.chmod(0o755)
                fakebin = root / 'bin'
                fakebin.mkdir()
                for name, body in [('uname', f'echo {platform}'), ('systemctl', 'exit 99'),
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
                for name in artifacts:
                    self.assertTrue((install_home / '.local/bin' / name).is_file(), name)
                self.assertFalse((install_home / '.config/systemd').exists())
                self.assertFalse((install_home / '.local/share/dbus-1').exists())
                self.assertFalse((install_home / 'Library/LaunchAgents').exists())
                self.assertFalse((install_home / '.local/bin/linux/enclo-container-bridge').exists())

if __name__ == '__main__':
    unittest.main()
