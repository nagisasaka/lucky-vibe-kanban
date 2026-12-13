#!/usr/bin/env python3
"""Offline provider only; the browser, API, DB and host use real source code."""
import json
import os
from pathlib import Path
import sys
import time
import uuid

if '--version' in sys.argv:
    print('codex-cli 0.163.0 (REVIEW fixture)')
    raise SystemExit(0)
root = Path(__file__).resolve().parents[2]
start = json.loads((root / 'crates/executors/fixtures/codex-app-server-0.163.0.json').read_text())['start']
thread = start['thread']['id']
turn = str(uuid.uuid4())
trace_dir = Path(os.environ['LVK_REVIEW_FIXTURE_TRACE'])
trace = (trace_dir / f'{os.getpid()}.jsonl').open('a', buffering=1)
review = False
goal = None


def send(value):
    print(json.dumps(value), flush=True)


def notify(method, params):
    send({'method': method, 'params': {'threadId': thread, **params}})


def complete_turn(text):
    notify('item/completed', {'turnId': turn, 'item': {
        'type': 'agentMessage', 'id': f'final-{turn}', 'phase': 'final_answer', 'text': text}})
    notify('turn/completed', {'turn': {'id': turn, 'items': [], 'status': 'completed', 'error': None}})


def complete_plan():
    notify('item/completed', {'turnId': turn, 'item': {
        'type': 'plan', 'id': f'plan-{turn}', 'text': 'Fixture plan after the answer.'}})
    notify('turn/completed', {'turn': {'id': turn, 'items': [], 'status': 'completed', 'error': None}})


