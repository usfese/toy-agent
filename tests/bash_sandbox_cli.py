import http.server
import json
import os
import shlex
import subprocess
import sys
import tempfile
import threading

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
            assert state['events'] == ['assistant'], state
            call = json.loads(messages[1]['content'])['tool_call']
            assert call['name'] == 'bash' and call['arguments'] == {'command': state['command']}, call
            state['events'].append('reviewer')
            decision = state['decision']
            review = {'decision': decision}
            if decision == 'rejected':
                review['reason'] = 'reviewer denied this command'
            message = {'role': 'assistant', 'content': json.dumps(review)}
            reason = 'stop'
        elif not state['events']:
            state['events'].append('assistant')
            message = {'role': 'assistant', 'content': '', 'tool_calls': [{
                'id': 'bash-call', 'type': 'function',
                'function': {'name': 'bash', 'arguments': json.dumps({'command': state['command']})},
            }]}
            reason = 'tool_calls'
        else:
            assert state['events'] == ['assistant', 'reviewer'], state
            assert messages[-1]['role'] == 'tool' and messages[-1]['tool_call_id'] == 'bash-call'
            state['result'] = messages[-1]['content']
            state['events'].append('assistant_after_tool')
            message = {'role': 'assistant', 'content': 'done'}
            reason = 'stop'
        response = json.dumps({'choices': [{'message': message, 'finish_reason': reason}]}).encode()
        self.send_response(200)
        self.send_header('Content-Length', str(len(response)))
        self.end_headers()
        self.wfile.write(response)


# Deny Landlock ruleset creation in the CLI and its children, without changing
# the parent test process. This exercises the real sandbox-unavailable path.
disable_landlock = r'''
import ctypes, errno, os, sys
class Filter(ctypes.Structure):
    _fields_ = [('code', ctypes.c_ushort), ('jt', ctypes.c_ubyte),
                ('jf', ctypes.c_ubyte), ('k', ctypes.c_uint)]
class Program(ctypes.Structure):
    _fields_ = [('len', ctypes.c_ushort), ('filter', ctypes.POINTER(Filter))]
filters = (Filter * 4)(Filter(0x20, 0, 0, 0), Filter(0x15, 0, 1, 444),
                       Filter(0x06, 0, 0, 0x00050000 | errno.ENOSYS),
                       Filter(0x06, 0, 0, 0x7fff0000))
program = Program(len(filters), filters)
libc = ctypes.CDLL(None, use_errno=True)
if libc.prctl(38, 1, 0, 0, 0) or libc.prctl(22, 2, ctypes.byref(program)):
    raise OSError(ctypes.get_errno(), 'failed to install seccomp filter')
os.execv(sys.argv[1], sys.argv[1:])
'''

server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Handler)
threading.Thread(target=server.serve_forever, daemon=True).start()
try:
    with tempfile.TemporaryDirectory() as root:
        workspace = os.path.join(root, 'workspace')
        sessions = os.path.join(root, 'sessions')
        os.mkdir(workspace)
        os.mkdir(sessions, 0o700)
        config = os.path.join(root, 'config.json')
        with open(config, 'w') as file:
            json.dump({'client': {'api_key': 'test'}}, file)
        env = {**os.environ, 'TOY_AGENT_CONFIG': config, 'TOY_AGENT_SESSIONS': sessions,
               'OPENAI_MODEL': 'test-model',
               'OPENAI_BASE_URL': f'http://127.0.0.1:{server.server_port}/v1'}

        def run(command, session, decision='allowed', unavailable=False):
            state.clear()
            state.update(command=command, decision=decision, events=[])
            args = [binary, '-C', workspace, 'chat', session, 'request']
            if unavailable:
                args = [sys.executable, '-c', disable_landlock, *args]
            result = subprocess.run(args, cwd=root, env=env, input='', text=True,
                                    capture_output=True, timeout=15)
            assert result.returncode == 0, (result.stdout, result.stderr, state)
            assert result.stdout.strip() == 'done', (result.stdout, result.stderr)
            assert state['events'] == ['assistant', 'reviewer', 'assistant_after_tool'], state
            assert 'Approval required' not in result.stdout + result.stderr
            return state['result']

        inside = os.path.join(workspace, 'inside')
        child_inside = os.path.join(workspace, 'child-inside')
        outside = os.path.join(root, 'outside')
        child_outside = os.path.join(root, 'child-outside')
        existing = os.path.join(root, 'existing')
        with open(existing, 'w') as file:
            file.write('unchanged')
        child = (f'printf child > {shlex.quote(child_inside)}; '
                 f'if printf bad > {shlex.quote(child_outside)}; then echo CHILD_ALLOWED; '
                 'else echo CHILD_DENIED; fi')
        command = (f'printf inside > {shlex.quote(inside)}; '
                   f'if printf bad > {shlex.quote(outside)}; then echo OUTSIDE_ALLOWED; '
                   f'else echo OUTSIDE_DENIED; fi; '
                   f'if printf bad > {shlex.quote(existing)}; then echo MODIFY_ALLOWED; '
                   f'else echo MODIFY_DENIED; fi; sh -c {shlex.quote(child)}')
        result = run(command, 'sandboxed')
        assert all(marker in result for marker in ('OUTSIDE_DENIED', 'MODIFY_DENIED', 'CHILD_DENIED')), result
        assert not any(marker in result for marker in ('OUTSIDE_ALLOWED', 'MODIFY_ALLOWED', 'CHILD_ALLOWED')), result
        with open(inside) as file:
            assert file.read() == 'inside'
        with open(child_inside) as file:
            assert file.read() == 'child'
        with open(existing) as file:
            assert file.read() == 'unchanged'
        assert not os.path.exists(outside) and not os.path.exists(child_outside)

        denied = os.path.join(workspace, 'reviewer-denied')
        result = run(f'printf bad > {shlex.quote(denied)}', 'reviewer-denied', decision='rejected')
        assert 'reviewer denied this command' in result, result
        assert not os.path.exists(denied), 'AI reviewer was bypassed'

        fallback = os.path.join(workspace, 'unavailable')
        result = run(f'printf bad > {shlex.quote(fallback)}', 'unavailable', unavailable=True)
        assert 'rejected' in result.lower(), result
        assert not os.path.exists(fallback), 'command ran without a sandbox or human approval'
finally:
    server.shutdown()
    server.server_close()
print('PASS: reviewed Landlock execution, descendants, outside writes, and unavailable sandbox rejection')
