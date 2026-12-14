;;; runbook-check-tests.el --- runbook check: authoring checks -*- lexical-binding: t; -*-

;;; Commentary:

;; `runbook check' (runbook-check.el): its shell scanner, each finding
;; code with the cases it must leave alone, :nocheck, the output, the
;; exit status, and the shipped examples.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'runbook-check)

(defconst runbook-check-test-directory
  (file-name-directory (directory-file-name
                        (file-name-directory (or load-file-name buffer-file-name))))
  "The directory of runbook's sources, which holds examples/.")

(defconst runbook-check-test-head "\
#+TODO: TODO NEXT FAIL AGNT | DONE CNCL
* Preconditions
"
  "The start of a test book: its keywords and a first phase.")

(defun runbook-check-test-with-file (content function)
  "Call FUNCTION with a runbook file holding CONTENT, then delete it."
  (let ((file (make-temp-file "runbook-check-test" nil ".org" content)))
    (unwind-protect
        (funcall function file)
      (delete-file file))))

(defun runbook-check-test-run (content &rest args)
  "Run `runbook check' with ARGS on a file holding CONTENT."
  (runbook-check-test-with-file
   content (lambda (file) (runbook-cli-run (append (list "check" file) args)))))

(defun runbook-check-test-findings (content)
  "Return the findings of a book holding CONTENT, without their messages.
Each is \"ID[@ROW] block N: LEVEL CODE\", as the text output starts."
  (runbook-check-test-with-file
   content
   (lambda (file)
     (runbook-cli--with-runbook file
       (mapcar (lambda (finding)
                 (string-remove-suffix
                  ": " (runbook-check-finding-text (plist-put finding :message ""))))
               (runbook-check-findings))))))

(defun runbook-check-test-messages (content)
  "Return the text output of `runbook check' on a book holding CONTENT, as lines."
  (split-string (car (runbook-check-test-run content)) "\n" t))

(defun runbook-check-test-step (id command &optional properties headers)
  "Return a step ID whose block runs COMMAND with :expect, as Org text.
PROPERTIES are more drawer lines, HEADERS more header arguments."
  (format "** TODO Step %s\n:PROPERTIES:\n:ID: %s\n%s:END:\n#+begin_src bash :expect contains \"ok\"%s\n%s\n#+end_src\n"
          id id (or properties "") (if headers (concat " " headers) "") command))

