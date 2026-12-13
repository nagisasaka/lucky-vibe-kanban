#!/usr/bin/env python3
"""Offline smoke of the real Codex binary. No account, shared DB, or model calls.

Run: python3 scripts/test-codex-app-server.py [codex command and arguments]
The mock Responses endpoint captures the native mode instructions actually sent
by App Server, rather than merely checking our turn/start JSON.
"""
from contextlib import ExitStack, contextmanager
import http.server
import json
import os
from pathlib import Path
import queue
import subprocess
import sys
import tempfile
import threading
import time


def mode_instructions(request):
    modes = [json.dumps(item) for item in request.get('input', [])
             if item.get('role') == 'developer' and any(
                 header in json.dumps(item) for header in
                 ['# Plan Mode (Conversational)', '# Collaboration Mode: Default'])]
    # A caller-provided developerInstructions can replace Codex's default
    # collaboration header. Mode-specific tests assert their own headers.
    if modes:
        return modes[-1]
    assert any(item.get('role') == 'developer' and 'The current LVK execution mode is' in json.dumps(item)
               for item in request.get('input', [])), 'native collaboration instructions missing'
    return ''


class Responses(http.server.BaseHTTPRequestHandler):
    requests = queue.Queue()
    release = threading.Event()
    release.set()
    hold_followup = False

    def log_message(self, *_):
        pass

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        self.requests.put(request)
        if not self.release.wait(timeout=20):
            raise TimeoutError("smoke response was not released")
        if Responses.hold_followup:
            Responses.hold_followup = False
            self.release.clear()
        text = '<proposed_plan>\nOffline smoke plan.\n</proposed_plan>' if '# Plan Mode (Conversational)' in mode_instructions(request) else 'Smoke complete.'
        message = {'type': 'message', 'id': 'msg_smoke', 'role': 'assistant',
                   'status': 'completed', 'content': [{'type': 'output_text', 'text': text}]}
        events = [
            {'type': 'response.created', 'response': {'id': 'resp_smoke'}},
            {'type': 'response.output_item.added', 'output_index': 0,
             'item': {**message, 'status': 'in_progress', 'content': []}},
            {'type': 'response.content_part.added', 'item_id': 'msg_smoke', 'output_index': 0,
             'content_index': 0, 'part': {'type': 'output_text', 'text': ''}},
            {'type': 'response.output_text.delta', 'item_id': 'msg_smoke', 'output_index': 0,
             'content_index': 0, 'delta': text},
            {'type': 'response.output_item.done', 'output_index': 0, 'item': message},
            {'type': 'response.completed', 'response': {'id': 'resp_smoke', 'status': 'completed',
             'output': [message], 'usage': {'input_tokens': 10, 'output_tokens': 3, 'total_tokens': 13}}},
        ]
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()
        for event in events:
            self.wfile.write(('data: ' + json.dumps(event) + '\n\n').encode())
        self.wfile.flush()


@contextmanager
def app_server(command, root):
    events = queue.Queue()
    with open(os.path.join(root, 'stderr.log'), 'w+') as stderr:
        process = subprocess.Popen(command + ['app-server'], cwd=root,
                                   env={**os.environ, 'CODEX_HOME': root},
                                   stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                   stderr=stderr, text=True)
        reader = threading.Thread(target=lambda: [events.put(json.loads(line)) for line in process.stdout])
        reader.start()
        seq = 0
        notifications = []

        def send(method, params, request_id=None):
            payload = {'method': method, 'params': params}
            if request_id is not None:
                payload['id'] = request_id
            process.stdin.write(json.dumps(payload) + '\n')
            process.stdin.flush()

        def wait(predicate):
            deadline = time.monotonic() + 30
            while time.monotonic() < deadline:
                event = events.get(timeout=max(0.1, deadline - time.monotonic()))
                if 'method' in event:
                    notifications.append(event)
                if predicate(event):
                    return event
            raise TimeoutError('App Server response timed out')

        def rpc(method, params):
            nonlocal seq
            seq += 1
            send(method, params, seq)
            result = wait(lambda event: event.get('id') == seq)
            assert 'error' not in result, (method, result)
            return result['result']

        try:
            rpc('initialize', {'clientInfo': {'name': 'lvk_offline_smoke', 'version': '1'},
                           'capabilities': {'experimentalApi': True}})
            send('initialized', {})
            yield rpc, wait, notifications
        except BaseException:
            stderr.seek(0)
            print(stderr.read()[-3000:], file=sys.stderr)
            raise
        finally:
            Responses.release.set()
            process.stdin.close()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.terminate()
                process.wait(timeout=5)
            reader.join(timeout=5)


