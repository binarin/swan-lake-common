bring_to_focused_workspace() {
  [[ -n "${NIRI_SOCKET:-}" ]] || return 0

  # The main window, by its title ("Telegram", "Telegram (3)" with unread
  # messages); else the Telegram window focused last. The other windows (media
  # viewer, chats in their own windows) stay where they are.
  local window
  window=$(niri msg --json windows | jq -c '
    [.[] | select(.app_id == "org.telegram.desktop" and .workspace_id != null)]
    | (map(select(.title // "" | test("^Telegram( \\(\\d+\\))?$"))) | first)
      // max_by(.focus_timestamp // {} | [.secs // 0, .nanos // 0])
      // empty')
  [[ -n "$window" ]] || return 0

  local id workspaces focused current
  id=$(jq -r .id <<<"$window")
  workspaces=$(niri msg --json workspaces)
  focused=$(jq -c 'first(.[] | select(.is_focused))' <<<"$workspaces")
  current=$(jq -c --argjson ws "$(jq .workspace_id <<<"$window")" \
    'first(.[] | select(.id == $ws))' <<<"$workspaces")

  local output
  output=$(jq -r .output <<<"$focused")
  if [[ "$(jq -r .output <<<"$current")" != "$output" ]]; then
    # A workspace index names a workspace on the window's own output; moved to
    # another output, the window lands on its active workspace instead.
    niri msg action move-window-to-monitor --id "$id" "$output"
  elif [[ "$(jq .id <<<"$current")" != "$(jq .id <<<"$focused")" ]]; then
    niri msg action move-window-to-workspace --window-id "$id" --focus false \
      "$(jq .idx <<<"$focused")"
  fi
  niri msg action focus-window --id "$id"
}

bring_to_focused_workspace || true

# A running instance gets the arguments (tg:// links) from the new process.
exec "$TELEGRAM_BIN" "$@"
