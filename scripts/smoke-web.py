#!/usr/bin/env python3
"""Exercise web publishing with an isolated Podman host, Caddy and optional browser."""
import argparse
import base64
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import tempfile
import time

# A small HTTP and WebSocket endpoint for checking streams across Caddy updates.
APP = """
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import base64, hashlib, socket, threading
class App(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.headers.get('Upgrade', '').lower() == 'websocket':
            self.send_response(101)
            self.send_header('Connection', 'upgrade')
            self.send_header('Upgrade', 'websocket')
            key = self.headers['Sec-WebSocket-Key'] + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11'
            self.send_header('Sec-WebSocket-Accept', base64.b64encode(hashlib.sha1(key.encode()).digest()).decode())
            self.end_headers()
            if self.rfile.read(6): self.wfile.write(bytes([129, 2]) + b'ok')
        else:
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b'<title>Enclo web fixture</title>')
class IPv6Server(ThreadingHTTPServer):
    address_family = socket.AF_INET6
ipv6 = IPv6Server(('::1', 5174), App)
threading.Thread(target=ipv6.serve_forever, daemon=True).start()
ThreadingHTTPServer(('127.0.0.1', 5173), App).serve_forever()
"""

def free_port():
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        return sock.getsockname()[1]

def check_https(root, binaries, env, target_port, expected_body):
    """Use a separate connection to the same target and an isolated local Caddy CA."""
    admin, public, plain = free_port(), free_port(), free_port()
    name = 'https-' + os.urandom(4).hex()
    directory = root / name
    directory.mkdir()
    profile = directory / (name + '.toml')
    trust = directory / 'preview-root.pem'
    # Connect to the same container without claiming its managed desktop a second time.
    ssh_config = subprocess.check_output([binaries/'enclo','host','export','default','--ssh-alias',name],env=env,text=True,timeout=30)
    (directory/'ssh_config').write_text(ssh_config)
    profile.write_text(f'''[target]
ssh="{name}"
config="ssh_config"
[services]
client_binary="{binaries}/enclo-container-client"
[services.web]
allow_https=true
namespace="{name}"
admin="127.0.0.1:{admin}"
server="preview"
http_port={plain}
https_port={public}
ca_certificate="preview-root.pem"
''')
    fallback = {"handle":[{"handler":"static_response","status_code":404}]}
    config = {
        "admin":{"listen":f"127.0.0.1:{admin}", "config":{"persist":False}},
        "apps":{
            "pki":{"certificate_authorities":{"local":{"install_trust":False}}},
            "tls":{"automation":{"policies":[{"issuers":[{"module":"internal"}]}]}},
            "http":{"http_port":plain,"https_port":public,"servers":{
                "preview":{"listen":[f"127.0.0.1:{plain}"],"automatic_https":{"disable":True},"routes":[fallback]},
                "preview-https":{
                "listen":[f"127.0.0.1:{public}",f"[::1]:{public}"],
                "automatic_https":{"disable_redirects":True},
                "tls_connection_policies":[{}], "routes":[fallback]}}}
        }
    }
    cfg = directory / 'caddy.json'
    cfg.write_text(json.dumps(config))
    def cli(*args, check=True):
        result = subprocess.run([binaries/'enclo', *args], env=env, text=True,
                                capture_output=True, timeout=100)
        if check and result.returncode:
            raise RuntimeError(f'{args}: {result.stderr}')
        return result
    def shell(*args, check=True):
        return cli('session','--profile',profile,'--',*args, check=check)
    def web(*args, check=True):
        return shell('enclo','web',*args,check=check)
    with (directory/'caddy.log').open('w') as log:
        proc = subprocess.Popen(['caddy','run','--config',cfg],stdout=log,stderr=log,
                                env=dict(env,XDG_DATA_HOME=str(directory/'data'),XDG_CONFIG_HOME=str(directory/'config')))
        try:
            root_cert = directory/'data/caddy/pki/authorities/local/root.crt'
            for _ in range(100):
                if root_cert.is_file() or proc.poll() is not None:
                    break
                time.sleep(.05)
            if not root_cert.is_file():
                raise RuntimeError((directory/'caddy.log').read_text())
            trust.write_bytes(root_cert.read_bytes())
            cli('connections','start','--profile',profile)
            url = f'https://app.{name}.localhost:{public}'
            assert web('publish','app','--port',target_port,'--require-https').stdout.strip() == url
            assert web('publish','app','--port',target_port).stdout.strip() == url
            def http_url(site):
                return f'http://{site}.{name}.localhost:{plain}'
            def https_url(site):
                return f'https://{site}.{name}.localhost:{public}'
            def check_page(endpoint):
                response = subprocess.check_output(['curl','--noproxy','*','--cacert',trust,'-sS',
                                                    '--max-time','10','-w','%{http_code}',endpoint+expected_body[0]])
                assert response.endswith(b'200') and expected_body[1] in response
            check_page(url)
            assert web('publish','plain','--port',target_port,'--scheme','http').stdout.strip() == http_url('plain')
            check_page(http_url('plain'))
            both = ['--scheme','https','--scheme','http']
            assert web('publish','dual','--port',target_port,*both).stdout.splitlines() == [https_url('dual'), http_url('dual')]
            for preview in (http_url('dual'),https_url('dual')):
                check_page(preview)
            listing = cli('web','list',name).stdout
            assert http_url('app') not in listing and https_url('plain') not in listing
            assert all(endpoint in listing for endpoint in [http_url('plain'),https_url('app'),http_url('dual'),https_url('dual')])
            cli('connections','reload','--profile',profile)
            for preview in (http_url('dual'),https_url('dual')):
                check_page(preview)
            web('unpublish','dual')
            assert 'dual.' not in web('list').stdout
            owner = """import subprocess,sys
with subprocess.Popen(['enclo','web','serve','leased','--port','1','--scheme','http','--scheme','https'],stdout=subprocess.PIPE,text=True) as p:
    try:
        assert [p.stdout.readline().strip(),p.stdout.readline().strip()]==sys.argv[1:]
        listing=subprocess.check_output(['enclo','web','list'],text=True)
        assert all(url in listing for url in sys.argv[1:])
    finally:
        p.terminate()
"""
            shell('python3','-c',owner,http_url('leased'),https_url('leased'))
            subprocess.run(['openssl','req','-x509','-newkey','ec','-pkeyopt','ec_paramgen_curve:P-256',
                            '-noenc','-keyout',directory/'other.key','-out',trust,'-subj','/CN=Unrelated Test Root',
                            '-days','1'],check=True,capture_output=True)
            for op,site in [('publish','app'),('publish','plain'),('serve','untrusted')]:
                failed = web(op,site,'--port',target_port,*both,check=False)
                assert failed.returncode and not failed.stdout and 'TLS' in failed.stderr, failed
            listing = web('list').stdout
            assert url in listing and 'untrusted' not in listing and 'leased' not in listing
            assert http_url('plain') in listing and https_url('plain') not in listing and http_url('app') not in listing
            for server, absent in [('preview','app'),('preview-https','plain')]:
                routes = subprocess.check_output(['curl','--noproxy','*','-fsS',
                        f'http://127.0.0.1:{admin}/config/apps/http/servers/{server}/routes'])
                for site in ('untrusted','leased','dual',absent):
                    assert f'{site}.{name}.localhost'.encode() not in routes
        finally:
            try:
                cli('connections','stop','--profile',profile,check=False)
            finally:
                proc.terminate()
                proc.wait(timeout=10)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--image', default='localhost/enclo-ssh-test:latest')
    parser.add_argument('--ssh-user', default='developer')
    parser.add_argument('--browser', help='Chromium-family executable for the browser check')
    args = parser.parse_args()
    binaries = Path(__file__).resolve().parents[1] / 'target/debug'
    with tempfile.TemporaryDirectory(prefix='ew-') as name:
        root = Path(name)
        env = dict(os.environ, ENCLO_CONFIG_DIR=name, ENCLO_RUNTIME_DIR=str(root/'r'),
                   ENCLO_STATE_DIR=str(root/'s'), ENCLO_LOG_TARGET='file')
        def cli(*argv, check=True):
            result = subprocess.run([binaries/'enclo', *argv], env=env, capture_output=True,
                                    text=True, timeout=100)
            if check and result.returncode:
                raise RuntimeError(f'{argv}: {result.stderr}')
            return result
        def shell(*argv, check=True):
            return cli('session', 'fixture', '--', *argv, check=check)
        def web(*argv, check=True):
            return shell('enclo','web',*argv,check=check)
        admin, public = free_port(), free_port()
        (root/'hosts').mkdir()
        (root/'connections').mkdir()
        (root/'hosts/default.toml').write_text(f'[container]\nimage={json.dumps(args.image)}\nhostname="enclo-oak-default"\n[ssh]\nuser={json.dumps(args.ssh_user)}\n')
        (root/'connections/fixture.toml').write_text(f'''[target]
host="default"
[services]
client_binary="{binaries}/enclo-container-client"
[services.web]
admin="127.0.0.1:{admin}"
server="preview"
public_port={public}
[services.tunnel]
enabled=true
[services.agent_skills]
enabled=true
''')
        fallback = {"handle":[{"handler":"static_response","status_code":404}]}
        config = {"admin":{"listen":f"127.0.0.1:{admin}","config":{"persist":False}},
                  "apps":{"http":{"servers":{"preview":{"listen":[f"127.0.0.1:{public}"],
                        "automatic_https":{"disable":True},"routes":[fallback]}}}}}
        cfg = root/'caddy.json'
        cfg.write_text(json.dumps(config))
        def page(url):
            return subprocess.check_output(['curl','-sS','--noproxy','*','--max-time','5',
                                            '-w','%{http_code}',url],text=True)
        host = 'frontend.enclo-oak-default.localhost'
        url = f'http://{host}:{public}'
        log = (root/'caddy.log').open('w')
        caddy = subprocess.Popen(['caddy','run','--config',cfg],stdout=log,stderr=log,
                                 env=dict(env,XDG_DATA_HOME=str(root/'data'),XDG_CONFIG_HOME=str(root/'config')))
        try:
            for _ in range(100):
                try:
                    with socket.create_connection(('127.0.0.1',admin),timeout=.2): break
                except OSError: time.sleep(.05)
            profile = root/'connections/fixture.toml'
            original = profile.read_text()
            profile.write_text(original.replace('server="preview"', 'server="missing"'))
            assert cli('connections','start','fixture', check=False).returncode
            assert not (root/'r/connections/fixture/ssh-control').exists()
            profile.write_text(original)
            cli('connections','start','fixture')
            help_text=shell('enclo','--help').stdout
            assert 'Available commands: tunnel, web' in help_text
            assert shell('enclo','get','--help',check=False).returncode
            shell('sh','-c','test -f "$HOME/.agents/skills/enclo-web/SKILL.md"')
            shell('sh','-c','nohup python3 -c "$1" </dev/null >/tmp/enclo-web-fixture.log 2>&1 &','fixture',APP)
            for operation in ('publish', 'serve'):
                rejected = web(operation,'https-only','--port','5173','--require-https',check=False)
                assert rejected.returncode and not rejected.stdout and 'HTTPS is required' in rejected.stderr
            assert 'https-only' not in web('list').stdout
            assert web('publish','frontend','--port','5173').stdout.strip()==url
            assert web('publish','frontend','--port','5173').stdout.strip()==url
            assert web('publish','frontend','--port','5174',check=False).returncode
            assert 'Enclo web fixture' in page(url)
            check_https(root, binaries, env, '5173', ('/', b'Enclo web fixture'))
            def tunnel(*args, check=True):
                return shell('enclo', 'tunnel', *args, check=check)
            host_port = str(free_port())
            start = ('start', '5174', '--host-port', host_port)
            assert tunnel(*start).stdout.strip() == f'localhost:{host_port}'
            assert tunnel(*start).stdout.strip() == f'localhost:{host_port}'
            assert f'127.0.0.1:{host_port},[::1]:{host_port}' in cli('tunnel','list','fixture').stdout
            for addr in ('127.0.0.1', '[::1]'):
                assert 'Enclo web fixture' in page(f'http://{addr}:{host_port}')
            with socket.socket(socket.AF_INET6) as occupied:
                occupied.bind(('::1', 0))
                occupied.listen()
                collision = str(occupied.getsockname()[1])
                assert f'[::1]:{collision}' in tunnel('start','5174','--host-port',collision,check=False).stderr
                with socket.socket() as available:
                    available.bind(('127.0.0.1', int(collision)))
            ipv6_url = web('publish','ipv6','--port','5174').stdout.strip()
            assert 'Enclo web fixture' in page(ipv6_url)
            web('unpublish','ipv6')
            closed_url = web('publish','closed','--port','5175').stdout.strip()
            assert page(closed_url).endswith('502')
            web('unpublish','closed')
            nested_url = url.replace('frontend.', 'x.y.')
            assert web('publish','x.y','--port','5173').stdout.strip() == nested_url
            assert 'Enclo web fixture' in page(nested_url)
            assert nested_url in cli('web','list','fixture').stdout
            assert page(nested_url.replace('x.y.', 'z.y.')).endswith('404')
            web('unpublish','x.y')
            assert page(nested_url).endswith('404')
            for invalid in ['x..y', 'x.' + 'a'*64, '*.y', '.'.join(['a'*60]*4)]:
                assert web('publish',invalid,'--port','5173',check=False).returncode
            if args.browser:
                dom=subprocess.check_output([args.browser,'--headless','--disable-gpu','--no-first-run',
                    f'--user-data-dir={root}/browser','--dump-dom',url],timeout=30,text=True,stderr=subprocess.DEVNULL)
                assert '<title>Enclo web fixture</title>' in dom
            with socket.create_connection(('127.0.0.1',public),timeout=10) as ws:
                key=base64.b64encode(os.urandom(16)).decode()
                ws.sendall(f'GET / HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {key}\r\n\r\n'.encode())
                reader=ws.makefile('rb')
                assert b'101' in reader.readline()
                while reader.readline() not in (b'\r\n',b''): pass
                shell('sh','-c','enclo web serve live --port 5173 >"$HOME/web-url" 2>"$HOME/web-error" </dev/null & echo $! >"$HOME/web-pid"')
                for _ in range(30):
                    if 'leased' in web('list').stdout: break
                assert 'leased' in web('list').stdout
                ws.sendall(bytes([0x81,0x80])+os.urandom(4))
                assert reader.read(4)==b'\x81\x02ok'
                reader.close()
            shell('sh','-c','kill "$(cat "$HOME/web-pid")"')
            assert 'leased' not in web('list').stdout
            assert page(url.replace('frontend.', 'live.')).endswith('404')
            shell('sh','-c','enclo web serve live --port 5173 </dev/null >"$HOME/web-url" 2>&1 &')
            assert 'leased' in web('list').stdout
            lease_port = str(free_port())
            shell('sh', '-c', 'enclo tunnel serve 5173 --host-port "$1" </dev/null >"$HOME/tunnel-url" 2>&1 &', 'lease', lease_port)
            for _ in range(30):
                if 'leased' in tunnel('list').stdout:
                    break
            assert 'leased' in tunnel('list').stdout
            assert tunnel('stop', '--host-port', lease_port, check=False).returncode
            # Force an unexpected transport loss while keeping the supervisor alive.
            control = root/'r/connections/fixture/ssh-control'
            subprocess.run(['ssh','-F','none','-S',control,'-O','exit','fixture'],check=True,capture_output=True)
            for _ in range(100):
                if not (control.parent/'ready').exists(): break
                time.sleep(.05)
            cli('connections','reload','fixture')
            assert 'Enclo web fixture' in page(f'http://[::1]:{host_port}')
            assert 'leased' not in tunnel('list').stdout
            with socket.socket() as released:
                released.bind(('127.0.0.1', int(lease_port)))
            listing=web('list').stdout
            assert url in listing and 'leased' not in listing
            assert 'Enclo web fixture' in page(url)
            # A competing owner in the designated Caddy server must survive a failed publish.
            route = {"@id":"foreign-fixture","match":[{"host":["taken.enclo-oak-default.localhost"]}],
                     "handle":[{"handler":"static_response","body":"other owner"}]}
            routes = f'http://127.0.0.1:{admin}/config/apps/http/servers/preview/routes'
            subprocess.run(['curl','-fsS','-X','PUT',routes+'/0','-H','Content-Type: application/json',
                            '--data-binary',json.dumps(route)],check=True)
            sockets = set(control.parent.glob('web-*.sock'))
            assert web('publish','taken','--port','5173',check=False).returncode
            assert set(control.parent.glob('web-*.sock')) == sockets
            assert 'other owner' in page(url.replace('frontend.', 'taken.'))
            # Publish from two independent supervisors sharing one Caddy server.
            (root/'connections/other.toml').write_text(original)
            cli('connections','start','other')
            conflict = cli('session','other','--','enclo','tunnel','start','5173','--host-port',host_port,check=False)
            assert conflict.returncode and host_port in conflict.stderr
            tunnel('stop','--host-port',host_port)
            assert host_port not in tunnel('list').stdout
            published = shell('sh','-c', """
                enclo --connection fixture web publish first --port 5173 &
                first=$!
                enclo --connection other web publish second --port 5173 &
                second=$!
                wait "$first" && wait "$second"
            """).stdout.splitlines()
            assert len(published)==2
            for preview in published:
                assert 'Enclo web fixture' in page(preview)
            assert cli('session','other','--','enclo','web','publish','first','--port','5173',check=False).returncode
            cli('connections','stop','other')
            assert page(url.replace('frontend.', 'second.')).endswith('404')
            assert 'Enclo web fixture' in page(url.replace('frontend.', 'first.'))
            web('unpublish','frontend')
            assert page(url).endswith('404')
            web('publish','frontend','--port','5173')
            cli('connections','stop','fixture')
            assert page(url).endswith('404')
            # A killed web supervisor leaves its master and Caddy config behind.
            # The next owner should retire exactly that generation.
            cli('connections','start','fixture')
            web('publish','stale','--port','5173')
            status=json.loads(cli('connections','status','fixture').stdout)
            assert Path(status['profile'])==profile
            os.kill(status['supervisor_pid'],signal.SIGKILL)
            for _ in range(100):
                if not json.loads(cli('connections','status','fixture').stdout)['supervisor_running']: break
                time.sleep(.05)
            cli('connections','start','fixture')
            assert page(url.replace('frontend.', 'stale.')).endswith('404')
            assert not web('list').stdout.strip()
            cli('connections','stop','fixture')
            print('Passed crash recovery, concurrent publishers, HTTP, WebSocket, lease, reload, unpublish and shutdown checks.')
        finally:
            if (root/'connections/other.toml').is_file():
                cli('connections','stop','other',check=False)
            cli('connections','stop','fixture',check=False)
            cli('host','remove','default','--force',check=False)
            caddy.terminate()
            caddy.wait(timeout=10)
            log.close()

if __name__ == '__main__':
    main()