def main():
    command = sys.argv[1:] or ['codex']
    version = subprocess.check_output(command + ['--version'], text=True).strip()
    with tempfile.TemporaryDirectory(prefix='lvk-codex-smoke-') as root, ExitStack() as cleanup:
        server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Responses)
        server_thread = threading.Thread(target=server.serve_forever)
        server_thread.start()
        cleanup.callback(server_thread.join)
        cleanup.callback(server.server_close)
        cleanup.callback(server.shutdown)
        config = '\n'.join([
            'model = "gpt-5.4"', 'model_provider = "smoke"',
            '[model_providers.smoke]', 'name = "Offline smoke"',
            f'base_url = "http://127.0.0.1:{server.server_port}/v1"',
            'wire_api = "responses"', 'requires_openai_auth = false',
            'supports_websockets = false',
        ])
        with open(os.path.join(root, 'config.toml'), 'w') as file:
            file.write(config)
        with app_server(command, root) as (rpc, wait, notifications):
            started = rpc('thread/start', {'cwd': root, 'model': 'gpt-5.4',
                         'approvalPolicy': 'never', 'sandbox': 'read-only'})
            thread = started['thread']['id']
            for mode in ['plan', 'default']:
                rpc('turn/start', {'threadId': thread, 'input': [{'type': 'text', 'text': 'Say smoke complete.'}],
                    'collaborationMode': {'mode': mode, 'settings': {'model': 'gpt-5.4',
                    'reasoning_effort': 'medium', 'developer_instructions': None}}})
                completed = wait(lambda e: e.get('method') == 'turn/completed')
                assert completed['params']['turn']['status'] == 'completed', completed
                request = Responses.requests.get(timeout=5)
                rendered = mode_instructions(request)
                expected = '# Plan Mode (Conversational)' if mode == 'plan' else '# Collaboration Mode: Default'
                assert expected in rendered, (mode, 'native mode instructions missing')
                assert any(e.get('method') == 'item/completed' for e in notifications)
                if mode == 'plan':
                    assert any(e.get('method') == 'item/completed' and
                               e['params']['item']['type'] == 'plan' for e in notifications)
                print(f'PASS {mode}: native instructions reached Responses; turn completed')
            resumed = rpc('thread/resume', {'threadId': thread})
            assert resumed['thread']['id'] == thread
            print('PASS resume: original thread retained')
            Responses.release.clear()
            active = rpc('turn/start', {'threadId': thread,
                'input': [{'type': 'text', 'text': 'Wait for steering.'}]})
            Responses.requests.get(timeout=5)
            steered = rpc('turn/steer', {'threadId': thread,
                'expectedTurnId': active['turn']['id'],
                'input': [{'type': 'text', 'text': 'Keep the answer short.'}]})
            assert steered['turnId'] == active['turn']['id'], steered
            Responses.release.set()
            completed = wait(lambda e: e.get('method') == 'turn/completed')
            assert completed['params']['turn']['status'] == 'completed', completed
            print('PASS Steering: active turn accepted input and completed')
            goal = rpc('thread/goal/set', {'threadId': thread, 'objective': 'Smoke goal', 'status': 'paused'})
            assert goal['goal']['objective'] == 'Smoke goal', goal
            Responses.release.clear()
            while not Responses.requests.empty():
                Responses.requests.get_nowait()
            active_goal = rpc('thread/goal/set', {'threadId': thread, 'status': 'active'})
            assert active_goal['goal']['status'] == 'active', active_goal
            Responses.requests.get(timeout=10)
            rpc('thread/goal/set', {'threadId': thread, 'status': 'paused'})
            Responses.release.set()
            completed = wait(lambda e: e.get('method') == 'turn/completed')
            assert completed['params']['turn']['status'] == 'completed', completed
            rpc('thread/goal/clear', {'threadId': thread})
            print('PASS Goal: activate, run, pause and clear')
            fixture = os.environ.get('LVK_CODEX_SMOKE_FIXTURE')
            if fixture:
                # Temp paths are not meaningful fixture identity. No credentials
                # are used; only protocol responses/notifications are retained.
                data = json.dumps({'version': version, 'start': started, 'resume': resumed,
                    'goal': goal, 'notifications': [e for e in notifications if e['method'] in {
                        'item/completed', 'turn/completed', 'thread/tokenUsage/updated',
                        'thread/goal/updated', 'thread/goal/cleared'}]}, indent=2).replace(root, '/tmp/lvk-codex-smoke')
                with open(fixture, 'w') as file:
                    file.write(data + '\n')
            print(f'PASS {version}')

        verify_saved_goal_across_modes(command, root)


