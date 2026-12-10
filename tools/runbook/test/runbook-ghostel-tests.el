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
             (when (string-prefix-p "*runbook " (buffer-name buffer))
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

(ert-deftest runbook-ghostel-test-success-closes-terminal ()
  (runbook-ghostel-test-with-book runbook-ghostel-test-book
    (runbook--start (current-buffer) (runbook-resolve-step "passes"))
    (should (get-buffer "*runbook passes*"))
    (runbook-ghostel-test-wait (runbook--file-key) "passes")
    (should (equal (runbook-test-status "passes") "DONE"))
    (should (equal (runbook-test-property "passes" "EXIT") "0"))
    (should (equal (runbook-test-property "passes" "VERDICT") "pass"))
    (should-not (get-buffer "*runbook passes*"))
    (let ((disk (runbook-test-disk-text file)))
      (should (string-match-p (concat "^: in bash from " (regexp-quote (directory-file-name dir)) "$")
                              disk)))
    (should (string-match-p "\e\\[1min bash"
                            (runbook-test-disk-text (expand-file-name "book.d/passes.log" dir))))))

(ert-deftest runbook-ghostel-test-failure-keeps-terminal ()
  (runbook-ghostel-test-with-book runbook-ghostel-test-book
    (runbook--start (current-buffer) (runbook-resolve-step "fails"))
    (runbook-ghostel-test-wait (runbook--file-key) "fails")
    (should (equal (runbook-test-status "fails") "FAIL"))
    (should (equal (runbook-test-property "fails" "EXIT") "3"))
    (should (get-buffer "*runbook fails*"))
    (should (string-match-p "^: about to fail$" (runbook-test-disk-text file)))))

(ert-deftest runbook-ghostel-test-terminal-takes-input ()
  (runbook-ghostel-test-with-book runbook-ghostel-test-book
    (runbook--start (current-buffer) (runbook-resolve-step "reads"))
    (let ((process (get-buffer-process "*runbook reads*")))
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
    (runbook--start (current-buffer) (runbook-resolve-step "sleeps"))
    (let ((kill-buffer-query-functions nil))
      (save-current-buffer (kill-buffer "*runbook sleeps*")))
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
    (runbook--start (current-buffer) (runbook-resolve-step "pipe"))
    (runbook-ghostel-test-wait (runbook--file-key) "pipe")
    (should (equal (runbook-test-status "pipe") "FAIL"))
    (should (equal (runbook-test-property "pipe" "BLOCKS") "DONE FAIL TODO"))
    (should (equal (runbook-test-property "pipe" "EXIT") "1"))
    (should (equal (runbook-test-block-results "pipe" 1) ": one\n"))
    (should-not (runbook-test-block-results "pipe" 3))
    (should (equal (runbook-test-block-results "pipe" 2) ""))
    (should (get-buffer "*runbook pipe*"))))

(ert-deftest runbook-ghostel-test-failed-expect-stops-the-run ()
  (runbook-ghostel-test-with-book runbook-ghostel-test-multi-book
    (runbook--start (current-buffer) (runbook-resolve-step "expect"))
    (runbook-ghostel-test-wait (runbook--file-key) "expect")
    (should (equal (runbook-test-status "expect") "FAIL"))
    (should (equal (runbook-test-property "expect" "BLOCKS") "FAIL TODO"))
    (should (equal (runbook-test-property "expect" "VERDICT") "fail: block 1: missing \"ready\""))
    (should (equal (runbook-test-block-results "expect" 1) ": waiting\n"))
    (should-not (runbook-test-block-results "expect" 2))))

(ert-deftest runbook-ghostel-test-errexit-off-and-all-blocks-pass ()
  (runbook-ghostel-test-with-book runbook-ghostel-test-multi-book
    (runbook--start (current-buffer) (runbook-resolve-step "errexit-off"))
    (runbook-ghostel-test-wait (runbook--file-key) "errexit-off")
    (should (equal (runbook-test-status "errexit-off") "DONE"))
    (should (equal (runbook-test-block-results "errexit-off" 1) ": survived\n"))
    (should (equal (runbook-test-block-results "errexit-off" 2) ": unset is fine\n"))
    (should-not (get-buffer "*runbook errexit-off*"))))

(ert-deftest runbook-ghostel-test-unset-variable-fails ()
  (runbook-ghostel-test-with-book runbook-ghostel-test-multi-book
    (runbook--start (current-buffer) (runbook-resolve-step "unset"))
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
    (runbook--start (current-buffer) (runbook-resolve-step "enter-passphrase"))
    (process-send-string (get-buffer-process "*runbook enter-passphrase*") "abc\r")
    (runbook-ghostel-test-wait (runbook--file-key) "enter-passphrase")
    (should (equal (runbook-test-status "enter-passphrase") "DONE"))
    (should-not (string-match-p "abc" (runbook-test-disk-text file)))
    (runbook--start (current-buffer) (runbook-resolve-step "check-host"))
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
      (runbook--set-status "SKIP"))
    (runbook--start (current-buffer) (runbook-resolve-step "prepare"))
    (runbook-ghostel-test-wait (runbook--file-key) "prepare")
    (should (equal (runbook-test-status "prepare") "FAIL"))
    (should (equal (runbook-test-property "prepare" "BLOCKS") "DONE FAIL TODO"))
    (should (equal (runbook-test-block-results "prepare" 2) ""))
    (goto-char (point-min))
    (search-forward "state=\"not yet\"")
    (replace-match "state=\"ready\"")
    (save-buffer)
    (runbook--start (current-buffer) (runbook-resolve-step "prepare"))
    (runbook-ghostel-test-wait (runbook--file-key) "prepare")
    (should (equal (runbook-test-status "prepare") "DONE"))
    (should (equal (runbook-test-property "prepare" "ATTEMPTS") "2"))
    (should (equal (runbook-test-block-results "prepare" 2) ": state is ready\n"))
    (should (file-exists-p (expand-file-name "book.d/prepare.1.log" dir)))))

(provide 'runbook-ghostel-tests)
;;; runbook-ghostel-tests.el ends here
