# shellcheck shell=bash
# osc-copy: put text on the human's clipboard from any shell, including agent
# tool shells without a controlling tty. Packaged with writeShellApplication,
# which adds the shebang and `set -o errexit -o nounset -o pipefail`.
#
# wl-copy and tmux are not dependencies: they are used only when found on PATH.
#
# OSC_COPY_TEST_ROOT is internal, for the tests: a directory standing in for
# `/`. Its proc/ replaces /proc, proc/self links to the pid the parent walk
# starts from, and dev/ replaces /dev (for /dev/tty and the ttys found).
# OSC_COPY_TEST_TIMEOUT is internal too: seconds that replace every timeout
# below, so the tests need not wait for the real ones.

usage() {
  cat <<'EOF'
Usage: osc-copy [OPTIONS] [--] [TEXT...]

Put TEXT (the arguments joined by spaces), or else stdin, on the clipboard.

Backends, each used only when its check passes:
  wl     wl-copy (text/plain), when on PATH with a live Wayland socket and
         neither SSH_CONNECTION nor HERDR_REMOTE_VIEWER is set
  tmux   tmux load-buffer -w, when TMUX is set and the server answers
         within 5 s
  osc52  OSC 52 written to a terminal: --tty or OSC_COPY_TTY, else /dev/tty,
         else the first ancestor process with a tty on fd 0, 1 or 2

Inside a multiplexer (tmux, or herdr-core: HC_TERMINAL_SOCKET set here or in
an ancestor's environment) wl runs together with the multiplexer's path
(tmux, or osc52 for herdr-core). When inside tmux alone neither wl nor tmux
applies (say TMUX is stale or its server does not answer), osc52 is tried,
with a warning. A backend that applies but fails to deliver gets no fallback.
Elsewhere wl runs if usable, else osc52.

Options:
  --backend wl|tmux|osc52  use only this backend, with no fallback; a forced
                           wl runs over ssh and for a remote viewer too
  --tty PATH               terminal for osc52 (default: $OSC_COPY_TTY)
  --max-bytes N            refuse input over N bytes (default 75776, 74 KiB)
  -q, --quiet              no feedback line on success
  -h, --help               this help

Exit status is 0 only when at least one backend delivered. An osc52 write
cannot be confirmed: paste to check.
EOF
}

die() {
  echo "osc-copy: $*" >&2
  exit 1
}

warn() {
  echo "osc-copy: warning: $*" >&2
}

backend=""
tty_option="${OSC_COPY_TTY-}"
max_bytes=75776
quiet=0
text_args=()
have_text_args=0

while (($# > 0)); do
  case $1 in
  --backend | --tty | --max-bytes)
    (($# >= 2)) || die "$1 needs a value"
    set -- "$1=$2" "${@:3}"
    continue
    ;;
  --backend=*) backend=${1#*=} ;;
  --tty=*) tty_option=${1#*=} ;;
  --max-bytes=*) max_bytes=${1#*=} ;;
  -q | --quiet) quiet=1 ;;
  -h | --help)
    usage
    exit 0
    ;;
  --)
    shift
    text_args+=("$@")
    have_text_args=1
    break
    ;;
  -?*) die "unknown option $1 (see osc-copy --help)" ;;
  *)
    text_args+=("$1")
    have_text_args=1
    ;;
  esac
  shift
done

case $backend in
"" | wl | tmux | osc52) ;;
*) die "unknown backend '$backend': use wl, tmux or osc52" ;;
esac
if [[ ! $max_bytes =~ ^(0|[1-9][0-9]{0,11})$ ]]; then
  die "--max-bytes needs a decimal number of bytes, without leading zeros and at most 12 digits, not '$max_bytes'"
