---
name: hc-close-tab
description: Close this session's own Herdr tab by ending its hc terminal. Use when the user asks to close this window, tab, session or terminal ("close this tab", "you can close the window now", "close yourself"), as the last step of the request.
---

Closing the tab ends this session's hc terminal and removes it; the Herdr
app then drops the tab. Do it yourself rather than asking the user to.

## Order

1. First finish everything else the user asked for in the same request
   (commit, comment, write notes, stop helpers). Nothing runs after the
   tab closes.
2. Run the helper, resolved relative to this skill's directory (not the
   project working directory). It needs Python 3 and `hc`:

   ```sh
   python3 <absolute-skill-directory>/scripts/close-tab.py
   ```

3. End your turn with a one-line reply, such as "Closing this tab." The
   helper waits 10 seconds before closing, enough for one line and not
   for more work: run no further tools.

## What the helper does

It closes only this session's terminal, `HC_TERMINAL_ID`. It refuses, with
exit status 2 and a message, when `HC_TERMINAL_ID` or `HC_TERMINAL_SOCKET`
is unset, or when `hc get` does not show a live terminal whose program is
an ancestor of the helper. Then nothing was closed: tell the user why, and
do not close the tab another way.

Otherwise it turns `keep` off (a kept terminal would replace the ended
program with a shell, and the tab would stay), then starts a detached
process that runs `hc kill`, then `hc rm`, on the terminal after the delay.
It prints the terminal it will close.

Rules:

- Never close another terminal unless the user names it. For one they
  name, use `hc keep <t> --off`, `hc kill <t>` and `hc rm <t>`, not this
  helper.
- Do not edit the core's `herdr-app` layout to remove the tab; the app
  drops it once the terminal has finished.
- Close your own tab only through the helper: not with `exit`, by killing
  the agent's process, or with your own `hc kill`.
