---
name: clipboard
description: Put text on the user's clipboard with osc-copy. Use when the user asks to copy something to their clipboard ("copy that to my clipboard", "put it in my clipboard", "so I can paste it"), from any shell, including tool shells without a tty, over ssh, inside tmux or herdr.
---

Copy with `osc-copy`. It works from tool shells that have no terminal, and
picks the right paths by itself: wl-copy on a Wayland desktop, tmux's buffer
inside tmux, and an OSC 52 sequence written to the nearest terminal it finds
among the parent processes (inside herdr, over ssh, or with no desktop).

Prefer a file, so the content reaches the clipboard byte for byte:

```sh
osc-copy < path/to/file
```

For text you write yourself, use a quoted heredoc, so nothing in it is
expanded:

```sh
osc-copy <<'EOF'
the text to copy
EOF
```

Short text can be an argument instead: `osc-copy -- "text"`.

Rules:

- Never hand-roll OSC 52 (`printf '\e]52;c;…'`), call `wl-copy`, `xclip` or
  `tmux load-buffer` directly, or hunt for a tty under `/proc` or `/dev/pts`.
  `osc-copy` does all of that.
- A heredoc gets a trailing newline. When it must not have one, write the
  text to a file without it and copy the file.
- Over 74 KiB `osc-copy` refuses the copy. Tell the user, and offer a file
  path or smaller pieces instead; raise `--max-bytes` only when they ask.
- On success `osc-copy` prints a line on stderr naming the paths used,
  such as `copied 2105 bytes via wl-copy, osc52 -> /dev/pts/6 (pid 71376 pi)`.
  An OSC 52 write cannot be confirmed, so after every copy ask the user to
  paste and check that it arrived.
- Success can come with `osc-copy: warning: …` lines. Pass them on to the
  user: the copy may have reached only this machine's clipboard.
- When it exits non-zero, nothing was copied: show its message to the user.
  Do not retry with other tools.
