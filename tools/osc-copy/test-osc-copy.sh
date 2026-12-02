#!/usr/bin/env bash
# Tests of osc-copy: backend selection, the parent-process walk against a fake
# /proc, the size limit, and argument versus stdin input.
#
# Usage: test-osc-copy.sh PATH-TO-OSC-COPY
#
# osc-copy never sees a real terminal, clipboard or tmux here: it runs with
# OSC_COPY_TEST_ROOT (a fake /proc and /dev), a PATH of stubs only, and
# --tty pointing at plain files.
set -euo pipefail

osc_copy=$1
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
failures=0
case_name=""

# Stubs, linked into a case's bin/ when that case has the tool. They record
# their arguments and stdin in $LOG_DIR.
stubs=$work/stubs
mkdir -p "$stubs"
{
  printf '#!%s\n' "$BASH"
  # shellcheck disable=SC2016
  printf '%s\n' \
    'printf "%s\n" "$*" >"$LOG_DIR/wl-copy.args"' \
    'cat >"$LOG_DIR/wl-copy.data"' \
    'if [ "${WL_COPY_EXIT:-0}" != 0 ]; then echo "stub wl-copy failed" >&2; fi' \
    'exit "${WL_COPY_EXIT:-0}"'
} >"$stubs/wl-copy"
{
  printf '#!%s\n' "$BASH"
  # shellcheck disable=SC2016
  printf '%s\n' \
    'case $1 in' \
    '  list-sessions) exit "${TMUX_LIST_EXIT:-0}" ;;' \
    '  load-buffer) printf "%s\n" "$*" >"$LOG_DIR/tmux.args"; cat >"$LOG_DIR/tmux.data" ;;' \
    '  *) exit 2 ;;' \
    'esac'
} >"$stubs/tmux"
chmod +x "$stubs/wl-copy" "$stubs/tmux"

fail() {
  echo "FAIL [$case_name]: $*" >&2
  failures=$((failures + 1))
}

# new_case NAME [TOOL...]: a fresh directory, with the given stubs on PATH.
new_case() {
  case_name=$1
  shift
  dir=$work/$case_name
  root=$dir/root
  mkdir -p "$dir/bin" "$dir/log" "$dir/run" "$root/proc" "$root/dev/pts"
  for tool in "$@"; do ln -s "$stubs/$tool" "$dir/bin/$tool"; done
  tty_file=$dir/tty
  : >"$tty_file"
}

# A live Wayland socket for the case, named by wl_env.
wayland() {
  python3 -c 'import socket, sys; socket.socket(socket.AF_UNIX).bind(sys.argv[1])' "$dir/run/wayland-1"
}
wl_env=(WAYLAND_DISPLAY=wayland-1)

