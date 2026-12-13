{
  pkgs,
  openFileLinkMimeTypes,
}:
let
  inherit (pkgs) lib;

  # The commands open-file-link runs, as stubs that log their arguments, one
  # call per line, to $LOG/<name>. emacsclient fails with $STUB_EMACSCLIENT_ERR
  # on stderr when that is set, else prints nil, as Emacs prints the value;
  # xdg-mime reports every file as $STUB_TYPE (default text/plain); this
  # computer is `testhost`.
  stubs = pkgs.runCommand "open-file-link-stubs" { } ''
    mkdir -p $out/bin
    stub() {
      printf '#!${pkgs.runtimeShell}\n%s\n' "$2" > "$out/bin/$1"
      chmod +x "$out/bin/$1"
    }
    stub emacsclient '
      printf "%s\n" "$*" >> "$LOG/emacsclient"
      if [ -n "''${STUB_EMACSCLIENT_ERR:-}" ]; then
        printf "%s\n" "$STUB_EMACSCLIENT_ERR" >&2
        exit 1
      fi
      echo nil'
    stub xdg-open 'printf "%s\n" "$*" >> "$LOG/xdg-open"'
    stub notify-send 'printf "%s\n" "$*" >> "$LOG/notify-send"'
    stub xdg-mime '[ "$1 $2" = "query filetype" ] || exit 1; echo "''${STUB_TYPE:-text/plain}"'
    stub uname '[ "$1" = -n ] || exit 1; echo testhost'
  '';
