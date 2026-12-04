#!/usr/bin/env python3
"""Start pi in a visible tab using the caller's local Herdr core.

The session is fresh by default; HANDOFF_FORK=1 forks PI_SESSION_FILE.
"""

import json
import os
import re
import socket
import subprocess
import sys
import time
import uuid

STARTUP_TIMEOUT = 60

# Herdr's terminal name rule; an id is `t`, a nonzero digit, then digits and
# consonants other than l (`t7`, `t6w`).
NAME_RULE = ('1-32 characters of a-z 0-9 - _ ., starting with a letter or'
             ' digit, and not shaped like a terminal id such as t7 or t6w')
NAME_PATTERN = re.compile(r'[a-z0-9][a-z0-9._-]{0,31}')
ID_PATTERN = re.compile(r't[1-9][0-9bcdfghjkmnpqrstvwxyz]*')


# Set once `hc run` has created the terminal: a failure after that point
# leaves a live agent to inspect, not a launch to retry.
terminal = None


def fail(message):
    if terminal:
        print('handoff.py: %s; terminal %s exists: inspect it, do not launch'
              ' a duplicate' % (message, terminal), file=sys.stderr, flush=True)
        sys.exit(4)
    print('handoff.py: ' + message, file=sys.stderr, flush=True)
    sys.exit(2)


def require_env(variable):
    value = os.environ.get(variable)
    if not value:
        fail('%s is not set' % variable)
    return value


def find_space(layout, space_id):
    for space in layout['value']['spaces']:
        if space['id'] == space_id:
            return space
    fail('Space %s is not in the herdr-app layout' % space_id)


def verify_startup(terminal):
    """Poll until the agent has started its first turn, then show its screen.

    Never waits for the turn to end: a working agent is the success case.
    """
    deadline = time.monotonic() + STARTUP_TIMEOUT
    while True:
        info = json.loads(subprocess.check_output(
            ['hc', 'get', terminal, '--json']))
        state = (info.get('status') or {}).get('state')
        started = (info.get('turn') or 0) > 0 or state in ('working', 'done',
                                                       'blocked')
        if info['state'] != 'live' or started or state == 'error':
            break
        if time.monotonic() > deadline:
            break
        time.sleep(1)
    print(subprocess.check_output(
        ['hc', 'read', terminal, '--lines', '40'], text=True), flush=True)
    summary = 'terminal=%s state=%s status=%s turn=%s' % (
        terminal, info['state'], state, info.get('turn'))
    if info['state'] == 'live' and started:
        print('Startup confirmed:', summary, flush=True)
        return 0
    print('Startup NOT confirmed:', summary, '- inspect it; do not launch'
          ' a duplicate', flush=True)
    return 3


if len(sys.argv) == 3 and sys.argv[1] == '--verify':
    sys.exit(verify_startup(sys.argv[2]))

name = require_env('HANDOFF_NAME')
if not NAME_PATTERN.fullmatch(name) or ID_PATTERN.fullmatch(name):
    fail('HANDOFF_NAME %r is not a valid Herdr name: use %s. Nothing was'
         ' launched.' % (name, NAME_RULE))
directory = require_env('HANDOFF_DIR')
if not os.path.isabs(directory) or not os.path.isdir(directory):
    fail('HANDOFF_DIR %r is not an absolute path to a directory' % directory)
task = require_env('HANDOFF_TASK')
model = require_env('HANDOFF_MODEL')
fork = os.environ.get('HANDOFF_FORK', '')
if fork not in ('', '1'):
    fail('HANDOFF_FORK must be 1 or unset, not %r' % fork)
pi_command = ['pi']
if fork:
    session = os.environ.get('PI_SESSION_FILE')
    if not session or not os.path.isfile(session):
        fail('Missing session context for a fork: PI_SESSION_FILE is %s;'
             ' do not launch a fresh session instead'
             % ('%r, not a file' % session if session else 'not set'))
    pi_command += ['--fork', session]
terminal_socket = require_env('HC_TERMINAL_SOCKET')
caller_id = require_env('HC_TERMINAL_ID')

sock = socket.socket(socket.AF_UNIX)
sock.settimeout(15)
try:
    sock.connect(terminal_socket)
except OSError as error:
    fail('Cannot connect to HC_TERMINAL_SOCKET %r: %s' % (terminal_socket, error))
stream = sock.makefile('rwb')
sequence = 0


def rpc(method, params):
    global sequence
    sequence += 1
    request = dict(jsonrpc='2.0', id=sequence, method=method, params=params)
    stream.write((json.dumps(request) + '\n').encode())
    stream.flush()
    while True:
        line = stream.readline()
        if not line:
            raise RuntimeError('Core disconnected; inspect state before retrying')
        reply = json.loads(line)
        if reply.get('id') == sequence:
            if 'error' in reply:
                raise RuntimeError(reply['error'])
            return reply['result']


caller = json.loads(subprocess.check_output(
    ['hc', 'get', caller_id, '--json']))
labels = caller.get('labels') or {}
space_id = labels.get('herdr.space')
caller_tab = labels.get('herdr.tab')
if not space_id or not caller_tab:
    fail('Caller terminal %s has no herdr.space/herdr.tab labels' % caller_id)
space = find_space(rpc('doc.get', {'name': 'herdr-app'}), space_id)
if not any(t['id'] == caller_tab for t in space['tabs']):
    fail('Caller tab %s is not in space %s of the herdr-app layout'
         % (caller_tab, space_id))

tab_id = 'tb' + uuid.uuid4().hex
pane_id = 'p' + uuid.uuid4().hex
created = json.loads(subprocess.check_output([
    'hc', 'run', '--bg', '--no-parent', '--keep', '--name', name,
    '--cwd', directory,
    '--label', 'herdr.space=' + space_id,
    '--label', 'herdr.tab=' + tab_id,
    '--', *pi_command, '--model', model, '--name', name, task,
], text=True))
terminal = created['address']
print(json.dumps(dict(terminal=terminal, tab=tab_id, space=space_id)), flush=True)
new_tab = dict(id=tab_id, name=name, root=dict(
    id=tab_id, type='row', children=[dict(
        id=pane_id, type='block', content=dict(terminal=terminal))]))

# Retry only explicit version conflicts, always against a fresh document.
for attempt in range(5):
    layout = rpc('doc.get', {'name': 'herdr-app'})
    space = find_space(layout, space_id)
    if any(t['id'] == tab_id for t in space['tabs']):
        break
    space['tabs'].append(new_tab)
    try:
        rpc('doc.set', dict(name='herdr-app', value=layout['value'],
                            version=layout['version']))
        break
    except RuntimeError as error:
        if 'conflict' not in str(error) or attempt == 4:
            raise

space = find_space(rpc('doc.get', {'name': 'herdr-app'}), space_id)
if not any(t == new_tab for t in space['tabs']):
    fail('Tab %s is not in the layout as written; inspect doc.get and hc get'
         % tab_id)
print('Verified desktop tab:', name, terminal, flush=True)
sys.exit(verify_startup(terminal))