# mkproc PID PPID COMM FD0 FD1 FD2 [VAR=VALUE...]: a fake process.
mkproc() {
  local pid=$1 ppid=$2 comm=$3 fd0=$4 fd1=$5 fd2=$6
  shift 6
  local p=$root/proc/$pid
  mkdir -p "$p/fd"
  printf '%s (%s) S %s %s %s 0 -1 4194560\n' "$pid" "$comm" "$ppid" "$pid" "$pid" >"$p/stat"
  ln -s "$fd0" "$p/fd/0"
  ln -s "$fd1" "$p/fd/1"
  ln -s "$fd2" "$p/fd/2"
  if (($# > 0)); then printf '%s\0' "$@" >"$p/environ"; else : >"$p/environ"; fi
}

# The pid osc-copy starts its walk from.
self_pid() { ln -sfn "$1" "$root/proc/self"; }

# oc [VAR=VALUE...] -- ARGS...: run osc-copy in a clean environment, stdin
# from the caller; sets `status` and leaves stdout and stderr in $dir.
oc() {
  local envs=()
  while [[ $1 != -- ]]; do
    envs+=("$1")
    shift
  done
  shift
  status=0
  env -i PATH="$dir/bin" HOME="$dir" TMPDIR="$dir" XDG_RUNTIME_DIR="$dir/run" \
    LOG_DIR="$dir/log" OSC_COPY_TEST_ROOT="$root" "${envs[@]}" \
    "$osc_copy" "$@" >"$dir/stdout" 2>"$dir/stderr" || status=$?
}

osc52_of() { printf '\033]52;c;%s\a' "$(printf '%s' "$1" | base64 -w0)"; }

expect_status() {
  [[ $status == "$1" ]] || fail "exit status $status, expected $1; stderr: $(cat "$dir/stderr")"
}
expect_stderr() {
  local actual
  actual=$(cat "$dir/stderr")
  [[ $actual == "$1" ]] || fail "stderr '$actual', expected '$1'"
}
expect_stderr_has() {
  grep -qF -- "$1" "$dir/stderr" || fail "stderr lacks '$1': $(cat "$dir/stderr")"
}
expect_file() { # path, expected content
  if [[ ! -e $1 ]]; then
    fail "$1 missing"
  elif [[ "$(cat "$1")" != "$2" ]]; then
    fail "$1 holds '$(cat "$1")', expected '$2'"
  fi
}
expect_osc52() { # path, text
  [[ -e $1 && "$(cat "$1")" == "$(osc52_of "$2")" ]] || fail "$1 does not hold the OSC 52 of '$2'"
}
expect_untouched() {
  if [[ -s $1 ]]; then fail "$1 was written"; fi
}
expect_absent() {
  if [[ -e $1 ]]; then fail "$1 exists"; fi
}

# --- Backend selection ------------------------------------------------------

new_case outside-wl wl-copy
wayland
oc "${wl_env[@]}" -- --tty "$tty_file" <<<"hello"
expect_status 0
expect_file "$dir/log/wl-copy.data" "hello"
expect_file "$dir/log/wl-copy.args" "--type text/plain"
expect_untouched "$tty_file"
expect_stderr "copied 6 bytes via wl-copy"

new_case outside-no-wayland wl-copy
oc -- --tty "$tty_file" <<<"hello"
expect_status 0
expect_absent "$dir/log/wl-copy.data"
expect_osc52 "$tty_file" $'hello\n'
expect_stderr "copied 6 bytes via osc52 -> $tty_file"

new_case outside-no-socket wl-copy
oc "${wl_env[@]}" -- --tty "$tty_file" <<<"hello"
expect_status 0
expect_absent "$dir/log/wl-copy.data"
expect_osc52 "$tty_file" $'hello\n'

new_case outside-wl-not-on-path
wayland
oc "${wl_env[@]}" -- --tty "$tty_file" <<<"hello"
expect_status 0
expect_osc52 "$tty_file" $'hello\n'

for remote in SSH_CONNECTION="10.0.0.1 22 10.0.0.2 22" HERDR_REMOTE_VIEWER=1; do
  new_case "remote-${remote%%=*}" wl-copy
  wayland
  oc "${wl_env[@]}" "$remote" -- --tty "$tty_file" <<<"hello"
  expect_status 0
  expect_absent "$dir/log/wl-copy.data"
  expect_osc52 "$tty_file" $'hello\n'
done

new_case tmux-and-wl wl-copy tmux
wayland
oc "${wl_env[@]}" TMUX=/tmp/tmux-1000/default,1,0 -- --tty "$tty_file" <<<"hello"
expect_status 0
expect_file "$dir/log/wl-copy.data" "hello"
expect_file "$dir/log/tmux.data" "hello"
expect_file "$dir/log/tmux.args" "load-buffer -w -"
expect_untouched "$tty_file"
expect_stderr "copied 6 bytes via wl-copy, tmux load-buffer"

new_case tmux-without-wl tmux
oc TMUX=/tmp/tmux-1000/default,1,0 -- --tty "$tty_file" <<<"hello"
expect_status 0
expect_file "$dir/log/tmux.data" "hello"
expect_untouched "$tty_file"
expect_stderr "copied 6 bytes via tmux load-buffer"

new_case tmux-over-ssh wl-copy tmux
wayland
oc "${wl_env[@]}" TMUX=/tmp/tmux-1000/default,1,0 SSH_CONNECTION="10.0.0.1 22 10.0.0.2 22" -- <<<"hello"
expect_status 0
expect_absent "$dir/log/wl-copy.data"
expect_stderr "copied 6 bytes via tmux load-buffer"

new_case tmux-server-down-wl wl-copy tmux
wayland
oc "${wl_env[@]}" TMUX=/tmp/tmux-1000/default,1,0 TMUX_LIST_EXIT=1 -- <<<"hello"
expect_status 0
expect_file "$dir/log/wl-copy.data" "hello"
expect_absent "$dir/log/tmux.data"
expect_stderr_has "warning: tmux: the tmux server of TMUX=/tmp/tmux-1000/default,1,0 does not answer"
expect_stderr_has "copied 6 bytes via wl-copy"

new_case tmux-server-down-alone tmux
oc TMUX=/tmp/tmux-1000/default,1,0 TMUX_LIST_EXIT=1 -- --tty "$tty_file" <<<"hello"
expect_status 1
expect_untouched "$tty_file"
expect_stderr_has "nothing copied, no backend applies"
expect_stderr_has "tmux: the tmux server"

new_case herdr-own-env wl-copy
wayland
oc "${wl_env[@]}" HC_TERMINAL_SOCKET=/run/user/1000/hc.sock -- --tty "$tty_file" <<<"hello"
expect_status 0
expect_file "$dir/log/wl-copy.data" "hello"
expect_osc52 "$tty_file" $'hello\n'
expect_stderr "copied 6 bytes via wl-copy, osc52 -> $tty_file"

new_case herdr-ancestor-env wl-copy
wayland
mkproc 300 200 bash 'pipe:[11]' 'pipe:[12]' 'pipe:[13]'
mkproc 200 100 pi /dev/pts/4 /dev/pts/4 /dev/pts/4 HC_TERMINAL_SOCKET=/run/user/1000/hc.sock
mkproc 100 1 hc-core /dev/null /dev/null /dev/null
self_pid 300
oc "${wl_env[@]}" -- <<<"hello"
expect_status 0
expect_file "$dir/log/wl-copy.data" "hello"
expect_osc52 "$root/dev/pts/4" $'hello\n'
expect_stderr "copied 6 bytes via wl-copy, osc52 -> /dev/pts/4 (pid 200 pi)"

new_case herdr-no-terminal-wl wl-copy
wayland
oc "${wl_env[@]}" HC_TERMINAL_SOCKET=/run/user/1000/hc.sock -- <<<"hello"
expect_status 0
expect_stderr_has "warning: osc52: no terminal"
expect_stderr_has "copied 6 bytes via wl-copy"

new_case forced-tmux wl-copy tmux
wayland
oc "${wl_env[@]}" TMUX=/tmp/tmux-1000/default,1,0 -- --backend tmux <<<"hello"
expect_status 0
expect_absent "$dir/log/wl-copy.data"
expect_stderr "copied 6 bytes via tmux load-buffer"

new_case forced-wl-over-ssh wl-copy
wayland
oc "${wl_env[@]}" SSH_CONNECTION="10.0.0.1 22 10.0.0.2 22" -- --backend=wl <<<"hello"
expect_status 0
expect_file "$dir/log/wl-copy.data" "hello"

new_case forced-wl-missing
wayland
oc "${wl_env[@]}" -- --backend wl --tty "$tty_file" <<<"hello"
expect_status 1
expect_untouched "$tty_file"
expect_stderr_has "wl: wl-copy is not on PATH"

new_case forced-osc52-in-tmux tmux
oc TMUX=/tmp/tmux-1000/default,1,0 -- --backend osc52 --tty "$tty_file" <<<"hello"
expect_status 0
expect_absent "$dir/log/tmux.data"
expect_osc52 "$tty_file" $'hello\n'

new_case forced-osc52-no-terminal
oc -- --backend osc52 <<<"hello"
expect_status 1
expect_stderr_has "osc52: no terminal"

new_case nothing-applies
oc -- <<<"hello"
expect_status 1
expect_stderr_has "nothing copied, no backend applies"
expect_stderr_has "wl: wl-copy is not on PATH"
expect_stderr_has "osc52: no terminal"

new_case wl-fails-tmux-delivers wl-copy tmux
wayland
oc "${wl_env[@]}" TMUX=/tmp/tmux-1000/default,1,0 WL_COPY_EXIT=1 -- <<<"hello"
expect_status 0
expect_stderr_has "warning: failed: wl-copy: stub wl-copy failed"
expect_stderr_has "copied 6 bytes via tmux load-buffer"

new_case wl-fails-alone wl-copy
wayland
oc "${wl_env[@]}" WL_COPY_EXIT=1 -- --tty "$tty_file" <<<"hello"
expect_status 1
expect_untouched "$tty_file"
expect_stderr_has "nothing copied, every backend failed"

new_case unknown-backend
oc -- --backend screen <<<"hello"
expect_status 1
expect_stderr_has "unknown backend 'screen'"

new_case missing-tty-file
oc -- --tty "$dir/no-such-tty" <<<"hello"
expect_status 1
expect_absent "$dir/no-such-tty"
expect_stderr_has "no such terminal $dir/no-such-tty"

# --- Terminal discovery -----------------------------------------------------

# A pi subagent's tool shell: the subagent pi has /dev/null on fd 0 and pipes
# on 1 and 2, so the walk goes on to the parent pi, which has the pts.
subagent_chain() {
  mkproc 400 300 bash 'pipe:[21]' 'pipe:[22]' 'pipe:[23]'
  mkproc 300 200 pi /dev/null 'pipe:[31]' 'pipe:[32]'
  mkproc 200 100 pi /dev/pts/6 /dev/pts/6 /dev/pts/6
  mkproc 100 1 hc-core /dev/null /dev/null /dev/null
  mkproc 1 0 systemd /dev/null /dev/null /dev/null
  self_pid 400
}

new_case walk-subagent
subagent_chain
oc -- <<<"hello"
expect_status 0
expect_osc52 "$root/dev/pts/6" $'hello\n'
expect_stderr "copied 6 bytes via osc52 -> /dev/pts/6 (pid 200 pi)"

new_case walk-forced
subagent_chain
oc -- --backend osc52 <<<"hello"
expect_status 0
expect_osc52 "$root/dev/pts/6" $'hello\n'

new_case walk-dev-tty-first
subagent_chain
: >"$root/dev/tty"
oc -- <<<"hello"
expect_status 0
expect_osc52 "$root/dev/tty" $'hello\n'
expect_untouched "$root/dev/pts/6"
expect_stderr "copied 6 bytes via osc52 -> /dev/tty"

new_case walk-env-tty-first
subagent_chain
: >"$root/dev/tty"
oc OSC_COPY_TTY="$tty_file" -- <<<"hello"
expect_status 0
expect_osc52 "$tty_file" $'hello\n'
expect_untouched "$root/dev/tty"

new_case walk-option-tty-first
subagent_chain
other_tty=$dir/other-tty
: >"$other_tty"
oc OSC_COPY_TTY="$other_tty" -- --tty "$tty_file" <<<"hello"
expect_status 0
expect_osc52 "$tty_file" $'hello\n'
expect_untouched "$other_tty"

new_case walk-fd2-console
mkproc 30 20 bash 'pipe:[1]' 'pipe:[2]' 'pipe:[3]'
mkproc 20 1 'getty (x)' /dev/null 'socket:[4]' /dev/tty1
mkproc 1 0 systemd /dev/null /dev/null /dev/null
self_pid 30
oc -- <<<"hello"
expect_status 0
expect_osc52 "$root/dev/tty1" $'hello\n'
expect_stderr "copied 6 bytes via osc52 -> /dev/tty1 (pid 20 getty (x))"

new_case walk-odd-command-names
mkproc 30 20 'a) b (c' 'pipe:[1]' 'pipe:[2]' 'pipe:[3]'
mkproc 20 10 ') S 1 ' /dev/null /dev/null /dev/null
mkproc 10 1 zsh /dev/pts/2 /dev/pts/2 /dev/pts/2
mkproc 1 0 systemd /dev/null /dev/null /dev/null
self_pid 30
oc -- <<<"hello"
expect_status 0
expect_osc52 "$root/dev/pts/2" $'hello\n'
expect_stderr "copied 6 bytes via osc52 -> /dev/pts/2 (pid 10 zsh)"

new_case walk-no-terminal
mkproc 30 20 bash 'pipe:[1]' 'pipe:[2]' 'pipe:[3]'
mkproc 20 1 pi /dev/null 'pipe:[5]' 'pipe:[6]'
mkproc 1 0 systemd /dev/null /dev/null /dev/null
self_pid 30
oc -- <<<"hello"
expect_status 1
expect_stderr_has "osc52: no terminal"

new_case walk-unreadable-ancestor
mkproc 30 20 bash 'pipe:[1]' 'pipe:[2]' 'pipe:[3]'
mkdir -p "$root/proc/20"
printf '20 (sshd) S 10 20 20 0 -1 0\n' >"$root/proc/20/stat"
mkproc 10 1 zsh /dev/pts/9 /dev/pts/9 /dev/pts/9
mkproc 1 0 systemd /dev/null /dev/null /dev/null
self_pid 30
oc -- <<<"hello"
expect_status 0
expect_osc52 "$root/dev/pts/9" $'hello\n'

# --- Size limit -------------------------------------------------------------

new_case size-at-default-limit
head -c 75776 /dev/zero | tr '\0' a >"$dir/payload"
oc -- --tty "$tty_file" <"$dir/payload"
expect_status 0
expect_stderr "copied 75776 bytes via osc52 -> $tty_file"
expect_osc52 "$tty_file" "$(cat "$dir/payload")"

new_case size-over-default-limit
head -c 75777 /dev/zero | tr '\0' a >"$dir/payload"
oc -- --tty "$tty_file" <"$dir/payload"
expect_status 1
expect_untouched "$tty_file"
expect_stderr "osc-copy: input is over the limit of 75776 bytes (--max-bytes); nothing copied"

new_case size-over-default-limit-large
head -c 1000000 /dev/zero | tr '\0' a >"$dir/payload"
oc -- --tty "$tty_file" <"$dir/payload"
expect_status 1
expect_untouched "$tty_file"

new_case size-max-bytes-option
oc -- --max-bytes 10 --tty "$tty_file" -- 0123456789x
expect_status 1
expect_untouched "$tty_file"
expect_stderr_has "over the limit of 10 bytes"
oc -- --max-bytes=10 --tty "$tty_file" -- 0123456789
expect_status 0
expect_osc52 "$tty_file" "0123456789"

new_case size-max-bytes-invalid
oc -- --max-bytes 10k --tty "$tty_file" <<<"hello"
expect_status 1
expect_stderr_has "--max-bytes needs a number of bytes"

# --- Input: arguments and stdin ---------------------------------------------

new_case input-argument-after-dashes wl-copy
wayland
oc "${wl_env[@]}" -- -- "two words" </dev/null
expect_status 0
expect_file "$dir/log/wl-copy.data" "two words"
expect_stderr "copied 9 bytes via wl-copy"

new_case input-arguments-joined wl-copy
wayland
oc "${wl_env[@]}" -- hello world <<<"ignored stdin"
expect_status 0
expect_file "$dir/log/wl-copy.data" "hello world"
expect_stderr "copied 11 bytes via wl-copy"

new_case input-option-like-argument wl-copy
wayland
oc "${wl_env[@]}" -- -- -q </dev/null
expect_status 0
expect_file "$dir/log/wl-copy.data" "-q"
expect_stderr "copied 2 bytes via wl-copy"

new_case input-stdin-exact wl-copy
wayland
printf 'line 1\n\ttab\0nul\n\n\n' >"$dir/payload"
oc "${wl_env[@]}" -- <"$dir/payload"
expect_status 0
cmp -s "$dir/payload" "$dir/log/wl-copy.data" || fail "stdin not passed on byte for byte"
expect_stderr "copied 18 bytes via wl-copy"

new_case input-stdin-osc52
printf 'x\n\n' >"$dir/payload"
oc -- --tty "$tty_file" <"$dir/payload"
expect_status 0
printf '\033]52;c;%s\a' "$(base64 -w0 <"$dir/payload")" >"$dir/expected"
cmp -s "$dir/expected" "$tty_file" || fail "OSC 52 sequence differs: $(od -c "$tty_file" | head -5)"

new_case unknown-option
oc -- --frobnicate <<<"hello"
expect_status 1
expect_stderr_has "unknown option --frobnicate"

# --- Feedback ---------------------------------------------------------------

new_case quiet wl-copy
wayland
oc "${wl_env[@]}" -- -q <<<"hello"
expect_status 0
expect_file "$dir/log/wl-copy.data" "hello"
expect_stderr ""

new_case quiet-still-reports-errors
oc -- -q <<<"hello"
expect_status 1
expect_stderr_has "nothing copied"

new_case help
oc -- --help </dev/null
expect_status 0
grep -q '^Usage: osc-copy' "$dir/stdout" || fail "no usage on stdout"

if ((failures > 0)); then
  echo "$failures check(s) failed" >&2
  exit 1
fi
echo "osc-copy: all tests passed"
