;;; runbook-ghostel-tests.el --- Runs in real ghostel terminals -*- lexical-binding: t; -*-

;;; Commentary:

;; These start real processes in ghostel terminals, so they need the
;; ghostel native module and a pty.  They are skipped when ghostel is
;; missing.

;;; Code:

(require 'ert)
(require 'runbook)
(require 'runbook-tests)
(require 'ghostel-compile nil t)
(require 'runbook-ghostel nil t)

(defun runbook-ghostel-test-wait (file id)
  "Wait until step ID of FILE stops running, at most 20 seconds."
  (let ((deadline (time-add (current-time) 20)))
    (while (and (runbook--live-run file id)
                (time-less-p (current-time) deadline))
      (accept-process-output nil 0.05))
    (should-not (runbook--live-run file id))))

(defmacro runbook-ghostel-test-with-book (content &rest body)
  "Like `runbook-test-with-book' with the ghostel runner, skipped without it."
  (declare (indent 1) (debug t))
  `(progn
     (skip-unless (featurep 'runbook-ghostel))
     (runbook-test-with-book ,content
       (let ((runbook-run-function #'runbook-ghostel-run))
         (unwind-protect (progn ,@body)
           (dolist (buffer (buffer-list))
             (when (equal (buffer-name buffer) runbook-buffer-name)
               (let ((kill-buffer-query-functions nil))
                 (kill-buffer buffer)))))))))

(defconst runbook-ghostel-test-book "\
* TODO Passes
:PROPERTIES:
:ID: passes
:END:
#+begin_src bash :expect contains \"in bash\"
printf '\\033[1min bash\\033[0m from %s\\n' \"$PWD\"
#+end_src
* TODO Fails
:PROPERTIES:
:ID: fails
:END:
#+begin_src sh
echo about to fail; exit 3
#+end_src
* TODO Reads input
:PROPERTIES:
:ID: reads
:END:
#+begin_src bash :expect contains \"got abc\"
read -r -p 'value: ' value; echo \"got $value\"
#+end_src
")

(defun runbook-ghostel-test-footer ()
  "Return the last line of the runbook terminal."
  (with-current-buffer runbook-buffer-name
    (save-excursion
      (goto-char (point-max))
      (skip-chars-backward "\n")
      (buffer-substring-no-properties (line-beginning-position) (point)))))

(ert-deftest runbook-ghostel-test-success-keeps-terminal-with-footer ()
  (runbook-ghostel-test-with-book runbook-ghostel-test-book
    (runbook--start (current-buffer) (runbook-resolve-step "passes" nil t))
    (should (get-buffer-process runbook-buffer-name))
    (runbook-ghostel-test-wait (runbook--file-key) "passes")
    (should (equal (runbook-test-status "passes") "DONE"))
    (should (equal (runbook-test-property "passes" "EXIT") "0"))
    (should (equal (runbook-test-property "passes" "VERDICT") "pass"))
    (should (equal (runbook-ghostel-test-footer)
                   "DONE · exit 0 · expect pass  —  n: next step, q: close"))
    (with-current-buffer runbook-buffer-name
      (should runbook-terminal-mode))
    (let ((disk (runbook-test-disk-text file)))
      (should (string-match-p (concat "^: in bash from " (regexp-quote (directory-file-name dir)) "$")
                              disk)))
    ;; Logs keep the output without terminal escapes too.
    (let ((log (runbook-test-disk-text (expand-file-name "book.d/passes.log" dir))))
      (should (string-match-p "^in bash from " log))
      (should-not (string-match-p "\e\\[1m" log)))))

(ert-deftest runbook-ghostel-test-failure-keeps-terminal ()
  (runbook-ghostel-test-with-book runbook-ghostel-test-book
    (runbook--start (current-buffer) (runbook-resolve-step "fails" nil t))
    (runbook-ghostel-test-wait (runbook--file-key) "fails")
    (should (equal (runbook-test-status "fails") "FAIL"))
    (should (equal (runbook-test-property "fails" "EXIT") "3"))
    (should (equal (runbook-ghostel-test-footer)
                   "FAIL · exit 3  —  n: next step, q: close"))
    (should (string-match-p "^: about to fail$" (runbook-test-disk-text file)))))

(ert-deftest runbook-ghostel-test-terminal-takes-input ()
  (runbook-ghostel-test-with-book runbook-ghostel-test-book
    (runbook--start (current-buffer) (runbook-resolve-step "reads" nil t))
    (let ((process (get-buffer-process runbook-buffer-name)))
      (should (process-live-p process))
      (process-send-string process "abc\r"))
    (runbook-ghostel-test-wait (runbook--file-key) "reads")
    (should (equal (runbook-test-status "reads") "DONE"))
    (should (string-match-p "got abc$" (runbook-test-disk-text file)))))

(ert-deftest runbook-ghostel-test-killed-terminal-fails-step ()
  (runbook-ghostel-test-with-book "\
* TODO Sleeps
:PROPERTIES:
:ID: sleeps
:END:
#+begin_src sh
sleep 30
#+end_src
"
    (runbook--start (current-buffer) (runbook-resolve-step "sleeps" nil t))
    (let ((kill-buffer-query-functions nil))
      (save-current-buffer (kill-buffer runbook-buffer-name)))
    (runbook-ghostel-test-wait (runbook--file-key) "sleeps")
    (should (equal (runbook-test-status "sleeps") "FAIL"))
    (should (> (string-to-number (runbook-test-property "sleeps" "EXIT")) 128))))

(defconst runbook-ghostel-test-multi-book "\
* TODO Stops at a failing pipe
:PROPERTIES:
:ID: pipe
:END:
#+begin_src bash
echo one
#+end_src
#+begin_src bash
false | true
echo after-pipe
#+end_src
#+begin_src sh
echo three
#+end_src
* TODO Stops at a failed expect
:PROPERTIES:
:ID: expect
:END:
#+begin_src sh :expect contains \"ready\"
echo waiting
#+end_src
#+begin_src sh
echo second
#+end_src
* TODO Errexit off and defaults
:PROPERTIES:
:ID: errexit-off
:END:
#+begin_src sh :errexit no
false
echo survived
#+end_src
#+begin_src bash
echo \"unset is ${RUNBOOK_TEST_UNSET:-fine}\"
#+end_src
* TODO Unset variable
:PROPERTIES:
:ID: unset
:END:
#+begin_src bash
echo \"$RUNBOOK_TEST_UNSET\"
echo not-reached
#+end_src
")

(ert-deftest runbook-ghostel-test-whole-step-stops-at-failing-block ()
  (runbook-ghostel-test-with-book runbook-ghostel-test-multi-book
    (runbook--start (current-buffer) (runbook-resolve-step "pipe" nil t))
    (runbook-ghostel-test-wait (runbook--file-key) "pipe")
    (should (equal (runbook-test-status "pipe") "FAIL"))
    (should (equal (runbook-test-block-states "pipe") "DONE FAIL TODO"))
    (should (equal (runbook-test-property "pipe" "EXIT") "1"))
    (should (equal (runbook-test-block-results "pipe" 1) ": one\n"))
    (should-not (runbook-test-block-results "pipe" 3))
    (should (equal (runbook-test-block-results "pipe" 2) ""))
    (should (string-prefix-p "FAIL · exit 1" (runbook-ghostel-test-footer)))))

(ert-deftest runbook-ghostel-test-failed-expect-stops-the-run ()
  (runbook-ghostel-test-with-book runbook-ghostel-test-multi-book
    (runbook--start (current-buffer) (runbook-resolve-step "expect" nil t))
    (runbook-ghostel-test-wait (runbook--file-key) "expect")
    (should (equal (runbook-test-status "expect") "FAIL"))
    (should (equal (runbook-test-block-states "expect") "FAIL TODO"))
    (should (equal (runbook-test-property "expect" "VERDICT") "fail: block 1: missing \"ready\""))
    (should (equal (runbook-test-block-results "expect" 1) ": waiting\n"))
    (should-not (runbook-test-block-results "expect" 2))))

(ert-deftest runbook-ghostel-test-errexit-off-and-all-blocks-pass ()
  (runbook-ghostel-test-with-book runbook-ghostel-test-multi-book
    (runbook--start (current-buffer) (runbook-resolve-step "errexit-off" nil t))
    (runbook-ghostel-test-wait (runbook--file-key) "errexit-off")
    (should (equal (runbook-test-status "errexit-off") "DONE"))
    (should (equal (runbook-test-block-results "errexit-off" 1) ": survived\n"))
    (should (equal (runbook-test-block-results "errexit-off" 2) ": unset is fine\n"))
    (should (string-prefix-p "DONE · exit 0" (runbook-ghostel-test-footer)))))

(ert-deftest runbook-ghostel-test-unset-variable-fails ()
  (runbook-ghostel-test-with-book runbook-ghostel-test-multi-book
    (runbook--start (current-buffer) (runbook-resolve-step "unset" nil t))
    (runbook-ghostel-test-wait (runbook--file-key) "unset")
    (should (equal (runbook-test-status "unset") "FAIL"))
    (should-not (string-match-p "^: not-reached" (runbook-test-disk-text file)))))

(defconst runbook-ghostel-test-demo
  (expand-file-name "../examples/demo.org"
                    (file-name-directory (or load-file-name buffer-file-name)))
  "The example runbook.")

(ert-deftest runbook-ghostel-test-demo-input-and-noweb-steps ()
  (runbook-ghostel-test-with-book (with-temp-buffer
                                    (insert-file-contents runbook-ghostel-test-demo)
                                    (buffer-string))
    (runbook--start (current-buffer) (runbook-resolve-step "enter-passphrase" nil t))
    (process-send-string (get-buffer-process runbook-buffer-name) "abc\r")
    (runbook-ghostel-test-wait (runbook--file-key) "enter-passphrase")
    (should (equal (runbook-test-status "enter-passphrase") "DONE"))
    (should-not (string-match-p "abc" (runbook-test-disk-text file)))
    (runbook--start (current-buffer) (runbook-resolve-step "check-host" nil t))
    (runbook-ghostel-test-wait (runbook--file-key) "check-host")
    (should (equal (runbook-test-status "check-host") "DONE"))
    (should (string-match-p (concat "^: running on .* in " (regexp-quote (directory-file-name dir)) "$")
                            (runbook-test-disk-text file)))))

(ert-deftest runbook-ghostel-test-demo-several-blocks ()
  (runbook-ghostel-test-with-book (with-temp-buffer
                                    (insert-file-contents runbook-ghostel-test-demo)
                                    (buffer-string))
    (dolist (id '("enter-passphrase" "check-host"))
      (goto-char (runbook-find-step id))
      (runbook--set-status "CNCL"))
    (runbook--start (current-buffer) (runbook-resolve-step "prepare" nil t))
    (runbook-ghostel-test-wait (runbook--file-key) "prepare")
    (should (equal (runbook-test-status "prepare") "FAIL"))
    (should (equal (runbook-test-block-states "prepare") "DONE FAIL TODO"))
    (should (equal (runbook-test-block-results "prepare" 2) ""))
    (goto-char (point-min))
    (search-forward "state=\"not yet\"")
    (replace-match "state=\"ready\"")
    (save-buffer)
    (runbook--start (current-buffer) (runbook-resolve-step "prepare" nil t))
    (runbook-ghostel-test-wait (runbook--file-key) "prepare")
    (should (equal (runbook-test-status "prepare") "DONE"))
    (should (equal (runbook-test-property "prepare" "ATTEMPTS") "2"))
    (should (equal (runbook-test-block-results "prepare" 2) ": state is ready\n"))
    (should (file-exists-p (expand-file-name "book.d/prepare.1.log" dir)))))

(ert-deftest runbook-ghostel-test-terminal-replaces-preview-in-its-window ()
  (runbook-ghostel-test-with-book runbook-ghostel-test-book
    (let ((book (current-buffer)))
      (runbook-test-preview "passes")
      (let ((window (get-buffer-window runbook-buffer-name)))
        (should window)
        (with-current-buffer runbook-buffer-name
          (should (derived-mode-p 'runbook-preview-mode))
          (runbook-preview-run))
        (should (eq (get-buffer-window runbook-buffer-name) window))
        (with-current-buffer runbook-buffer-name
          (should (derived-mode-p 'ghostel-mode)))
        (set-buffer book)
        (runbook-test-goto-block "fails")
        (should (equal (cadr (should-error (runbook-preview) :type 'user-error))
                       "Step passes is still running"))
        (runbook-ghostel-test-wait (runbook--file-key) "passes")
        ;; The next preview takes the finished terminal's place.
        (save-current-buffer (runbook-preview))
        (should (eq (get-buffer-window runbook-buffer-name) window))
        (with-current-buffer runbook-buffer-name
          (should (derived-mode-p 'runbook-preview-mode))
          (should (string-match-p "^fails — Fails" (buffer-string))))))))

(ert-deftest runbook-ghostel-test-display-follows-alist-and-focus-moves ()
  (runbook-ghostel-test-with-book runbook-ghostel-test-book
    (runbook-test-with-windows
      (let ((display-buffer-alist
             '(("\\`\\*runbook\\*\\'"
                (display-buffer-reuse-window runbook-test-display-in-other-window)
                (reusable-frames . visible))))
            (runbook-test-displays nil)
            (book (current-buffer)))
        (runbook-test-goto-block "passes")
        ;; Shown on another frame, the preview leaves the focus here.
        (runbook-test-as-if-other-frame
          (runbook-preview))
        (should (eq (selected-window) book-window))
        (should (eq (window-buffer other-window) (get-buffer runbook-buffer-name)))
        ;; RET in the runbook runs the previewed step.
        (call-interactively (key-binding (kbd "RET")))
        ;; The terminal took the preview's window, and has the focus.
        (should (eq (selected-window) other-window))
        (should (eq (window-buffer other-window) (get-buffer runbook-buffer-name)))
        (with-current-buffer runbook-buffer-name
          (should (derived-mode-p 'ghostel-mode)))
        (should (= (length (window-list)) 2))
        ;; Nothing bound an overriding action around any display.
        (should (cl-every (lambda (display) (equal (nth 1 display) '(nil)))
                          runbook-test-displays))
        (runbook-ghostel-test-wait (with-current-buffer book (runbook--file-key)) "passes")
        ;; When the run ends nothing moves.
        (should (eq (selected-window) other-window))
        (should (equal (with-current-buffer book (runbook-test-status "passes")) "DONE"))))))

(ert-deftest runbook-ghostel-test-colours-and-plain-logs ()
  (runbook-ghostel-test-with-book "\
* TODO Colours
:PROPERTIES:
:ID: colours
:END:
#+begin_src bash
echo \"no_color=${NO_COLOR-unset} clicolor=${CLICOLOR-unset} term=$TERM\"
printf '\\033[31mred\\033[0m\\n'
#+end_src
"
    (runbook--start (current-buffer) (runbook-resolve-step "colours"))
    (runbook-ghostel-test-wait (runbook--file-key) "colours")
    (should (equal (runbook-test-status "colours") "DONE"))
    (let ((results (runbook-test-block-results "colours" 1))
          (log (runbook-test-disk-text (expand-file-name "book.d/colours.log" dir))))
      (should (string-match-p "^: no_color=unset clicolor=unset term=\\([^ \n]+\\)$" results))
      ;; The terminal's TERM stays, for interactive programs.
      (should-not (string-match-p "term=dumb\\|term=$" results))
      (should (string-match-p "^red$" log))
      (should-not (string-match-p "\e" log)))))

(defconst runbook-ghostel-test-capture-book "\
* TODO Coloured
:PROPERTIES:
:ID: coloured
:END:
#+begin_src bash :expect contains \"red plain\"
printf '\\033[31mred\\033[0m plain\\n'
printf '\\033[1;38;5;208mbold orange\\033[0m\\n'
#+end_src
* TODO Progress
:PROPERTIES:
:ID: progress
:END:
#+begin_src bash
for i in 1 2 3; do printf '\\rprogress %d/3' \"$i\"; sleep 0.05; done; printf '\\n'
#+end_src
* TODO Cursor moves
:PROPERTIES:
:ID: cursor
:END:
#+begin_src bash
printf 'one\\ntwo\\n\\033[1Aanother\\nab\\bc\\n'
#+end_src
* TODO Several blocks
:PROPERTIES:
:ID: several
:END:
#+begin_src bash
printf '\\033[32mfirst\\033[0m\\n'
#+end_src
#+begin_src bash
printf 'second\\n'
#+end_src
* TODO Masked
:PROPERTIES:
:ID: masked
:VAR-pin+sensitive: 4711-secret
:END:
#+begin_src bash
printf 'pin=\\033[1m%s\\033[0m\\n' \"$pin\"
#+end_src
* TODO Long line
:PROPERTIES:
:ID: long
:END:
#+begin_src bash
printf '%0300d\\n' 0 | tr 0 x
#+end_src
* TODO Many lines
:PROPERTIES:
:ID: many
:END:
#+begin_src bash
seq 1 100
#+end_src
* TODO Cut off
:PROPERTIES:
:ID: cut
:END:
#+begin_src bash
echo partial; kill -KILL \"$PPID\"
#+end_src
")

(defun runbook-ghostel-test-run-captured (id)
  "Run step ID of the capture book; return its first block's results."
  (runbook--start (current-buffer) (runbook-resolve-step id nil t))
  (runbook-ghostel-test-wait (runbook--file-key) id)
  (runbook-test-block-results id 1))

(ert-deftest runbook-ghostel-test-captures-coloured-output-as-text ()
  (runbook-ghostel-test-with-book runbook-ghostel-test-capture-book
    (should (equal (runbook-ghostel-test-run-captured "coloured") ": red plain\n: bold orange\n"))
    ;; The :expect looked at the same text.
    (should (equal (runbook-test-status "coloured") "DONE"))
    (should (equal (runbook-test-property "coloured" "VERDICT") "pass"))
    (let ((log (runbook-test-disk-text (expand-file-name "book.d/coloured.log" dir))))
      (should (string-match-p "^red plain\nbold orange\n\\'" log))
      (should-not (string-search "\e" log)))))

(ert-deftest runbook-ghostel-test-captures-the-last-progress-line ()
  (runbook-ghostel-test-with-book runbook-ghostel-test-capture-book
    (should (equal (runbook-ghostel-test-run-captured "progress") ": progress 3/3\n"))))

(ert-deftest runbook-ghostel-test-captures-rows-as-redrawn ()
  (runbook-ghostel-test-with-book runbook-ghostel-test-capture-book
    (should (equal (runbook-ghostel-test-run-captured "cursor") ": one\n: another\n: ac\n"))))

(ert-deftest runbook-ghostel-test-captures-each-block-apart ()
  (runbook-ghostel-test-with-book runbook-ghostel-test-capture-book
    (should (equal (runbook-ghostel-test-run-captured "several") ": first\n"))
    (should (equal (runbook-test-block-states "several") "DONE DONE"))
    (should (equal (runbook-test-block-results "several" 2) ": second\n"))))

(ert-deftest runbook-ghostel-test-captured-output-is-masked ()
  (runbook-ghostel-test-with-book runbook-ghostel-test-capture-book
    (should (equal (runbook-ghostel-test-run-captured "masked") ": pin=••••\n"))
    (should-not (string-search "4711-secret"
                               (runbook-test-disk-text (expand-file-name "book.d/masked.log" dir))))))

(ert-deftest runbook-ghostel-test-captured-long-line-is-one-line ()
  (runbook-ghostel-test-with-book runbook-ghostel-test-capture-book
    (should (equal (runbook-ghostel-test-run-captured "long")
                   (concat ": " (make-string 300 ?x) "\n")))))

(ert-deftest runbook-ghostel-test-captures-output-past-the-screen ()
  (runbook-ghostel-test-with-book runbook-ghostel-test-capture-book
    (runbook-ghostel-test-run-captured "many")
    (should (equal (runbook-test-status "many") "DONE"))
    (should (string-search "[... 80 earlier lines in book.d/many.log]\n81\n"
                           (runbook-test-disk-text file)))
    (should (string-suffix-p (concat "\n# output:\n"
                                     (mapconcat (lambda (n) (format "%d\n" n)) (number-sequence 1 100) ""))
                             (runbook-test-disk-text (expand-file-name "book.d/many.log" dir))))))

(ert-deftest runbook-ghostel-test-captures-block-cut-off ()
  (runbook-ghostel-test-with-book runbook-ghostel-test-capture-book
    (should (equal (runbook-ghostel-test-run-captured "cut") ": partial\n"))
    (should (equal (runbook-test-status "cut") "FAIL"))
    ;; Not the footer `ghostel-compile' writes when the command ends.
    (should-not (string-search "Compilation"
                               (runbook-test-disk-text (expand-file-name "book.d/cut.log" dir))))))

(defconst runbook-ghostel-test-vars-book "\
* Phase
:PROPERTIES:
:VAR-greeting: it's \"quoted\" $HOME
:VAR-pin+sensitive: 4711-secret
:END:
** TODO Uses variables
:PROPERTIES:
:ID: uses
:END:
#+begin_src bash :expect contains \"greeting=it's \\\"quoted\\\" $HOME\"
printf 'greeting=%s\\n' \"$greeting\"
printf 'pin is %s, %d long; exported: %s; vars: %s\\n' \"$pin\" \"${#pin}\" \"$(env | grep -c '^pin=' || true)\" \"${RUNBOOK_VARS-unset}\"
#+end_src
")

(ert-deftest runbook-ghostel-test-variables-reach-the-shell-masked ()
  (runbook-ghostel-test-with-book runbook-ghostel-test-vars-book
    (runbook--start (current-buffer) (runbook-resolve-step "uses"))
    (runbook-ghostel-test-wait (runbook--file-key) "uses")
    (should (equal (runbook-test-status "uses") "DONE"))
    ;; The shell got the real values as plain variables, quoted as written.
    (should (equal (runbook-test-block-results "uses" 1)
                   ": greeting=it's \"quoted\" $HOME\n: pin is ••••, 11 long; exported: 0; vars: unset\n"))
    ;; The terminal shows the assignments with the sensitive value masked;
    ;; the secret is there only where the command itself printed it.
    (with-current-buffer runbook-buffer-name
      (let ((text (buffer-substring-no-properties (point-min) (point-max))))
        (should (string-match-p "^    greeting=it\\\\'s\\\\ \\\\\"quoted\\\\\"\\\\ \\\\\\$HOME$" text))
        (should (string-match-p "^    pin=••••$" text))
        (should (= 1 (cl-count-if (lambda (line) (string-search "4711-secret" line))
                                  (split-string text "\n"))))))
    (let ((log (runbook-test-disk-text (expand-file-name "book.d/uses.log" dir))))
      (should (string-match-p "^#   pin=••••$" log))
      (should (string-match-p "^pin is ••••, 11 long" log))
      (should-not (string-search "4711-secret" log)))
    ;; In the file the value is only where the author wrote it.
    (should (= 1 (cl-count-if (lambda (line) (string-search "4711-secret" line))
                              (split-string (runbook-test-disk-text file) "\n"))))))

(defun runbook-ghostel-test-mock-tramp ()
  "Define the TRAMP method mock: a shell on this host, as if it were remote."
  (require 'tramp)
  (add-to-list 'tramp-methods
               `("mock"
                 (tramp-login-program ,tramp-default-remote-shell)
                 (tramp-login-args (("-i")))
                 (tramp-remote-shell ,tramp-default-remote-shell)
                 (tramp-remote-shell-args ("-c"))
                 (tramp-tmpdir ,(directory-file-name temporary-file-directory))
                 (tramp-connection-timeout 10)))
  (add-to-list 'tramp-default-host-alist `("\\`mock\\'" nil ,(system-name)))
  (add-to-list 'tramp-remote-path 'tramp-own-remote-path))

(ert-deftest runbook-ghostel-test-where-runs-over-tramp ()
  (runbook-ghostel-test-mock-tramp)
  (let ((tramp-verbose 0))
    (runbook-ghostel-test-with-book "\
#+PROPERTY: WHERE /mock::REMOTE
* TODO On the other host
:PROPERTIES:
:ID: remote
:VAR-x: a b
:END:
#+begin_src bash :expect contains \"remote ok\"
printf 'remote ok in %s, x=%s\\n' \"$PWD\" \"$x\"
read -r -p 'answer: ' answer; echo \"answer=$answer\"
#+end_src
"
      (let ((remote (expand-file-name "remote" dir))
            (drivers (lambda () (directory-files temporary-file-directory nil "\\`runbook-driver-"))))
        (make-directory remote)
        (runbook-test-replace-in-book "REMOTE" remote)
        (let ((before (funcall drivers))
              (where (plist-get (runbook-resolve-step "remote") :where)))
          (should (equal (plist-get where :directory) (concat "/mock::" remote)))
          (runbook--start (current-buffer) (runbook-resolve-step "remote"))
          (with-current-buffer runbook-buffer-name
            (should (file-remote-p default-directory)))
          (let ((deadline (time-add (current-time) 10)))
            (while (and (not (with-current-buffer runbook-buffer-name
                               (string-search "answer:" (buffer-string))))
                        (time-less-p (current-time) deadline))
              (accept-process-output nil 0.05)))
          (process-send-string (get-buffer-process runbook-buffer-name) "yes\r")
          (runbook-ghostel-test-wait (runbook--file-key) "remote")
          (should (equal (runbook-test-status "remote") "DONE"))
          (let ((results (runbook-test-block-results "remote" 1)))
            (should (string-prefix-p (format ": remote ok in %s, x=a b\n" remote) results))
            (should (string-match-p "^: answer=yes$" results)))
          ;; The driver removed itself.
          (should (equal (funcall drivers) before)))))))

(defconst runbook-ghostel-test-matrix-demo
  (expand-file-name "../examples/sl-336-demo.org" (file-name-directory (or load-file-name buffer-file-name))))

(ert-deftest runbook-ghostel-test-matrix-demo-full-retry ()
  ;; Drive the UI commands programmatically; each command still runs in a real pty.
  (runbook-ghostel-test-with-book (runbook-test-disk-text runbook-ghostel-test-matrix-demo)
    (cl-labels ((execute (id)
                  (goto-char (runbook-find-step id))
                  (save-current-buffer (org-ctrl-c-ctrl-c))
                  (with-current-buffer runbook-buffer-name (runbook-preview-run))
                  (runbook-ghostel-test-wait file id))
                (grid () (save-excursion
                           (goto-char (point-min)) (search-forward "#+begin: runbook-grid")
                           (buffer-substring-no-properties (point) (progn (search-forward "#+end:") (point))))))
      (dolist (row '("fixed" "backup" "keychain" "usb-c"))
        (dolist (task '("identify" "record" "check"))
          (let ((id (concat row "-" task)))
            (execute id)
            (should (equal (runbook-test-status id) (if (equal id "backup-check") "FAIL" "DONE"))))))
      (should (= (how-many "\\[DONE\\]" (save-excursion (goto-char (point-min)) (search-forward "#+begin: runbook-grid"))
                           (save-excursion (goto-char (point-min)) (search-forward "#+end:"))) 11))
      (should (string-search "[[runbook-step:backup-check][FAIL]]" (grid)))
      (should (equal (plist-get (runbook-resolve-step "finish") :blocked-by) '("backup-check (FAIL)")))
      (let* ((log (runbook-log-file file "backup-check@backup"))
             (old (runbook-test-disk-text log))
             (peer-log (runbook-test-disk-text (runbook-log-file file "fixed-check@fixed"))))
        (should (string-search "# exit 1" old))
        (should (string-search "#   label=$(cat" old))
        (runbook-test-replace-in-book "test \"$key\" != hsm-security-a" "test -n \"$key\"")
        (should (equal (runbook-test-status "fixed-check") "DONE"))
        (execute "backup-check")
        (should-not (string-search "[FAIL]" (grid)))
        (should (string-search "[[runbook-step:backup-check][DONE]]" (grid)))
        (should (equal (runbook-test-property "backup-check" "ATTEMPTS") "2"))
        (should (equal (runbook-test-property "fixed-check" "ATTEMPTS") "1"))
        (should (equal old (runbook-test-disk-text (runbook-log-file file "backup-check@backup" 1))))
        (should (equal peer-log (runbook-test-disk-text (runbook-log-file file "fixed-check@fixed"))))
        (should (string-search "#   test -n \"$key\"" (runbook-test-disk-text log)))
        (should (equal (runbook-test-block-results "backup-check" 1) ": verified hsm-security-a\n")))
      (execute "finish")
      (should (equal (runbook-test-status "finish") "DONE")))))

(provide 'runbook-ghostel-tests)
;;; runbook-ghostel-tests.el ends here