for line in sys.stdin:
    value = json.loads(line)
    method = value.get('method')
    if not method and value.get('id') == 'plan-question':
        assert value['result']['answers']['scope']['answers'] == ['Review history']
        complete_plan()
        continue
    if not method and value.get('id') == 'overlap-question':
        assert value['result']['answers']['scope']['answers'] == ['Use the board']
        continue
    if not method and value.get('id') == 'overlap-approval':
        assert value['result']['decision'] == 'accept'
        complete_turn('Fixture approval completed.')
        continue
    if not method or 'id' not in value:
        continue
    params = value.get('params', {})
    review_requested = 'Review and investigate the requested scope, report your findings, and stop.' in params.get('developerInstructions', '')
    input_text = next((item['text'] for item in params.get('input', []) if item['type'] == 'text'), '')
    # Never record inherited credentials, full prompts or developer context.
    trace.write(json.dumps({'method': method, 'review': review_requested,
                            'lvk_bound': bool((params.get('config') or {}).get('mcp_servers.lvk.command')),
                            'goal_status': params.get('status') if method == 'thread/goal/set' else None,
                            'approval': params.get('approvalPolicy'), 'sandbox': params.get('sandbox'),
                            'collaboration_mode': params.get('collaborationMode', {}).get('mode')}) + '\n')
    if method == 'initialize':
        result = {'userAgent': 'codex/0.163.0', 'codexHome': '/tmp/review-fixture', 'platformFamily': 'unix', 'platformOs': 'linux'}
    elif method == 'config/read':
        result = {'config': {}, 'origins': {}, 'layers': []}
    elif method == 'account/read':
        result = {'account': None, 'requiresOpenaiAuth': False}
    elif method == 'skills/extraRoots/set':
        result = {}
    elif method in ('model/list', 'skills/list'):
        result = {'data': [], 'nextCursor': None}
    elif method == 'account/rateLimits/read':
        result = {'rateLimits': {'primary': None, 'secondary': None, 'credits': None, 'planType': None}, 'rateLimitsByLimitId': {}}
    elif method in ('thread/start', 'thread/resume'):
        thread = str(uuid.uuid4()) if method == 'thread/start' else params['threadId']
        start['thread']['id'] = thread
        review = review_requested
        result = start
        goal_path = trace_dir.parent / f'{uuid.UUID(thread)}.goal.json'
        goal = json.loads(goal_path.read_text()) if goal_path.exists() else None
    elif method == 'thread/inject_items':
        result = {}
    elif method == 'thread/read':
        result = {'thread': start['thread']}
    elif method == 'thread/settings/update':
        result = start
    elif method == 'turn/start':
        turn = str(uuid.uuid4())
        result = {'turn': {'id': turn, 'items': [], 'status': 'inProgress', 'error': None}}
    elif method == 'thread/goal/get':
        goal_path = trace_dir.parent / f'{uuid.UUID(params["threadId"])}.goal.json'
        goal = json.loads(goal_path.read_text()) if goal_path.exists() else None
        result = {'goal': goal}
    elif method == 'thread/goal/set':
        thread = params['threadId']
        activating = params.get('status') == 'active' and (not goal or goal['status'] != 'active')
        starting_goal = goal is None or params.get('objective') is not None
        if starting_goal:
            objective = params['objective']
            assert len(objective) <= 4_000
            goal = {'threadId': thread, 'objective': objective,
                    'tokenBudget': params.get('tokenBudget'), 'tokensUsed': 0, 'timeUsedSeconds': 0,
                    'createdAt': 1, 'updatedAt': 2}
        goal['status'] = params['status']
        goal_path.write_text(json.dumps(goal))
        result = {'goal': goal}
    elif method == 'turn/steer':
        assert params['threadId'] == thread and params['expectedTurnId'] == turn
        if input_text == 'STEERING_REJECTED':
            send({'id': value['id'], 'error': {'code': -32602, 'message': 'Fixture rejected steering'}})
            continue
        result = {'turnId': turn}
    else:
        raise RuntimeError(f'Unsupported REVIEW fixture method: {method}')
    send({'id': value['id'], 'result': result})
    if method == 'thread/start':
        notify('thread/started', {'thread': start['thread']})
    if method == 'turn/start':
        notify('turn/started', {'turn': result['turn']})
        if goal is not None:
            notify('thread/goal/updated', {'goal': goal})
        if params.get('collaborationMode', {}).get('mode') == 'plan':
            if input_text == 'Ask a question during PLAN':
                send({'id': 'plan-question', 'method': 'item/tool/requestUserInput', 'params': {
                    'threadId': thread, 'turnId': turn, 'itemId': 'scope-item', 'isBlocking': True,
                    'questions': [{'id': 'scope', 'header': 'Scope', 'question': 'Which evidence should the plan use?',
                                   'options': [{'label': 'Review history', 'description': 'Use the saved conversation.'}]}],
                }})
            else:
                complete_plan()
            continue
        if input_text == 'Ask a nonblocking question and wait':
            notify('item/completed', {'turnId': turn, 'item': {
                'type': 'agentMessage', 'id': f'question-{turn}', 'phase': 'commentary',
                'text': 'The run can continue.', 'delivery': 'async',
                'questions': [{'title': 'Which port should we use?', 'options': ['8443', '9443']},
                              {'title': 'Which port should we use?', 'options': ['8443', '9443']}],
            }})
            notify('item/completed', {'turnId': turn, 'item': {
                'type': 'agentMessage', 'id': f'other-question-{turn}', 'phase': 'commentary',
                'text': 'There is another question.', 'delivery': 'async',
                'questions': [{'title': 'Which port should we use?', 'options': ['8443', '9443']}],
            }})
            continue
        if input_text == 'Ask while approval is pending':
            send({'id': 'overlap-question', 'method': 'item/tool/requestUserInput', 'params': {
                'threadId': thread, 'turnId': turn, 'itemId': 'overlap-question-item', 'isBlocking': False,
                'questions': [{'id': 'scope', 'header': 'Scope', 'question': 'Which route should we inspect?',
                               'options': [{'label': 'Use the board', 'description': 'Inspect the board route.'}]}],
            }})
            command = 'echo isolated-approval-fixture'
            notify('item/started', {'turnId': turn, 'item': {
                'type': 'commandExecution', 'id': 'overlap-command-item', 'command': command,
                'cwd': '/tmp', 'processId': None, 'status': 'inProgress', 'commandActions': [],
                'aggregatedOutput': None, 'exitCode': None, 'durationMs': None,
            }})
            send({'id': 'overlap-approval', 'method': 'item/commandExecution/requestApproval', 'params': {
                'threadId': thread, 'turnId': turn, 'itemId': 'overlap-command-item', 'startedAtMs': int(time.time() * 1000),
                'reason': 'Isolated approval fixture', 'command': command, 'cwd': '/tmp', 'commandActions': [],
            }})
            continue
        if not input_text.startswith('Hold CODE for steering'):
            text = 'REVIEW fixture findings: report and stop.' if review else 'CODE fixture complete.'
            complete_turn(text)
    if method == 'thread/goal/set':
        notify('thread/goal/updated', {'goal': goal})
        if starting_goal or activating:
            turn = str(uuid.uuid4())
            notify('turn/started', {'turn': {'id': turn, 'items': [], 'status': 'inProgress', 'error': None}})
    if method == 'turn/steer':
        if input_text.startswith('Question: Which port should we use?'):
            notify('item/completed', {'turnId': turn, 'item': {
                'type': 'userMessage', 'id': f'answered-question-{turn}',
                'content': [{'type': 'text', 'text': input_text, 'text_elements': []}],
            }})
            continue
        if goal is not None and goal['status'] == 'active':
            goal['status'] = 'complete'
            goal_path.write_text(json.dumps(goal))
            notify('thread/goal/updated', {'goal': goal})
        complete_turn(f'Fixture steered: {input_text}')
