import fcntl
import http.server
import json
import os
import pty
import select
import struct
import subprocess
import tempfile
import termios
import threading
import time

binary = os.path.abspath('target/debug/toy-agent')
state = {}

class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        assert self.headers.get('Authorization') == 'Bearer test'
        messages = body['messages']
        if '你是工具调用审查角色' in messages[0]['content']:
            state['reviews'].append(json.loads(messages[1]['content'])['tool_call']['name'])
            message = {'role': 'assistant', 'content': '{"decision":"allowed"}'}
            reason = 'stop'
        else:
            step = state['step']
            state['step'] += 1
            if step:
                state['results'].append(messages[-1]['content'])
            if step < 3:
                name, arguments = [
                    ('read', {'path': state['path']}),
                    ('edit', {'path': state['path'], 'old_text': 'before', 'new_text': 'after'}),
                    ('read', {'path': '/etc/hosts'}),
                ][step]
                message = {'role': 'assistant', 'content': '', 'tool_calls': [{
                    'id': f'call-{step}', 'type': 'function',
                    'function': {'name': name, 'arguments': json.dumps(arguments)},
                }]}
                reason = 'tool_calls'
            else:
                message = {'role': 'assistant', 'content': 'done'}
                reason = 'stop'
        response = json.dumps({'choices': [{'message': message, 'finish_reason': reason}]}).encode()
        self.send_response(200)
        self.send_header('Content-Length', str(len(response)))
        self.end_headers()
        self.wfile.write(response)

server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Handler)
threading.Thread(target=server.serve_forever, daemon=True).start()
with tempfile.TemporaryDirectory(dir='/tmp') as root:
    launch = os.path.join(root, 'launch')
    workspace = os.path.join(root, 'workspace')
    os.mkdir(launch)
    os.mkdir(workspace)
    os.mkdir(os.path.join(launch, '.toy-agent'))
    with open(os.path.join(launch, '.toy-agent', 'config.json'), 'w') as file:
        json.dump({'client': {'api_key': 'test'}}, file)
    inside = os.path.join(workspace, 'inside.txt')
    env = {**os.environ, 'TOY_AGENT_SESSIONS': 'sessions', 'OPENAI_MODEL': 'test-model',
           'OPENAI_BASE_URL': f'http://127.0.0.1:{server.server_port}/v1'}
    env.pop('TOY_AGENT_CONFIG', None)
    for option, relative in [([], os.path.relpath(inside, '/tmp')), (['-C', workspace], 'inside.txt')]:
        with open(inside, 'w') as file:
            file.write('before')
        state.clear()
        state.update(step=0, path=relative, reviews=[], results=[])
        result = subprocess.run([binary, *option, 'chat', 'test-session', 'request'],
                                cwd=launch, env=env, input='', text=True,
                                capture_output=True, timeout=10)
        assert result.returncode == 0, (result.stdout, result.stderr)
        assert result.stdout.strip() == 'done', result.stdout
        assert state['reviews'] == ['read', 'edit', 'read'], state
        assert state['results'][0] == 'before', state
        assert 'rejected by user' in state['results'][2], state
        with open(inside) as file:
            assert file.read() == 'after'
        assert os.path.isfile(os.path.join(launch, 'sessions', 'test-session.jsonl'))
        os.remove(os.path.join(launch, 'sessions', 'test-session.jsonl'))
    for option, expected in [([], 'tmp'), (['--workspace', workspace], 'workspace')]:
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 24, 160, 0, 0))
        ui = subprocess.Popen([binary, *option], cwd=launch,
                              env={**env, 'TERM': 'xterm-256color', 'NO_COLOR': '1'},
                              stdin=slave, stdout=slave, stderr=slave)
        output = b''
        deadline = time.monotonic() + 10
        while expected.encode() not in output:
            if time.monotonic() > deadline:
                ui.kill()
                raise AssertionError(f'workspace missing from UI: {expected!r}, output={output[-1000:]!r}')
            if select.select([master], [], [], .2)[0]:
                output += os.read(master, 65536)
        os.write(master, b'/quit\r')
        ui.wait(timeout=10)
        assert ui.returncode == 0
        os.close(master)
        os.close(slave)
    invalid = subprocess.run([binary, '--workspace', os.path.join(root, 'missing'), 'list'],
                             cwd=launch, env=env, text=True, capture_output=True, timeout=10)
    assert invalid.returncode != 0 and 'workspace' in invalid.stderr
server.shutdown()
print('PASS: default /tmp and -C workspace; read/edit skip human approval, outside access is rejected')