fi
max_bytes=$((10#$max_bytes))

check_timeout=${OSC_COPY_TEST_TIMEOUT:-5}
write_timeout=${OSC_COPY_TEST_TIMEOUT:-10}

if [[ -n ${OSC_COPY_TEST_ROOT-} ]]; then
  proc_root=$OSC_COPY_TEST_ROOT/proc
  dev_root=$OSC_COPY_TEST_ROOT
  start_pid=$(readlink "$proc_root/self" 2>/dev/null) || start_pid=""
else
  proc_root=/proc
  dev_root=""
  start_pid=$$
fi

# Nobody can type the end of input into an agent's tool shell.
if ((!have_text_args)) && [[ -t 0 ]]; then
  die "stdin is a terminal: pipe the text in or pass it after --"
fi

workdir=$(mktemp -d "${TMPDIR:-/tmp}/osc-copy.XXXXXX")
trap 'rm -rf "$workdir"' EXIT
payload=$workdir/payload
errors=$workdir/errors

# The first 500 bytes of a command's stderr, on one line; else its exit status.
reason() { # exit status
  local text
  text=$(head -c 500 "$errors")
  text=${text//$'\n'/ }
  printf '%s' "${text:-exit status $1}"
}

# The payload is kept in a file, so that NUL bytes and trailing newlines
# survive. Of stdin, at most one byte over the limit is read, to tell that it
# is over.
if ((have_text_args)); then
  (
    IFS=' '
    printf '%s' "${text_args[*]}" >"$payload"
  )
else
  rc=0
  head -c "$((max_bytes + 1))" >"$payload" 2>"$errors" || rc=$?
  ((rc == 0)) || die "cannot read stdin: $(reason "$rc")"
fi
size=$(wc -c <"$payload")
if ((size > max_bytes)); then
  die "input is over the limit of $max_bytes bytes (--max-bytes); nothing copied"
fi

# The ancestors of this process, nearest first, this process included.
ancestors() {
  local pid=$start_pid depth=0 stat rest ppid
  while [[ -n $pid && $pid != 0 ]] && ((depth < 128)); do
    echo "$pid"
    { stat=$(<"$proc_root/$pid/stat"); } 2>/dev/null || return 0
    # Field 2, the command name in parentheses, may hold spaces and
    # parentheses itself; the fields after it start after the last ")".
    rest=${stat##*) }
    read -r _ ppid _ <<<"$rest"
    [[ $ppid != "$pid" ]] || return 0
    pid=$ppid
    depth=$((depth + 1))
  done
}

process_name() {
  local stat
  { stat=$(<"$proc_root/$1/stat"); } 2>/dev/null || return 0
  stat=${stat#*\(}
  printf '%s' "${stat%)*}"
}

in_herdr_core() {
  local pid var chain
  [[ -z ${HC_TERMINAL_SOCKET-} ]] || return 0
  # Collected first: returning from a loop that reads `< <(ancestors)` closes
  # the pipe while ancestors may still write to it ("echo: write error").
  mapfile -t chain < <(ancestors)
  for pid in "${chain[@]}"; do
    [[ -r $proc_root/$pid/environ ]] || continue
    while IFS= read -r -d '' var; do
      [[ $var != HC_TERMINAL_SOCKET=?* ]] || return 0
    done <"$proc_root/$pid/environ"
  done
  return 1
}

# Each check sets `why` when its backend does not apply.
why=""

wl_check() {
  local forced=$1 socket
  if ! command -v wl-copy >/dev/null; then
    why="wl-copy is not on PATH"
    return 1
  fi
  if [[ -z ${WAYLAND_DISPLAY-} ]]; then
    why="WAYLAND_DISPLAY is not set"
    return 1
  fi
  if [[ $WAYLAND_DISPLAY == /* ]]; then
    socket=$WAYLAND_DISPLAY
  elif [[ -n ${XDG_RUNTIME_DIR-} ]]; then
    socket=$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY
  else
    why="XDG_RUNTIME_DIR is not set"
    return 1
  fi
  if [[ ! -S $socket ]]; then
    why="no Wayland socket $socket"
    return 1
  fi
  # A remote human would not see this machine's clipboard; --backend wl
  # asks for it all the same.
  if ((!forced)); then
    if [[ -n ${SSH_CONNECTION-} ]]; then
      why="skipped over ssh (SSH_CONNECTION is set)"
      return 1
    fi
    if [[ -n ${HERDR_REMOTE_VIEWER-} ]]; then
      why="skipped for a remote viewer (HERDR_REMOTE_VIEWER is set)"
      return 1
    fi
  fi
}

tmux_check() {
  if [[ -z ${TMUX-} ]]; then
    why="TMUX is not set"
    return 1
  fi
  if ! command -v tmux >/dev/null; then
    why="tmux is not on PATH"
    return 1
  fi
  local rc=0
  timeout "$check_timeout" tmux list-sessions >/dev/null 2>&1 || rc=$?
  if ((rc == 124)); then
    why="the tmux server of TMUX=$TMUX did not answer within $check_timeout s"
    return 1
  elif ((rc != 0)); then
    why="the tmux server of TMUX=$TMUX does not answer"
    return 1
  fi
}

tty_path=""
tty_desc=""

is_tty_path() {
  [[ $1 == /dev/pts/[0-9]* || $1 == /dev/tty?* ]]
}

osc52_check() {
  local pid n target chain
  if [[ -n $tty_option ]]; then
    if [[ ! -e $tty_option ]]; then
      why="no such terminal $tty_option (--tty or OSC_COPY_TTY)"
      return 1
    fi
    tty_path=$tty_option
    tty_desc=$tty_option
    return 0
  fi
  if [[ -e $dev_root/dev/tty ]] && { : >>"$dev_root/dev/tty"; } 2>/dev/null; then
    tty_path=$dev_root/dev/tty
    tty_desc=/dev/tty
    return 0
  fi
  # Collected first: a loop reading `< <(ancestors)` would have the pipe on
  # this process's own fd 0 while it looks at it.
  mapfile -t chain < <(ancestors)
  for pid in "${chain[@]}"; do
    for n in 0 1 2; do
      target=$(readlink "$proc_root/$pid/fd/$n" 2>/dev/null) || continue
      if is_tty_path "$target"; then
        tty_path=$dev_root$target
        tty_desc="$target (pid $pid $(process_name "$pid"))"
        return 0
      fi
    done
  done
  why="no terminal: no --tty or OSC_COPY_TTY, /dev/tty does not open, and no ancestor process has a tty on fd 0, 1 or 2"
  return 1
}

selected=()
skipped=()

select_if() { # backend, forced
  if "$1_check" "$2"; then
    selected+=("$1")
  else
    skipped+=("$1: $why")
  fi
}

if [[ -n $backend ]]; then
  select_if "$backend" 1
else
  inside_tmux=0
  inside_herdr=0
  [[ -z ${TMUX-} ]] || inside_tmux=1
  if in_herdr_core; then inside_herdr=1; fi
  if ((inside_tmux || inside_herdr)); then
    select_if wl 0
    if ((inside_tmux)); then select_if tmux 0; fi
    if ((inside_herdr)); then select_if osc52 0; fi
    # tmux's check failed and nothing else applies: try osc52. The nearest
    # terminal is a tmux pane, which passes OSC 52 on with set-clipboard, or
    # the real terminal.
    tmux_fallback=0
    if ((${#selected[@]} == 0 && inside_tmux && !inside_herdr)); then
      tmux_fallback=1
      select_if osc52 0
    fi
    # Without the multiplexer's path a human attached from elsewhere gets
    # nothing; say so even when wl delivered.
    if ((${#selected[@]} > 0)); then
      for s in "${skipped[@]}"; do
        if [[ $s == tmux:* ]] && ((tmux_fallback)); then
          warn "$s; falling back to osc52"
        elif [[ $s != wl:* ]]; then
          warn "$s"
        fi
      done
    fi
  else
    select_if wl 0
    if ((${#selected[@]} == 0)); then select_if osc52 0; fi
  fi
fi

if ((${#selected[@]} == 0)); then
  msg="nothing copied, no backend applies"
  for s in "${skipped[@]}"; do msg+=$'\n'"  $s"; done
  die "$msg"
fi

delivered=()
failed=()

for b in "${selected[@]}"; do
  rc=0
  case $b in
  wl)
    # wl-copy leaves a child serving the clipboard; it must not hold on to
    # the caller's stdout or stderr, which a tool shell may wait on.
    wl-copy --type text/plain <"$payload" >/dev/null 2>"$errors" || rc=$?
    if ((rc == 0)); then
      delivered+=("wl-copy")
    else
      failed+=("wl-copy: $(reason "$rc")")
    fi
    ;;
  tmux)
    timeout "$write_timeout" tmux load-buffer -w - <"$payload" >/dev/null 2>"$errors" || rc=$?
    if ((rc == 0)); then
      delivered+=("tmux load-buffer")
    elif ((rc == 124)); then
      failed+=("tmux load-buffer: timed out after $write_timeout s")
    else
      failed+=("tmux load-buffer: $(reason "$rc")")
    fi
    ;;
  osc52)
    sequence=$workdir/osc52
    {
      printf '\033]52;c;'
      base64 -w0 <"$payload"
      printf '\a'
    } >"$sequence"
    # A terminal that does not read its input would block the write forever,
    # and one waiting for carrier the open: tee does both inside the timeout.
    # --foreground keeps tee in this process group, so that writing to the
    # controlling terminal does not stop it with SIGTTOU under `stty tostop`.
    timeout --foreground "$write_timeout" tee -a "$tty_path" <"$sequence" >/dev/null 2>"$errors" || rc=$?
    if ((rc == 0)); then
      delivered+=("osc52 -> $tty_desc")
    elif ((rc == 124)); then
      failed+=("osc52 -> $tty_desc: timed out after $write_timeout s; the terminal may have received part of the sequence")
    else
      failed+=("osc52 -> $tty_desc: $(reason "$rc")")
    fi
    ;;
  esac
done

for f in "${failed[@]}"; do warn "failed: $f"; done

if ((${#delivered[@]} == 0)); then
  die "nothing copied, every backend failed"
fi

if ((!quiet)); then
  line="copied $size bytes via ${delivered[0]}"
  for d in "${delivered[@]:1}"; do line+=", $d"; done
  echo "$line" >&2
fi
