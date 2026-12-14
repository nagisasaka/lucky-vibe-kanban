#!/usr/bin/env python3
"""Official control-wire fixture. Never accepts a user turn or writes settings."""
import json
import os
import sys
import time
args = sys.argv[1:]
with open(os.environ['LVK480_RECORD'], 'a') as log:
    log.write(json.dumps({'args': args, 'time': time.monotonic()}) + '\n')
mode = os.environ.get('LVK480_CASE', '')
if mode == 'catalog':
    assert 'ANTHROPIC_API_KEY' not in os.environ
if args[-2:] == ['--', '/']:
    init = {'type': 'system', 'subtype': 'init', 'agents': ['fixture-agent'],
            'slash_commands': ['fixture-command'], 'skills': ['fixture-skill']}
    # LVK may add its own plugin directory independently of the profile.
    if ('--plugin-dir', '/example') in zip(args, args[1:]):
        init['slash_commands'].append('example:profile-command')
        init['skills'].append('example:profile-skill')
    print(json.dumps(init), flush=True)
    sys.exit(0)
if args == ['--help']:
    if mode != 'no-effort':
        print('--effort')
    sys.exit(0)
model = args[args.index('--model') + 1] if '--model' in args else 'astra'
effort = args[args.index('--effort') + 1] if '--effort' in args else ('low' if model == 'beta' else 'medium')
if model == 'beta':
    time.sleep(float(os.environ.get('LVK480_BETA_DELAY', '0')))
for line in sys.stdin:
    req = json.loads(line)
    assert req['type'] == 'control_request'
    name = req['request']['subtype']
    assert name in ['initialize', 'get_settings'], name
    error = (name == 'initialize' and mode == 'models-fail') or (name == 'get_settings' and mode == 'settings-fail')
    if name == 'initialize':
        result = {'models': [{'value': m, 'resolvedModel': m, 'displayName': m.title(),
                              'supportsEffort': m != 'unsupported',
                              'supportedEffortLevels': [] if m == 'unsupported' else ['low', 'medium', 'high']}
                             for m in ['astra', 'beta', 'unsupported']]}
        if mode == 'catalog':
            result['models'].append({'value': 'claude-fable-5-2', 'supportsEffort': True,
                                     'supportedEffortLevels': ['high']})
            result['models'].append({'value': 'opus', 'resolvedModel': 'opus-current',
                                     'supportsEffort': True, 'supportedEffortLevels': ['high', 'future']})
    else:
        result = {'effective': {}, 'applied': {'model': model, 'effort': effort}}
        if mode == 'model-missing':
            result['applied'].pop('model')
        if mode == 'effort-missing':
            result['applied'].pop('effort')
    response = {'subtype': 'error' if error else 'success', 'request_id': req['request_id']}
    if error:
        response['error'] = 'fixture read failure'
    else:
        response['response'] = result
    print(json.dumps({'type': 'control_response', 'response': response}), flush=True)