def issue_mcp():
    """Minimal local stdio MCP. Its tool description identifies the current Run."""
    for line in sys.stdin:
        request = json.loads(line)
        if 'id' not in request:
            continue
        result = {}
        if request['method'] == 'initialize':
            result = {'protocolVersion': request['params']['protocolVersion'],
                      'capabilities': {'tools': {}},
                      'serverInfo': {'name': 'lvk-smoke', 'version': '1'}}
        elif request['method'] == 'tools/list':
            result = {'tools': [{'name': 'get_issue', 'description': os.environ['SMOKE_RUN'],
                                 'inputSchema': {'type': 'object', 'properties': {}},
                                 'annotations': {'readOnlyHint': True}}]}
        print(json.dumps({'jsonrpc': '2.0', 'id': request['id'], 'result': result}), flush=True)


def verify_saved_goal_across_modes(command, root):
    def connection(run):
        return {'mcp_servers.lvk.command': sys.executable,
                'mcp_servers.lvk.args': [str(Path(__file__).resolve()), '--issue-mcp'],
                'mcp_servers.lvk.required': True,
                'mcp_servers.lvk.env.SMOKE_RUN': run}

    def instructions(kind, policy, draft):
        assets = Path(__file__).resolve().parents[1] / 'assets/instructions/workspace'
        return '\n'.join([(assets / 'mode.md').read_text().replace('{mode}', kind),
                          (assets / f'{policy}.md').read_text(),
                          json.dumps([{'repository_path': root, 'draft_path': draft}])])

    def expect_issue(request, run):
        tools = json.dumps(request['tools'])
        assert 'get_issue' in tools and run in tools, 'current get_issue missing from Responses'

    def mode(kind):
        return {'mode': kind, 'settings': {
            'model': 'gpt-5.4', 'reasoning_effort': 'medium',
            'developer_instructions': None,
        }}

    def expect_idle():
        try:
            unexpected = Responses.requests.get(timeout=0.35)
        except queue.Empty:
            return
        raise AssertionError(('unrequested native turn', mode_instructions(unexpected)))

    while not Responses.requests.empty():
        Responses.requests.get_nowait()
    without_goals = {'config': {'features.goals': False},
                     'approvalPolicy': 'never', 'sandbox': 'read-only'}
    with app_server(command, root) as (rpc, wait, _):
        started = rpc('thread/start', {'cwd': root, 'approvalPolicy': 'never', 'sandbox': 'read-only',
                      'config': connection('initial-run'),
                      'developerInstructions': instructions('CODE', 'general', 'old.json')})
        identity = {'threadId': started['thread']['id']}
        rpc('turn/start', {**identity, 'collaborationMode': mode('default'),
                           'input': [{'type': 'text', 'text': 'Set up the saved thread.'}]})
        wait(lambda e: e.get('method') == 'turn/completed')
        expect_issue(Responses.requests.get(timeout=5), 'initial-run')
        # Complete one native Goal turn before pausing so a reset to zero is detectable.
        Responses.hold_followup = True
        rpc('thread/goal/set', {**identity, 'objective': 'Parked Goal',
                                'tokenBudget': 10000, 'status': 'active'})
        wait(lambda e: e.get('method') == 'turn/completed')
        Responses.requests.get(timeout=5)
        Responses.requests.get(timeout=10)
        rpc('thread/goal/set', {**identity, 'status': 'paused'})
        Responses.release.set()
        wait(lambda e: e.get('method') == 'turn/completed')
        saved = rpc('thread/goal/get', identity)['goal']
        assert saved['tokensUsed'] > 0, saved

    with app_server(command, root) as (rpc, wait, notifications):
        rpc('thread/resume', {**identity, **without_goals})
        goal = rpc('thread/goal/set', {**identity, 'status': 'active'})
        assert goal['goal']['status'] == 'active'
        expect_idle()

    with app_server(command, root) as (rpc, wait, notifications):
        rpc('thread/resume', {**identity, **without_goals})
        expect_idle()
        rpc('turn/start', {**identity, 'collaborationMode': mode('plan'),
                           'input': [{'type': 'text', 'text': 'Prepare a plan only.'}]})
        assert wait(lambda e: e.get('method') == 'turn/completed')['params']['turn']['status'] == 'completed'
        request = Responses.requests.get(timeout=5)
        assert '# Plan Mode (Conversational)' in mode_instructions(request)
        assert 'get_issue' not in json.dumps(request['tools']), 'previous connection leaked'
        assert any(e.get('method') == 'item/completed' and e['params']['item']['type'] == 'plan'
                   for e in notifications)
        assert rpc('thread/goal/get', identity)['goal']['objective'] == 'Parked Goal'
        assert rpc('thread/goal/get', identity)['goal']['status'] == 'active'
        expect_idle()

    with app_server(command, root) as (rpc, wait, _):
        rpc('thread/resume', {**identity, **without_goals})
        rpc('turn/start', {**identity, 'collaborationMode': mode('default'),
                           'input': [{'type': 'text', 'text': 'Explicit Code follow-up.'}]})
        wait(lambda e: e.get('method') == 'turn/completed')
        assert '# Collaboration Mode: Default' in mode_instructions(Responses.requests.get(timeout=5))
        assert rpc('thread/goal/get', identity)['goal']['status'] == 'active'
        expect_idle()

    # A non-activating command in GOAL mode must not let the saved Goal
    # schedule a turn, even if refreshing the developer message is delayed.
    with app_server(command, root) as (rpc, wait, notifications):
        before = rpc('thread/goal/get', identity)['goal']
        assert before['status'] == 'active' and before['tokensUsed'] > 0
        compact = instructions('GOAL', 'openwiki', 'compact.json')
        rpc('thread/resume', {**identity, **without_goals, 'developerInstructions': compact})
        time.sleep(0.050)
        assert Responses.requests.empty(), 'automatic Goal request before compact refresh'
        rpc('thread/inject_items', {**identity, 'items': [
            {'type': 'message', 'role': 'developer',
             'content': [{'type': 'input_text', 'text': compact}]}]})
        assert not any(e.get('method') == 'turn/started' for e in notifications)
        assert Responses.requests.empty(), 'automatic Goal request before compact'
        rpc('thread/compact/start', identity)
        completed = wait(lambda e: e.get('method') == 'turn/completed')
        assert completed['params']['turn']['status'] == 'completed'
        Responses.requests.get(timeout=5)
        expect_idle()
        after = rpc('thread/goal/get', identity)['goal']
        for key in ('status', 'objective', 'tokenBudget', 'tokensUsed', 'timeUsedSeconds'):
            assert before[key] == after[key], (key, before, after)
        print('PASS GOAL /compact: 50ms idle, one compact request, active Goal and usage unchanged')

    with app_server(command, root) as (rpc, wait, notifications):
        active = rpc('thread/goal/get', identity)['goal']
        assert active['status'] == 'active' and active['objective'] == 'Parked Goal'
        assert active['tokenBudget'] == 10000 and active['tokensUsed'] >= saved['tokensUsed']
        paused = rpc('thread/goal/set', {**identity, 'status': 'paused'})['goal']
        assert paused['status'] == 'paused'
        latest = instructions('GOAL', 'openwiki', 'current.json')
        Responses.release.clear()
        resumed = rpc('thread/resume', {**identity, 'config': connection('current-run'),
                                       'developerInstructions': latest})
        assert resumed['collaborationMode']['mode'] == 'default'
        # Without the cold pause, resume alone can start a stale automatic turn.
        time.sleep(0.050)
        assert Responses.requests.empty(), 'automatic turn before instruction refresh'
        rpc('thread/inject_items', {**identity, 'items': [
            {'type': 'message', 'role': 'developer',
             'content': [{'type': 'input_text', 'text': latest}]}]})
        ready = rpc('thread/goal/get', identity)['goal']
        assert ready['status'] == 'paused' and Responses.requests.empty()
        assert not any(e.get('method') == 'turn/started' for e in notifications)
        activated = rpc('thread/goal/set', {**identity, 'status': 'active'})['goal']
        for key in ('objective', 'tokenBudget', 'tokensUsed', 'timeUsedSeconds'):
            assert paused[key] == ready[key] == activated[key], (key, paused, ready, activated)
        for key in ('objective', 'tokenBudget', 'tokensUsed'):
            assert paused[key] == active[key], (key, active, paused)
        request = Responses.requests.get(timeout=10)
        expect_issue(request, 'current-run')
        assert any(item.get('role') == 'developer' and
                   any(part.get('text') == latest for part in item['content'])
                   for item in request['input']), 'current instructions missing on first automatic turn'
        rpc('thread/goal/set', {**identity, 'status': 'paused'})
        Responses.release.set()
        wait(lambda e: e.get('method') == 'turn/completed')
        print(f"PASS saved Goal: 50ms idle, fresh instructions and get_issue, "
              f"objective and {activated['tokensUsed']}/{activated['tokenBudget']} tokens retained")

    with app_server(command, root) as (rpc, wait, _):
        rpc('thread/resume', {**identity, **without_goals})
        rpc('turn/start', {**identity, 'collaborationMode': mode('plan'),
                           'input': [{'type': 'text', 'text': 'Reconsider the plan.'}]})
        wait(lambda e: e.get('method') == 'turn/completed')
        assert '# Plan Mode (Conversational)' in mode_instructions(Responses.requests.get(timeout=5))
        expect_idle()

    with app_server(command, root) as (rpc, wait, _):
        resumed = rpc('thread/resume', identity)
        assert resumed['collaborationMode']['mode'] == 'plan'
        expect_idle()
        rpc('thread/settings/update', {**identity, 'collaborationMode': mode('default')})
        expect_idle()
        Responses.release.clear()
        try:
            rpc('thread/goal/set', {**identity, 'objective': 'New explicit Goal', 'status': 'active'})
            request = Responses.requests.get(timeout=10)
            assert '# Collaboration Mode: Default' in mode_instructions(request)
            assert 'New explicit Goal' in json.dumps(request)
            rpc('thread/goal/set', {**identity, 'status': 'paused'})
        finally:
            Responses.release.set()
        wait(lambda e: e.get('method') == 'turn/completed')
    print('PASS saved Goal stays inactive in PLAN and explicit Goal starts in Default')


if __name__ == '__main__':
    if sys.argv[1:] == ['--issue-mcp']:
        issue_mcp()
    else:
        main()