in
# The suite, as the check of the open-file-link package, in a subshell so
# that its PATH of stubs stays there. It runs the script's source with bash:
# the package's own PATH would put the real commands before the stubs.
''
  (
    export LOG=$TMPDIR/log
    export PATH=${stubs}/bin:${
      lib.makeBinPath [
        pkgs.coreutils
        pkgs.gnugrep
      ]
    }
    run() {
      rm -rf "$LOG"
      mkdir -p "$LOG"
      ${pkgs.bash}/bin/bash ${./open-file-link} "$@"
    }
    fail() {
      echo "FAIL: $*"
      for f in "$LOG"/*; do echo "$f:"; cat "$f"; done
      exit 1
    }
    # The one emacsclient call is an --eval of FORM (with a timeout of
    # TIMEOUT seconds, default 10); nothing else ran.
    expect_emacs() {
      [ "$(cat "$LOG/emacsclient" 2>/dev/null)" = "--timeout=''${2:-10} --eval $1" ] || fail "emacsclient: want $1"
      [ ! -e "$LOG/xdg-open" ] && [ ! -e "$LOG/notify-send" ] || fail "only emacsclient: $1"
    }
    # xdg-open (started in the background) got TARGET; Emacs was not asked.
    expect_xdg_open() {
      for _ in $(seq 50); do [ -s "$LOG/xdg-open" ] && break; sleep 0.1; done
      [ "$(cat "$LOG/xdg-open" 2>/dev/null)" = "$1" ] || fail "xdg-open: want $1"
      [ ! -e "$LOG/emacsclient" ] && [ ! -e "$LOG/notify-send" ] || fail "only xdg-open: $1"
    }
    # A notification matching PATTERN, and nothing opened.
    expect_notify() {
      grep -q -- "$1" "$LOG/notify-send" 2>/dev/null || fail "notification: want $1"
      sleep 0.2
      [ ! -e "$LOG/xdg-open" ] || fail "nothing opened: $1"
    }

    d=$TMPDIR/files
    mkdir -p "$d/dir" "$d/sp ace"
    echo text > "$d/a.txt"
    echo text > "$d/b.txt:5"
    echo text > "$d/sp ace/c.txt"
    echo text > "$d/q\"b\\s.txt"

    # Local file URLs: empty host, localhost or this computer's name.
    for url in "file://$d/a.txt" "file://localhost$d/a.txt" "file://testhost$d/a.txt" "file:$d/a.txt"; do
      run "$url"
      expect_emacs "(b/open-file-link \"$d/a.txt\" nil nil)"
    done
    run "$d/a.txt"
    expect_emacs "(b/open-file-link \"$d/a.txt\" nil nil)"
    (cd "$d" && run a.txt)
    expect_emacs "(b/open-file-link \"$d/a.txt\" nil nil)"

    # :line and :line:column, split off only when the file without them exists.
    run "file://testhost$d/a.txt:42"
    expect_emacs "(b/open-file-link \"$d/a.txt\" 42 nil)"
    run "$d/a.txt:42:7"
    expect_emacs "(b/open-file-link \"$d/a.txt\" 42 7)"
    run "file://testhost$d/b.txt:5"
    expect_emacs "(b/open-file-link \"$d/b.txt:5\" nil nil)"
    run "$d/b.txt:5:3"
    expect_emacs "(b/open-file-link \"$d/b.txt:5\" 3 nil)"
    run --line 12 --column 4 "$d/a.txt"
    expect_emacs "(b/open-file-link \"$d/a.txt\" 12 4)"

    # Percent-encoding, a fragment, and quoting for Lisp.
    run "file://test%68ost$d/sp%20ace/c.txt#cd"
    expect_emacs "(b/open-file-link \"$d/sp ace/c.txt\" nil nil)"
    run "file://$d/q%22b%5Cs.txt"
    expect_emacs "(b/open-file-link \"$d/q\\\"b\\\\s.txt\" nil nil)"

    # Directories open in Emacs whatever their type.
    run "file://testhost$d/dir"
    expect_emacs "(b/open-file-link \"$d/dir\" nil nil)"

    # Every type the desktop entry claims goes to Emacs, so xdg-open never
    # gets a file back from it.
    ${lib.concatMapStrings (t: ''
      STUB_TYPE=${lib.escapeShellArg t} run "$d/${if t == "inode/directory" then "dir" else "a.txt"}"
      expect_emacs "(b/open-file-link \"$d/${
        if t == "inode/directory" then "dir" else "a.txt"
      }\" nil nil)"
    '') openFileLinkMimeTypes}
    STUB_TYPE=text/x-unlisted run "$d/a.txt"
    expect_emacs "(b/open-file-link \"$d/a.txt\" nil nil)"

    # Everything else goes to xdg-open unchanged.
    for t in text/html application/pdf image/png application/octet-stream; do
      STUB_TYPE=$t run "file://testhost$d/a.txt:3"
      expect_xdg_open "file://testhost$d/a.txt:3"
    done
    run "https://example.com/a.txt"
    expect_xdg_open "https://example.com/a.txt"
    run "mailto:someone@example.com"
    expect_xdg_open "mailto:someone@example.com"
    run "$d/missing.txt"
    expect_xdg_open "$d/missing.txt"

    # A file: URL naming another host: a notification, and nothing opens.
    STUB_TYPE=application/pdf run "file://otherhost/srv/a.pdf"
    expect_notify "Not opening a.pdf The link points at otherhost, but the terminal is on testhost."
    run "file://other%2Dhost/srv/sp%20ace/a.txt:10"
    expect_notify "Not opening a.txt:10 The link points at other-host, but the terminal is on testhost."
    [ ! -e "$LOG/emacsclient" ] || fail "another host's file went to Emacs"
    # Letter case does not matter for this computer's name.
    run "file://TestHost$d/a.txt"
    expect_emacs "(b/open-file-link \"$d/a.txt\" nil nil)"

    # A path on the machine a TRAMP prefix reaches: to Emacs with the prefix,
    # whatever the type and whether or not the path exists here;
    # :line[:column] is always split off.
    STUB_TYPE=application/pdf run --tramp-prefix /rpc:db3: "/srv/a.pdf"
    expect_emacs "(b/open-file-link \"/srv/a.pdf\" nil nil \"/rpc:db3:\")" 60
    run --tramp-prefix /rpc:db3: "/srv/main.rs:10:4"
    expect_emacs "(b/open-file-link \"/srv/main.rs\" 10 4 \"/rpc:db3:\")" 60
    run --tramp-prefix /rpc:db3: "/srv/sp ace/a.txt:10"
    expect_emacs "(b/open-file-link \"/srv/sp ace/a.txt\" 10 nil \"/rpc:db3:\")" 60
    run --tramp-prefix /rpc:db3: "~/main.rs"
    expect_emacs "(b/open-file-link \"~/main.rs\" nil nil \"/rpc:db3:\")" 60
    run --tramp-prefix /rpc:db3: --line 7 "/srv/main.rs:10"
    expect_emacs "(b/open-file-link \"/srv/main.rs:10\" 7 nil \"/rpc:db3:\")" 60
    run --tramp-prefix /rpc:db3: "$d/b.txt:5"
    expect_emacs "(b/open-file-link \"$d/b.txt\" 5 nil \"/rpc:db3:\")" 60
    run --tramp-prefix "/rpc:a\"b:" "/srv/x"
    expect_emacs "(b/open-file-link \"/srv/x\" nil nil \"/rpc:a\\\"b:\")" 60
    # A relative path there has no directory to resolve against; with a
    # prefix, TARGET is a path, so a URL is one too.
    run --tramp-prefix /rpc:db3: "src/main.rs"
    expect_notify "Not opening main.rs It is a relative path on /rpc:db3:."
    [ ! -e "$LOG/emacsclient" ] || fail "relative remote path went to Emacs"
    run --tramp-prefix /rpc:db3: "file:///srv/a.txt"
    expect_notify "Not opening a.txt It is a relative path on /rpc:db3:."
    [ ! -e "$LOG/emacsclient" ] || fail "URL with a prefix went to Emacs"

    # Emacs not running, or failing.
    STUB_EMACSCLIENT_ERR="emacsclient: can't find socket; have you started the server?" run "$d/a.txt"
    expect_notify "Not opening a.txt Emacs is not running."
    STUB_EMACSCLIENT_ERR="*ERROR*: Opening input file: Permission denied" run "$d/a.txt"
    expect_notify "Emacs could not open a.txt \*ERROR\*: Opening input file"

    # Bad arguments.
    if run --line x "$d/a.txt" 2>/dev/null; then fail "--line x accepted"; fi
    if run 2>/dev/null; then fail "no target accepted"; fi
    for p in rpc:db3: /rpc:db3 /rpc:db3:/srv/; do
      if run --tramp-prefix "$p" /srv/x 2>/dev/null; then fail "--tramp-prefix $p accepted"; fi
    done

  )
''
