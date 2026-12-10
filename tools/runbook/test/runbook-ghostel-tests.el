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

(provide 'runbook-ghostel-tests)
;;; runbook-ghostel-tests.el ends here