(defun runbook-check-test-variables (command &rest declared)
  "Return (CODE NAME) for each variable finding in COMMAND.
DECLARED are the names of the runbook variables in scope."
  (mapcar (lambda (finding)
            (list (plist-get finding :code)
                  (progn (string-match "\\$\\([a-z0-9_]+\\)" (plist-get finding :message))
                         (match-string 1 (plist-get finding :message)))))
          (runbook-check--variable-findings (runbook-check-scan-shell command) declared nil #'ignore)))


;;; Variables

(ert-deftest runbook-check-test-undeclared-variable ()
  (should (equal (runbook-check-test-variables "ls \"$devv\" ${other:-x} ${#third}" "dev")
                 '(("undeclared-variable" "devv") ("undeclared-variable" "other")
                   ("undeclared-variable" "third"))))
  ;; Runbook variables, sl_*, uppercase and special parameters are fine.
  (should-not (runbook-check-test-variables
               "echo \"$dev\" \"$sl_tmp\" \"$sl_row\" \"$HOME\" \"$1\" \"$@\" \"$?\" \"$_\" \"${PATH}\"" "dev"))
  ;; An escaped dollar is text.
  (should-not (runbook-check-test-variables "echo \"\\$x\" \\$y"))
  ;; In double quotes, $(...) and `...` the block's shell expands it.
  (should (equal (runbook-check-test-variables "echo \"$(cat \"$a\")\" `echo $b` $((c + 1)) \"${d}\"")
                 '(("undeclared-variable" "a") ("undeclared-variable" "b")
                   ("undeclared-variable" "d"))))
  ;; Reported once per block.
  (should (equal (runbook-check-test-variables "echo $x; echo $x") '(("undeclared-variable" "x")))))

(ert-deftest runbook-check-test-assigned-variables ()
  (should-not (runbook-check-test-variables "x=1; echo \"$x\""))
  (should-not (runbook-check-test-variables "x+=1 y[0]=2\necho \"$x\" \"${y[0]}\""))
  (should-not (runbook-check-test-variables "for f in a b; do echo \"$f\"; done"))
  (should-not (runbook-check-test-variables "for ((i = 0; i < 3; i++)); do echo \"$i\"; done"))
  (should-not (runbook-check-test-variables "while read -r line; do echo \"$line\"; done < list"))
  (should-not (runbook-check-test-variables "read -r -s -p 'Pass: ' pass; echo \"${#pass}\""))
  (should-not (runbook-check-test-variables "IFS=: read -ra parts -t 3 <<<\"$PATH\"; echo \"${parts[0]}\""))
  (should-not (runbook-check-test-variables "read -d '' a b; echo \"$a$b\""))
  (should-not (runbook-check-test-variables "f() { local x=1 y; y=2; echo \"$x$y\"; }"))
  (should-not (runbook-check-test-variables "export x=1; echo \"$x\""))
  (should-not (runbook-check-test-variables "declare -a arr; readonly r=1; echo \"${arr[@]}$r\""))
  (should-not (runbook-check-test-variables "mapfile -t lines < f; printf -v out %s x; echo \"${lines[0]}$out\""))
  (should-not (runbook-check-test-variables "if ! x=$(cat f); then echo \"$x\"; fi"))
  ;; Used before it is assigned, or only in the value assigned to it.
  (should (equal (runbook-check-test-variables "echo \"$x\"; x=1") '(("undeclared-variable" "x"))))
  (should (equal (runbook-check-test-variables "path=$path:/bin") '(("undeclared-variable" "path"))))
  ;; `read' option values are no names.
  (should (equal (runbook-check-test-variables "read -p prompt x; echo \"$prompt\"")
                 '(("undeclared-variable" "prompt")))))

(ert-deftest runbook-check-test-quoted-variable ()
  (should (equal (runbook-check-test-variables "ssh web1 'ls $app_home'")
                 '(("quoted-variable" "app_home"))))
  (should (equal (runbook-check-test-variables "ssh web1 \"echo '$x'\"")
                 '(("undeclared-variable" "x"))))
  (should (equal (runbook-check-test-variables "echo $'a $b'") '(("quoted-variable" "b"))))
  (should (equal (runbook-check-test-variables "ssh web1 <<'EOF'\necho \"$x\"\nEOF\necho $y")
                 '(("quoted-variable" "x") ("undeclared-variable" "y"))))
  (should (equal (runbook-check-test-variables "cat <<\"EOF\"\n$x\nEOF")
                 '(("quoted-variable" "x"))))
  (should (equal (runbook-check-test-variables "cat <<-\\EOF\n\t$x\n\tEOF")
                 '(("quoted-variable" "x"))))
  ;; An unquoted heredoc expands here; its quotes are text.
  (should (equal (runbook-check-test-variables "cat <<EOF\nit's $x \\$y\nEOF")
                 '(("undeclared-variable" "x"))))
  ;; Declared, sl_*, assigned in the block or in the quoted text itself: no warning.
  (should-not (runbook-check-test-variables "ssh web1 'echo $dev $sl_row'" "dev"))
  (should-not (runbook-check-test-variables "f=1; ssh web1 'echo $f'"))
  (should-not (runbook-check-test-variables "ssh web1 'for f in /etc/*; do echo $f; done'"))
  (should-not (runbook-check-test-variables "ssh web1 <<'EOF'\nx=$(hostname)\necho \"$x\"\nEOF")))


;;; Placeholders

(defun runbook-check-test-placeholders (command)
  "Return the placeholders in COMMAND."
  (runbook-check-command-placeholders command (runbook-check-scan-shell command)))

(ert-deftest runbook-check-test-command-placeholders ()
  (should (equal (runbook-check-test-placeholders "rsync -a build/ <host>:/srv/") '("<host>")))
  (should (equal (runbook-check-test-placeholders "ssh \"root@<your-host.example>\"") '("<your-host.example>")))
  (dolist (marker '("XXX" "TODO" "FIXME" "CHANGEME"))
    (should (equal (runbook-check-test-placeholders (format "curl -H 'Token: %s' x" marker)) (list marker))))
  (should (equal (runbook-check-test-placeholders "systemctl restart app # ← the unit") '("# ←")))
  (should (equal (runbook-check-test-placeholders "ls -l ...") '("...")))
  (should (equal (runbook-check-test-placeholders "cat <<EOF\npassword CHANGEME\nEOF") '("CHANGEME"))))

(ert-deftest runbook-check-test-not-placeholders ()
  ;; Redirections and heredocs.
  (dolist (command '("sort <in.txt >out.txt"
                     "sort < in.txt"
                     "cat <<EOF\n<b>bold</b>\nEOF"
                     "cat <<'EOF' >\"$sl_tmp/page\"\n<html>\nEOF"
                     "grep -q ready <<<\"$state\""
                     "grep -q ready <<<ready"
                     "diff <(ls a) <(ls b)"
                     "cmd 2>&1 >log <&3"
                     "echo $(( 1 << 4 ))"))
    (should-not (runbook-check-test-placeholders command)))
  ;; Words that only look like one.
  (dolist (command '("mktemp -d /tmp/app.XXXXXX"
                     "echo \"wait...\" ..x"
                     "grep '\\<word\\>' f"
                     "echo TODOS MY_FIXME"))
    (should-not (runbook-check-test-placeholders command))))

(ert-deftest runbook-check-test-value-placeholders ()
  (should (equal (runbook-check-test-findings
                  (concat "#+TODO: TODO NEXT FAIL AGNT | DONE CNCL\n#+PROPERTY: VAR-host <host>\n"
                          "* Preconditions\n:PROPERTIES:\n:WHERE: /rpc:XXX:/tmp\n:VAR-dir: ...\n:END:\n"
                          (runbook-check-test-step "a" "ls \"$host\" \"$dir\"")
                          "** TODO Step b\n:PROPERTIES:\n:ID: b\n:END:\n"
                          "#+begin_src bash :expect contains \"TODO\" :where /rpc:<host>:/\nls\n#+end_src\n"))
                 '("line 2: error placeholder" "line 3: error placeholder" "line 3: error placeholder"
                   "b block 1: error placeholder" "b block 1: error placeholder")))
  ;; Step text and titles are not checked.
  (should-not (runbook-check-test-findings
               (concat runbook-check-test-head
                       "** TODO Fill in <host> ... XXX\n:PROPERTIES:\n:ID: a\n:END:\nTODO: the <host> ...\n"
                       "#+begin_src bash :expect contains \"ok\"\necho ok\n#+end_src\n"))))


;;; Problems status and preview report

(ert-deftest runbook-check-test-problems ()
  (should (equal (runbook-check-test-findings
                  (concat runbook-check-test-head
                          "** TODO No id\n#+begin_src bash :expect contains \"ok\"\necho ok\n#+end_src\n"
                          (runbook-check-test-step "runner" "echo ok" ":RUNNER: robot\n")
                          (runbook-check-test-step "review" "echo ok" ":REVIEW: human\n")
                          (runbook-check-test-step "where" "echo ok" ":WHERE: /rpc:$host:/\n")
                          "** TODO Call\n:PROPERTIES:\n:ID: call\n:END:\n#+CALL: nowhere()\n"
                          (runbook-check-test-step "declared" "echo ok" ":VAR-Bad: x\n")))
                 '("line 3: error problem" "runner block 1: error problem" "review: error problem"
                   "where block 1: error problem" "call block 1: error problem" "declared: error problem")))
  (let ((lines (runbook-check-test-messages
                (concat runbook-check-test-head
                        (runbook-check-test-step "review" "echo ok" ":REVIEW: human\n")
                        "** TODO Call\n:PROPERTIES:\n:ID: call\n:END:\n#+CALL: nowhere()\n"))))
    (should (member "review: error problem: :REVIEW: human: only agent reviews a step" lines))
    (should (member "call block 1: error problem: No named block nowhere in this file" lines))))

(ert-deftest runbook-check-test-matrix-problems ()
  (should (equal (runbook-check-test-findings
                  (concat runbook-check-test-head
                          (runbook-check-test-step "first" "echo ok")
                          "* Keys\n:PROPERTIES:\n:MATRIX: t\n:END:\n** Key a\n*** TODO Inspect\n:PROPERTIES:\n:ID: a-inspect\n:END:\n"
                          "#+begin_src bash :expect contains \"ok\"\necho ok\n#+end_src\n"))
                 '("line 14: error problem"))))

(ert-deftest runbook-check-test-state-is-no-finding ()
  ;; Blockers, empty slots and sensitive values kept elsewhere are state.
  (should-not (runbook-check-test-findings
               (concat runbook-check-test-head
                       ":PROPERTIES:\n:VAR-dev:\n:VAR-pin+sensitive: ••••\n:END:\n"
                       (runbook-check-test-step "find" "echo ok" nil ":extract (dev \"^\\\\(.*\\\\)\")")
                       (runbook-check-test-step "use" "echo \"$dev\" \"${#pin}\" ok")))))

(ert-deftest runbook-check-test-duplicate-id ()
  (should (equal (runbook-check-test-messages
                  (concat runbook-check-test-head
                          (runbook-check-test-step "same" "echo ok")
                          (runbook-check-test-step "same" "echo ok")))
                 '("same: error duplicate-id: the step on line 10 repeats the :ID: of the step on line 3; a step's :ID: is unique"))))


;;; Library calls

(ert-deftest runbook-check-test-library-blocks ()
  (let ((library "* Library :library:
#+name: greet
#+begin_src bash :var who=\"world\" :expect contains \"hello\"
echo \"hello $who $whom\"
#+end_src
#+name: helper
#+begin_src bash
helper() { echo \"$1 $typo\"; }
#+end_src
"))
    ;; Checked through the steps that call them; a parameter is declared.
    (should (equal (runbook-check-test-findings
                    (concat runbook-check-test-head
                            "** TODO Greet\n:PROPERTIES:\n:ID: greet\n:END:\n#+CALL: greet()\n"
                            (runbook-check-test-step "pull" "<<helper>>\nhelper ok")
                            library))
                   '("greet block 1: error undeclared-variable" "pull block 1: error undeclared-variable")))
    ;; A failed expansion is the problem; the text left is not checked.
    (should (equal (runbook-check-test-findings
                    (concat runbook-check-test-head (runbook-check-test-step "lost" "<<missing>>\necho $x")))
                   '("lost block 1: error problem")))))


;;; Warnings

(ert-deftest runbook-check-test-agnt-stub ()
  (should (equal (runbook-check-test-findings
                  (concat runbook-check-test-head
                          (runbook-check-test-step "first" "echo ok")
                          "* Later\n** AGNT Wait for the endpoint\n:PROPERTIES:\n:ID: later-stub\n:END:\n"))
                 '("later-stub: warning agnt-stub")))
  ;; A TODO step without blocks is still a problem.
  (should (equal (runbook-check-test-findings
                  (concat runbook-check-test-head "** TODO Empty\n:PROPERTIES:\n:ID: empty\n:END:\n"))
                 '("empty: error problem"))))

(ert-deftest runbook-check-test-long-block ()
  (let ((six "cat >f <<EOF\none\ntwo\n\nthree\nEOF\ncat f")
        (five "a \\\n  b\nc\n\nd"))
    (should (equal (runbook-check-test-findings
                    (concat runbook-check-test-head (runbook-check-test-step "long" (concat "echo ok\n" six))))
                   '("long block 1: warning long-block")))
    (should-not (runbook-check-test-findings
                 (concat runbook-check-test-head (runbook-check-test-step "short" (concat "echo ok\n" five)))))))

(ert-deftest runbook-check-test-long-phase ()
  (let ((steps (mapconcat (lambda (n) (runbook-check-test-step (format "s%d" n) "echo ok")) (number-sequence 1 8) "")))
    (should (equal (runbook-check-test-findings (concat runbook-check-test-head steps))
                   '("line 2: warning long-phase")))
    (should-not (runbook-check-test-findings
                 (concat runbook-check-test-head
                         (mapconcat (lambda (n) (runbook-check-test-step (format "s%d" n) "echo ok"))
                                    (number-sequence 1 7) ""))))))

(ert-deftest runbook-check-test-first-phase ()
  (let ((step (runbook-check-test-step "a" "echo ok")))
    (should (equal (runbook-check-test-findings
                    (concat "#+TODO: TODO NEXT FAIL AGNT | DONE CNCL\n* Intro\nNo steps here.\n* Deploy\n" step))
                   '("line 4: warning first-phase")))
    (dolist (heading '("* Preconditions\n" "* preconditions for the move\n" "* Check first :preconditions:\n"))
      (should-not (runbook-check-test-findings
                   (concat "#+TODO: TODO NEXT FAIL AGNT | DONE CNCL\n" heading step))))))

(ert-deftest runbook-check-test-no-expect ()
  (let ((plain "#+begin_src bash\necho changed\n#+end_src\n"))
    (should (equal (runbook-check-test-findings
                    (concat runbook-check-test-head (runbook-check-test-step "probe" "echo ok") "* Change\n"
                            "** TODO Change\n:PROPERTIES:\n:ID: change\n:END:\n"
                            "#+begin_src bash :expect contains \"x\"\necho x\n#+end_src\n" plain))
                   '("change block 2: warning no-expect")))
    ;; Manual and input steps, Preconditions, which change nothing, and a
    ;; last block :extract judges are excepted.
    (should-not (runbook-check-test-findings
                 (concat "#+TODO: TODO NEXT FAIL AGNT | DONE CNCL\n#+PROPERTY: VAR-x\n* Preconditions\n"
                         "** TODO Probe\n:PROPERTIES:\n:ID: probe\n:END:\n" plain
                         "* Change\n"
                         "** TODO By hand\n:PROPERTIES:\n:ID: by-hand\n:RUNNER: manual\n:END:\n" plain
                         "** TODO Ask\n:PROPERTIES:\n:ID: ask\n:INPUT: x\n:END:\n"
                         "** TODO Extract\n:PROPERTIES:\n:ID: extract\n:END:\n"
                         "#+begin_src bash :extract (x \"^\\\\(.*\\\\)$\")\necho x\n#+end_src\n")))))

(ert-deftest runbook-check-test-manual-commands ()
  (let ((manual ":RUNNER: manual\n"))
    (should (equal (runbook-check-test-findings
                    (concat runbook-check-test-head
                            (runbook-check-test-step "two" "systemctl stop app\nsystemctl start app" manual)
                            (runbook-check-test-step "three" "a; b & c" manual)))
                   '("two block 1: warning manual-commands" "three block 1: warning manual-commands")))
    ;; One pipeline, list, continuation, compound command or heredoc is one command.
    (dolist (command '("a && b || c" "a |\n  b" "a \\\n  b" "if a; then\n  b\n  c\nfi"
                       "for f in x y; do\n  echo $f\ndone" "( cd /; ls )" "{ a; b; }"
                       "cat <<EOF\nx\ny\nEOF" "case $1 in\n a) b ;;\n *) c ;;\nesac"))
      (should-not (runbook-check-test-findings
                   (concat runbook-check-test-head (runbook-check-test-step "one" command manual)))))
    ;; Only a manual step's copy runs without errexit.
    (should-not (runbook-check-test-findings
                 (concat runbook-check-test-head (runbook-check-test-step "auto" "a\nb"))))))


;;; :nocheck

(ert-deftest runbook-check-test-nocheck ()
  (let ((command "ssh web1 'ls $x'\nb\nc\nd\ne\nf\necho $typo"))
    (should (equal (runbook-check-test-findings
                    (concat runbook-check-test-head (runbook-check-test-step "a" command ":RUNNER: manual\n")))
                   '("a block 1: warning long-block" "a block 1: warning manual-commands"
                     "a block 1: warning quoted-variable" "a block 1: error undeclared-variable")))
    ;; Warnings go, errors stay.
    (should (equal (runbook-check-test-findings
                    (concat runbook-check-test-head
                            (runbook-check-test-step "a" command ":RUNNER: manual\n"
                                                     ":nocheck quoted-variable,long-block manual-commands")))
                   '("a block 1: error undeclared-variable")))
    (should (equal (runbook-check-test-findings
                    (concat runbook-check-test-head
                            (runbook-check-test-step "a" "echo ok" nil ":nocheck undeclared-variable,nonsense")))
                   '("a block 1: error bad-nocheck" "a block 1: error bad-nocheck"))))
  ;; no-expect is silenced by the step's last block.
  (should-not (runbook-check-test-findings
               (concat runbook-check-test-head (runbook-check-test-step "probe" "echo ok") "* Change\n"
                       "** TODO Change\n:PROPERTIES:\n:ID: change\n:END:\n"
                       "#+begin_src bash :expect contains \"x\" :nocheck no-expect\necho x\n#+end_src\n"
                       "#+begin_src bash :nocheck no-expect\necho changed\n#+end_src\n"))))


;;; The command

(ert-deftest runbook-check-test-output-and-exit-status ()
  (let ((bad (concat runbook-check-test-head (runbook-check-test-step "a" "echo $typo ok" ":RUNNER: manual\n")
                     "* Keys\n:PROPERTIES:\n:MATRIX: t\n:END:\n** Key b\n:PROPERTIES:\n:ID: b\n:END:\n"
                     "*** TODO Inspect\n:PROPERTIES:\n:ID: b-inspect\n:END:\n"
                     "#+begin_src bash :expect contains \"ok\"\necho ok\nb\nc\nd\ne\nf\n#+end_src\n"))
        (warned (concat runbook-check-test-head (runbook-check-test-step "a" "a\nb\nc\nd\ne\nf"))))
    (should (equal (runbook-check-test-run bad)
                   (cons "a block 1: error undeclared-variable: $typo is no runbook variable in scope, nor sl_*, nor assigned earlier in the block: the shell would get it unset
b-inspect@b block 1: warning long-block: 6 lines, more than 5: split it into blocks, or move a long prefix into the library
" 1)))
    (let ((json (json-parse-string (car (runbook-check-test-run bad "--json"))
                                   :object-type 'alist :array-type 'list :null-object nil)))
      (should (equal (alist-get 'errors json) 1))
      (should (equal (alist-get 'warnings json) 1))
      (should (equal (alist-get 'findings json)
                     '(((id . "a") (row) (block . 1) (line . 9) (level . "error") (code . "undeclared-variable")
                        (message . "$typo is no runbook variable in scope, nor sl_*, nor assigned earlier in the block: the shell would get it unset"))
                       ((id . "b-inspect") (row . "b") (block . 1) (line . 23) (level . "warning") (code . "long-block")
                        (message . "6 lines, more than 5: split it into blocks, or move a long prefix into the library"))))))
    (should (equal (cdr (runbook-check-test-run bad "--json")) 1))
    ;; Warnings alone exit 0.
    (should (equal (cdr (runbook-check-test-run warned)) 0))
    (should (equal (runbook-check-test-run (concat runbook-check-test-head (runbook-check-test-step "a" "echo ok")) "--json")
                   (cons "{\"errors\":0,\"warnings\":0,\"findings\":[]}\n" 0))))
  (should-error (runbook-cli-run '("check")) :type 'runbook-cli-usage)
  (should-error (runbook-cli-run '("check" "a" "b")) :type 'runbook-cli-usage)
  (should-error (runbook-cli-run '("check" "/nonexistent/book.org"))))


;;; The examples

(defun runbook-check-test-example (name &rest args)
  "Run `runbook check' with ARGS on the example NAME."
  (let ((runbook-on-emacs-host nil))
    (runbook-cli-run (append (list "check" (expand-file-name (concat "examples/" name) runbook-check-test-directory))
                             args))))

(ert-deftest runbook-check-test-examples-have-no-errors ()
  (dolist (name '("demo.org" "sl-335-demo.org" "sl-336-demo.org" "sl-337-demo.org"))
    (should (equal (cons name (cdr (runbook-check-test-example name))) (cons name 0)))
    (should-not (string-match-p ": error " (car (runbook-check-test-example name))))))

(ert-deftest runbook-check-test-sl-391-demo ()
  (should (equal (runbook-check-test-example "sl-391-bad.org")
                 (cons "check-dev block 1: error undeclared-variable: $devv is no runbook variable in scope, nor sl_*, nor assigned earlier in the block: the shell would get it unset
check-home block 1: warning quoted-variable: $app_home in single quotes is left to whatever runs that text, a remote shell perhaps: it is no runbook variable, nor assigned in the block
copy-build block 1: error placeholder: placeholder <host> in the command; use a runbook variable
copy-build: error duplicate-id: the step on line 52 repeats the :ID: of the step on line 43; a step's :ID: is unique
render-config block 1: warning long-block: 9 lines, more than 5: split it into blocks, or move a long prefix into the library
write-config block 1: warning no-expect: the step's last block has no :expect: a step that changes something ends with a check
" 1)))
  (let ((json (json-parse-string (car (runbook-check-test-example "sl-391-bad.org" "--json"))
                                 :object-type 'alist :array-type 'list :null-object nil)))
    (should (equal (alist-get 'errors json) 3))
    (should (equal (alist-get 'warnings json) 3))
    (should (equal (mapcar (lambda (finding) (list (alist-get 'id finding) (alist-get 'code finding)
                                                   (alist-get 'line finding)))
                           (alist-get 'findings json))
                   '(("check-dev" "undeclared-variable" 25) ("check-home" "quoted-variable" 34)
                     ("copy-build" "placeholder" 48) ("copy-build" "duplicate-id" 52)
                     ("render-config" "long-block" 66) ("write-config" "no-expect" 83))))))

(provide 'runbook-check-tests)
;;; runbook-check-tests.el ends here
