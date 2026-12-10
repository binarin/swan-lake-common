;;; runbook-tests.el --- Tests for runbook.el -*- lexical-binding: t; -*-

;;; Commentary:

;; The runner is replaced by `runbook-test-runner', which feeds canned
;; output and an exit status through the same interface the ghostel
;; runner uses.  runbook-ghostel-tests.el runs real terminals.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'runbook)

(defconst runbook-test-book "\
* Phase one
Goal of the phase.
** TODO First step
:PROPERTIES:
:ID: first
:END:
Says hello.
#+begin_src sh :expect contains \"hello\"
echo <<greeting>>
#+end_src
** TODO Second step
:PROPERTIES:
:ID: second
:END:
#+begin_src bash :sensitive t
read -r -s secret; echo \"$secret\"
#+end_src
** A note, not a step
Plain text.
* Library :library:
#+name: greeting
#+begin_src sh
hello
#+end_src
")

(defvar runbook-test-runs nil
  "Runs the test runners were given, latest first.")

(defun runbook-test-runner (output exit)
  "Return a runner that prints OUTPUT and ends with EXIT at once."
  (lambda (run)
    (push run runbook-test-runs)
    (runbook-run-receive run output)
    (runbook-run-finish run exit)))

(defun runbook-test-deferred-runner (run)
  "A runner that leaves RUN going until the test finishes it."
  (push run runbook-test-runs))

(defmacro runbook-test-with-book (content &rest body)
  "Run BODY in a buffer visiting a runbook file holding CONTENT.
`file' and `dir' are bound to the file and its directory."
  (declare (indent 1) (debug t))
  `(let* ((dir (file-name-as-directory (make-temp-file "runbook-test" t)))
          (file (expand-file-name "book.org" dir))
          (runbook-test-runs nil)
          (runbook--live-runs nil)
          (buffer nil))
     (unwind-protect
         (progn
           (with-temp-file file (insert ,content))
           (setq buffer (find-file-noselect file))
           (with-current-buffer buffer
             (runbook-mode 1)
             ,@body))
       (when (buffer-live-p buffer)
         (with-current-buffer buffer (set-buffer-modified-p nil))
         (kill-buffer buffer))
       (when (get-buffer "*runbook preview*")
         (kill-buffer "*runbook preview*"))
       (delete-directory dir t))))

(defun runbook-test-run (id output exit)
  "Run step ID with a runner printing OUTPUT and ending with EXIT."
  (let ((runbook-run-function (runbook-test-runner output exit)))
    (runbook--start (current-buffer) (runbook-resolve-step id))))

(defun runbook-test-property (id property)
  "Return PROPERTY of step ID."
  (org-entry-get (runbook-find-step id) property))

(defun runbook-test-status (id)
  "Return the status of step ID."
  (save-excursion (goto-char (runbook-find-step id)) (org-get-todo-state)))

(defun runbook-test-disk-text (file)
  "Return the contents of FILE on disk."
  (with-temp-buffer (insert-file-contents file) (buffer-string)))

(defun runbook-test-touch-later (file)
  "Give FILE a modification time clearly after any earlier one."
  (set-file-times file (time-add (current-time) 10)))

(defun runbook-test-preview (id)
  "Open the preview of step ID, then make the runbook current again."
  (let ((book (current-buffer)))
    (runbook-test-goto-block id)
    (runbook-preview)
    (set-buffer book)))

(defun runbook-test-goto-block (id)
  "Move point into the src block of step ID."
  (goto-char (runbook-find-step id))
  (re-search-forward "^#\\+begin_src")
  (forward-line 1))


;;; Steps and keywords

(ert-deftest runbook-test-steps-in-document-order ()
  (runbook-test-with-book runbook-test-book
    (should (equal (mapcar (lambda (step) (list (plist-get step :id)
                                                (plist-get step :title)
                                                (plist-get step :status)))
                           (runbook-steps))
                   '(("first" "First step" "TODO")
                     ("second" "Second step" "TODO"))))))

(ert-deftest runbook-test-mode-sets-status-keywords ()
  (runbook-test-with-book
      (concat runbook-test-book
              "* RUN Running\n* FAIL Failed\n* SKIP Skipped\n* DONE Done\n")
    (should (equal (mapcar (lambda (step) (plist-get step :status)) (runbook-steps))
                   '("TODO" "TODO" "RUN" "FAIL" "SKIP" "DONE")))
    (should (equal (cdr (assq :eval org-babel-default-header-args)) "never"))
    (runbook-mode -1)
    (should-not (member "FAIL" org-todo-keywords-1))))

(ert-deftest runbook-test-find-step-errors ()
  (runbook-test-with-book (concat runbook-test-book
                                  "* TODO Again\n:PROPERTIES:\n:ID: first\n:END:\n")
    (should-error (runbook-find-step "missing") :type 'user-error)
    (should-error (runbook-find-step "first") :type 'user-error)))

(ert-deftest runbook-test-mode-cookie-enables-mode ()
  (let* ((dir (make-temp-file "runbook-test" t))
         (file (expand-file-name "cookie.org" dir)))
    (unwind-protect
        (progn
          (with-temp-file file
            (insert "# -*- mode: org; mode: runbook -*-\n" runbook-test-book))
          (with-current-buffer (find-file-noselect file)
            (unwind-protect
                (should runbook-mode)
              (kill-buffer))))
      (delete-directory dir t))))


;;; Resolution

(ert-deftest runbook-test-resolve-local-file ()
  (runbook-test-with-book runbook-test-book
    (let ((resolution (runbook-resolve-step "first")))
      (should (equal (plist-get resolution :command) "echo hello"))
      (should (equal (plist-get resolution :noweb) '("greeting")))
      (should (equal (plist-get resolution :lang) "sh"))
      (should (equal (plist-get resolution :shell) "sh"))
      (should (equal (plist-get resolution :where)
                     (list :host (system-name)
                           :directory dir
                           :source "default: the runbook's directory on the Emacs host")))
      (should (equal (plist-get resolution :expect) '((contains . "hello"))))
      (should-not (plist-get resolution :sensitive))
      (should (equal (plist-get resolution :attempt) 1))
      (should (equal (plist-get resolution :runner) "ghostel"))
      (should-not (plist-get resolution :pending))
      (should-not (plist-get resolution :problems)))
    (let ((resolution (runbook-resolve-step "second")))
      (should (plist-get resolution :sensitive))
      (should (equal (plist-get resolution :shell) "bash"))
      (should (equal (plist-get resolution :pending) '("first"))))))

(ert-deftest runbook-test-resolve-remote-file-runs-on-emacs-host ()
  (with-temp-buffer
    (let ((default-directory temporary-file-directory))
      (insert runbook-test-book)
      (org-mode)
      (runbook--setup-keywords)
      (setq buffer-file-name "/ssh:runbook-test-host:/srv/book.org")
      (unwind-protect
          ;; "second" has no noweb references, whose lookup touches the file.
          (let ((where (plist-get (runbook-resolve-step "second") :where)))
            (should (equal (plist-get where :host) (system-name)))
            (should-not (file-remote-p (plist-get where :directory)))
            (should (equal (plist-get where :directory)
                           (let ((default-directory "/")) (expand-file-name "~/"))))
            (should (string-match-p "remote" (plist-get where :source))))
        (setq buffer-file-name nil)))))

(ert-deftest runbook-test-resolve-attempt-follows-attempts-property ()
  (runbook-test-with-book runbook-test-book
    (org-entry-put (runbook-find-step "first") "ATTEMPTS" "2")
    (should (equal (plist-get (runbook-resolve-step "first") :attempt) 3))))

(ert-deftest runbook-test-resolve-problems ()
  (runbook-test-with-book "\
* TODO No id
#+begin_src sh
true
#+end_src
* TODO Two blocks
:PROPERTIES:
:ID: two
:END:
#+begin_src sh
true
#+end_src
#+begin_src sh
true
#+end_src
* TODO Python
:PROPERTIES:
:ID: python
:END:
#+begin_src python
print(1)
#+end_src
* TODO Elsewhere
:PROPERTIES:
:ID: elsewhere
:END:
#+begin_src sh :where host:/tmp :var x=1 :runner manual
true
#+end_src
* TODO Bad expect
:PROPERTIES:
:ID: bad-expect
:END:
#+begin_src sh :expect lines \"lots\"
true
#+end_src
* TODO Missing reference
:PROPERTIES:
:ID: missing-ref
:END:
#+begin_src sh
echo <<nowhere>>
#+end_src
"
    (cl-flet ((problems (id) (string-join (plist-get (runbook-resolve-step id) :problems) "\n")))
      (should (string-match-p "no :ID:"
                              (string-join (plist-get (runbook-resolve-step-at (point-min)) :problems)
                                           "\n")))
      (should (string-match-p "several src blocks" (problems "two")))
      (should (string-match-p "language python" (problems "python")))
      (should (string-match-p ":where is not supported" (problems "elsewhere")))
      (should (string-match-p ":var is not supported" (problems "elsewhere")))
      (should (string-match-p "runner manual" (problems "elsewhere")))
      (should (string-match-p "lines needs a count" (problems "bad-expect")))
      (should (string-match-p "noweb" (problems "missing-ref"))))))

(ert-deftest runbook-test-failed-step-blocks-later-steps ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-run "first" "nope\n" 0)
    (should (equal (runbook-test-status "first") "FAIL"))
    (should (string-match-p "blocked by step first (FAIL)"
                            (car (plist-get (runbook-resolve-step "second") :problems))))
    (should-error (runbook-test-run "second" "x" 0) :type 'user-error)
    (should (equal (runbook-test-status "second") "TODO"))
    (goto-char (runbook-find-step "first"))
    (runbook--set-status "SKIP")
    (should-not (plist-get (runbook-resolve-step "second") :problems))
    (runbook--set-status "FAIL")
    (runbook-test-run "first" "hello\n" 0)
    (should (equal (runbook-test-status "first") "DONE"))
    (should-not (plist-get (runbook-resolve-step "second") :problems))))


;;; Expect

(ert-deftest runbook-test-parse-expect ()
  (should (equal (runbook-parse-expect nil) nil))
  (should (equal (runbook-parse-expect "ready") '((contains . "ready"))))
  (should (equal (runbook-parse-expect "contains \"a b\" not_contains \"err\" regex \"^v[0-9]+\" lines 2")
                 '((contains . "a b") (not_contains . "err") (regex . "^v[0-9]+") (lines = . 2))))
  (should (equal (runbook-parse-expect "lines \">= 3\"") '((lines >= . 3))))
  (should-error (runbook-parse-expect "contains") :type 'user-error)
  (should-error (runbook-parse-expect "contains 3") :type 'user-error)
  (should-error (runbook-parse-expect "regex \"\\\\(\"") :type 'user-error)
  (should-error (runbook-parse-expect "contains \"a\" bogus \"b\"") :type 'user-error))

(ert-deftest runbook-test-judge-expect ()
  (let ((output "version v12\nall good\n\n"))
    (should-not (runbook-judge-expect (runbook-parse-expect "contains \"good\" not_contains \"bad\" regex \"^version v[0-9]+$\" lines 2") output))
    (should (equal (runbook-judge-expect (runbook-parse-expect "contains \"ready\"") output)
                   '("missing \"ready\"")))
    (should (equal (runbook-judge-expect (runbook-parse-expect "not_contains \"good\"") output)
                   '("unexpected \"good\"")))
    (should (equal (runbook-judge-expect (runbook-parse-expect "regex \"^all bad\"") output)
                   '("no match for regex \"^all bad\"")))
    (should (equal (runbook-judge-expect (runbook-parse-expect "lines 3") output)
                   '("2 lines, expected 3")))
    (should-not (runbook-judge-expect (runbook-parse-expect "lines \">1\"") output))
    (should (equal (runbook-judge-expect (runbook-parse-expect "lines \"<2\"") output)
                   '("2 lines, expected <2")))))


;;; Output

(ert-deftest runbook-test-clean-output ()
  (should (equal (runbook-clean-output "\e[1;31mred\e[0m plain\r\n") "red plain\n"))
  (should (equal (runbook-clean-output "\e]0;title\aafter\e]8;;http://x\e\\link\e]8;;\e\\\n")
                 "afterlink\n"))
  (should (equal (runbook-clean-output "10%\r50%\r100%\r\ndone\n") "100%\ndone\n"))
  (should (equal (runbook-clean-output "\e(Bx\e7y\e8\a\x01z") "xyz")))

(ert-deftest runbook-test-trim-output ()
  (let ((text (mapconcat #'number-to-string (number-sequence 1 25) "\n")))
    (should (equal (runbook-trim-output (concat text "\n\n\n") 20 "book.d/x.log")
                   (concat "[... 5 earlier lines in book.d/x.log]\n"
                           (mapconcat #'number-to-string (number-sequence 6 25) "\n"))))
    (should (equal (runbook-trim-output "a\nb\n" 20) "a\nb"))
    (should (equal (runbook-trim-output "" 20) ""))
    (should (equal (runbook-trim-output "1\n2\n3" 2) "[... 1 earlier lines]\n2\n3"))))


;;; Runs

(ert-deftest runbook-test-run-writes-outcome ()
  (runbook-test-with-book runbook-test-book
    (should (equal (runbook-test-run "first" "\e[32mhello\e[0m\r\n" 0) (car runbook-test-runs)))
    (should (equal (runbook-test-status "first") "DONE"))
    (should (equal (runbook-test-property "first" "ATTEMPTS") "1"))
    (should (equal (runbook-test-property "first" "EXIT") "0"))
    (should (equal (runbook-test-property "first" "VERDICT") "pass"))
    (should (equal (runbook-run-directory (car runbook-test-runs)) dir))
    (should (equal (runbook-run-command (car runbook-test-runs)) "echo hello"))
    (let ((disk (runbook-test-disk-text file)))
      (should-not (buffer-modified-p))
      (should (string-match-p "^\\*\\* DONE First step" disk))
      (should (string-match-p "^#\\+RESULTS:\n: hello$" disk))
      (should-not (string-match-p "\e" disk)))
    (let ((log (runbook-test-disk-text (expand-file-name "book.d/first.log" dir))))
      (should (string-match-p "^# runbook step first, attempt 1$" log))
      (should (string-match-p "^# exit 0$" log))
      (should (string-match-p "\e\\[32mhello" log)))
    (should-not (runbook--live-run (runbook--file-key) "first"))))

(ert-deftest runbook-test-results-keep-last-lines ()
  (runbook-test-with-book runbook-test-book
    (let ((runbook-results-lines 3))
      (runbook-test-run "first" "1\n2\n3\n4\nhello\n" 0))
    (let ((disk (runbook-test-disk-text file)))
      (should (string-match-p "\\[\\.\\.\\. 2 earlier lines in book.d/first.log\\]" disk))
      (should (string-match-p "^: 3\n: 4\n: hello$" disk))
      (should-not (string-match-p "^: 2$" disk)))))

(ert-deftest runbook-test-retry-keeps-old-log ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-run "first" "nope\n" 0)
    (should (equal (runbook-test-status "first") "FAIL"))
    (should (equal (runbook-test-property "first" "VERDICT") "fail: missing \"hello\""))
    (runbook-test-run "first" "hello again\n" 0)
    (should (equal (runbook-test-status "first") "DONE"))
    (should (equal (runbook-test-property "first" "ATTEMPTS") "2"))
    (should (string-match-p "nope" (runbook-test-disk-text (expand-file-name "book.d/first.1.log" dir))))
    (should (string-match-p "hello again" (runbook-test-disk-text (expand-file-name "book.d/first.log" dir))))
    (should-not (string-match-p "nope" (runbook-test-disk-text file)))))

(ert-deftest runbook-test-nonzero-exit-fails ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-run "first" "hello\n" 2)
    (should (equal (runbook-test-status "first") "FAIL"))
    (should (equal (runbook-test-property "first" "EXIT") "2"))
    (should (equal (runbook-test-property "first" "VERDICT") "pass"))))

(ert-deftest runbook-test-sensitive-output-never-stored ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-run "first" "hello\n" 0)
    (runbook-test-run "second" "s3cret-value\n" 0)
    (should (equal (runbook-test-status "second") "DONE"))
    (should (equal (runbook-test-property "second" "EXIT") "0"))
    (should-not (file-exists-p (expand-file-name "book.d/second.log" dir)))
    (should (equal (directory-files (expand-file-name "book.d" dir) nil "second") nil))
    (should-not (string-match-p "s3cret" (buffer-string)))
    (should-not (string-match-p "s3cret" (runbook-test-disk-text file)))
    (should (string-match-p "output not stored" (runbook-test-disk-text file)))))

(ert-deftest runbook-test-runner-error-fails-step ()
  (runbook-test-with-book runbook-test-book
    (let ((runbook-run-function (lambda (_run) (error "No terminal"))))
      (should-error (runbook--start (current-buffer) (runbook-resolve-step "first"))))
    (should (equal (runbook-test-status "first") "FAIL"))
    (should (equal (runbook-test-property "first" "VERDICT") "runner error: No terminal"))
    (should-not runbook--live-runs)))

(ert-deftest runbook-test-running-step-refuses-second-run ()
  (runbook-test-with-book runbook-test-book
    (let ((runbook-run-function #'runbook-test-deferred-runner))
      (runbook--start (current-buffer) (runbook-resolve-step "first"))
      (should (equal (runbook-test-status "first") "RUN"))
      (should (string-match-p "^\\*\\* RUN First" (runbook-test-disk-text file)))
      (should-error (runbook--start (current-buffer) (runbook-resolve-step "first"))
                    :type 'user-error)
      (runbook-run-finish (car runbook-test-runs) 0)
      (should (equal (runbook-test-status "first") "FAIL")))))


;;; Concurrent edits

(ert-deftest runbook-test-reverts-before-writing-and-saves-after ()
  (runbook-test-with-book runbook-test-book
    (let ((runbook-run-function #'runbook-test-deferred-runner))
      (runbook--start (current-buffer) (runbook-resolve-step "first")))
    ;; Another writer changes the file while the step runs.
    (let ((text (runbook-test-disk-text file)))
      (with-temp-file file
        (insert (replace-regexp-in-string "Plain text\\." "Edited by the agent." text))))
    (runbook-test-touch-later file)
    (let ((run (car runbook-test-runs)))
      (runbook-run-receive run "hello\n")
      (should (equal (runbook-run-finish run 0) "DONE")))
    (should (string-match-p "Edited by the agent\\." (buffer-string)))
    (should-not (buffer-modified-p))
    (let ((disk (runbook-test-disk-text file)))
      (should (string-match-p "Edited by the agent\\." disk))
      (should (string-match-p "^\\*\\* DONE First step" disk))
      (should (string-match-p "^: hello$" disk)))))

(ert-deftest runbook-test-start-refuses-on-conflict ()
  (runbook-test-with-book runbook-test-book
    (goto-char (point-max))
    (insert "unsaved\n")
    (with-temp-file file (insert runbook-test-book "changed on disk\n"))
    (runbook-test-touch-later file)
    (should-error (runbook-test-run "first" "hello\n" 0) :type 'user-error)
    (should-not runbook-test-runs)))

(ert-deftest runbook-test-finish-on-conflict-keeps-buffer-unsaved ()
  (runbook-test-with-book runbook-test-book
    (let ((runbook-run-function #'runbook-test-deferred-runner))
      (runbook--start (current-buffer) (runbook-resolve-step "first")))
    (goto-char (point-max))
    (insert "unsaved\n")
    (with-temp-file file (insert runbook-test-book "changed on disk\n"))
    (runbook-test-touch-later file)
    (let ((warnings nil))
      (cl-letf (((symbol-function 'display-warning)
                 (lambda (_type message &rest _) (push message warnings))))
        (runbook-run-finish (car runbook-test-runs) 0))
      (should (string-match-p "unsaved changes" (car warnings))))
    (should (buffer-modified-p))
    (should (equal (runbook-test-status "first") "FAIL"))
    (should (string-match-p "changed on disk" (runbook-test-disk-text file)))))


;;; Pacing

(ert-deftest runbook-test-pacing-folds-done-steps ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-run "first" "hello\n" 0)
    (goto-char (runbook-find-step "first"))
    (forward-line 1)
    (should (org-invisible-p))
    (goto-char (runbook-find-step "second"))
    (re-search-forward "^#\\+begin_src")
    (should-not (org-invisible-p))
    (forward-line 1)
    (should-not (org-invisible-p))
    (goto-char (runbook-find-step "first"))
    (let ((summary (cl-some (lambda (overlay) (overlay-get overlay 'after-string))
                            (overlays-in (line-end-position) (line-end-position)))))
      (should (string-match-p "exit 0, expect pass" summary)))))

(ert-deftest runbook-test-next-and-previous-unfinished ()
  (runbook-test-with-book (concat runbook-test-book "* TODO Third\n:PROPERTIES:\n:ID: third\n:END:\n")
    (goto-char (runbook-find-step "second"))
    (runbook--set-status "DONE")
    (goto-char (point-min))
    (runbook-next-unfinished)
    (should (equal (org-entry-get nil "ID") "first"))
    (runbook-next-unfinished)
    (should (equal (org-entry-get nil "ID") "third"))
    (should-error (runbook-next-unfinished) :type 'user-error)
    (runbook-previous-unfinished)
    (should (equal (org-entry-get nil "ID") "first"))
    (should (eq (cdr (assoc "n" org-speed-commands)) 'runbook-next-unfinished))
    (should (eq (cdr (assoc "p" org-speed-commands)) 'runbook-previous-unfinished))))


;;; Preview

(ert-deftest runbook-test-ctrl-c-ctrl-c-opens-preview ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-goto-block "first")
    (should (save-current-buffer (runbook--ctrl-c-ctrl-c)))
    (with-current-buffer "*runbook preview*"
      (let ((text (buffer-string)))
        (should (string-match-p "^Step +first  First step$" text))
        (should (string-match-p "^Status +TODO, attempt 1$" text))
        (should (string-match-p "^Runner +ghostel" text))
        (should (string-match-p (concat "^Host +" (regexp-quote (system-name))) text))
        (should (string-match-p (concat "^Directory " (regexp-quote dir)) text))
        (should (string-match-p "^Expect +contains \"hello\"$" text))
        (should (string-match-p "^Sensitive no$" text))
        (should (string-match-p "^    echo hello$" text))
        (should (string-match-p "<<greeting>>" text))
        (should (string-match-p "^RET: run" text))))
    (goto-char (runbook-find-step "first"))
    (should-not (runbook--ctrl-c-ctrl-c))))

(ert-deftest runbook-test-preview-run-runs-step ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-preview "first")
    (let ((runbook-run-function (runbook-test-runner "hello\n" 0)))
      (with-current-buffer "*runbook preview*"
        (runbook-preview-run)))
    (should (equal (runbook-test-status "first") "DONE"))
    (should-not (get-buffer "*runbook preview*"))))

(ert-deftest runbook-test-preview-shows-refusal ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-run "first" "nope\n" 0)
    (runbook-test-preview "second")
    (with-current-buffer "*runbook preview*"
      (should (string-match-p "^Refused +blocked by step first" (buffer-string)))
      (should (string-match-p "^Sensitive yes" (buffer-string)))
      (should-error (runbook-preview-run) :type 'user-error))
    (should (equal (runbook-test-status "second") "TODO"))))

(ert-deftest runbook-test-preview-rerenders-changed-step ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-preview "first")
    (let ((text (runbook-test-disk-text file)))
      (with-temp-file file
        (insert (replace-regexp-in-string "echo <<greeting>>" "echo changed" text t t))))
    (runbook-test-touch-later file)
    (let ((runbook-run-function (runbook-test-runner "hello\n" 0)))
      (with-current-buffer "*runbook preview*"
        (runbook-preview-run)))
    (should-not runbook-test-runs)
    (should (equal (runbook-test-status "first") "TODO"))
    (with-current-buffer "*runbook preview*"
      (should (string-match-p "^    echo changed$" (buffer-string))))))

(ert-deftest runbook-test-preview-jump ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-preview "first")
    (set-buffer "*runbook preview*")
    (runbook-preview-jump)
    (should (eq (current-buffer) (get-file-buffer file)))
    (should (looking-at "#\\+begin_src sh :expect"))
    (set-buffer "*runbook preview*")
    (goto-char (point-min))
    (search-forward "<<greeting>>")
    (backward-char 3)
    (runbook-preview-jump)
    (should (eq (current-buffer) (get-file-buffer file)))
    (should (looking-at "#\\+\\(?:name: greeting\\|begin_src sh$\\)"))))

(provide 'runbook-tests)
;;; runbook-tests.el ends here
