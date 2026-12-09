#!/usr/bin/env python3
"""Close the caller's own Herdr tab by ending and removing its hc terminal.

Refuses unless HC_TERMINAL_ID names a live terminal whose program is an
ancestor of this process. Then turns keep off and schedules `hc kill` and
`hc rm` in a detached process, so the agent's final reply still shows.
"""

import json
import os
import subprocess
import sys

# The agent writes its final reply after this script returns: a reply to a
# cached context starts within a few seconds, and one line takes about one
# more. Ten seconds leaves twice that, and the tab still goes promptly.
DELAY = 10


def fail(message):
    print('close-tab.py: %s. Nothing was closed.' % message, file=sys.stderr,
          flush=True)
    sys.exit(2)


def require_env(variable):
    value = os.environ.get(variable)
    if not value:
        fail('%s is not set: this is not running in an hc terminal' % variable)
    return value


def parent_pid(pid):
    if os.path.isdir('/proc/self'):
        try:
            with open('/proc/%d/stat' % pid) as stat:
                # The command name can hold spaces and parentheses.
                return int(stat.read().rsplit(')', 1)[1].split()[1])
        except (OSError, IndexError, ValueError):
            return None
    result = subprocess.run(['ps', '-o', 'ppid=', '-p', str(pid)],
                            capture_output=True, text=True)
    try:
        return int(result.stdout.strip())
    except ValueError:
        return None


def ancestors():
    pids = set()
    pid = os.getppid()
    while pid and pid > 1 and pid not in pids:
        pids.add(pid)
        pid = parent_pid(pid)
    return pids


require_env('HC_TERMINAL_SOCKET')
terminal = require_env('HC_TERMINAL_ID')

got = subprocess.run(['hc', 'get', terminal, '--json'], capture_output=True,
                     text=True)
if got.returncode != 0:
    fail('hc get %s failed: %s' % (terminal, got.stderr.strip()))
info = json.loads(got.stdout)
if info.get('state') != 'live':
    fail('terminal %s is %s, not live' % (terminal, info.get('state')))
program_pids = {info.get('pid'), (info.get('foreground') or {}).get('pid')}
program_pids.discard(None)
if not program_pids & ancestors():
    fail('terminal %s (pid %s) is not an ancestor of this process, so it is'
         ' not this session\'s terminal'
         % (terminal, ', '.join(str(p) for p in sorted(program_pids)) or
            'unknown'))

# A kept terminal would replace the ended program with a shell, and the tab
# would stay.
kept = subprocess.run(['hc', 'keep', terminal, '--off', '--json'],
                      capture_output=True, text=True)
if kept.returncode != 0:
    fail('hc keep %s --off failed: %s' % (terminal, kept.stderr.strip()))

# A new session, so neither the terminal's hangup nor the agent's tool runner
# ends it before it has run.
subprocess.Popen(
    ['sh', '-c', 'sleep "$1"; hc kill "$2"; sleep 2; hc rm "$2"', 'close-tab',
     str(DELAY), terminal],
    stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
    stderr=subprocess.DEVNULL, start_new_session=True)
print('Terminal %s (%s) closes in %d s. Now end with a one-line reply.'
      % (terminal, info.get('name') or 'unnamed', DELAY), flush=True)
