;;; runbook-tests.el --- Tests for runbook.el -*- lexical-binding: t; -*-

;;; Commentary:

;; The runner is replaced by `runbook-test-runner', which feeds canned
;; output, block markers and exit statuses through the same interface
;; the ghostel runner uses, and answers like the driver script does.
;; runbook-ghostel-tests.el runs real terminals.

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

(defun runbook-test-feed-block (run index output exit)
  "Feed RUN the output of its block INDEX as the driver script prints it."
  (let ((nonce (runbook-run-nonce run)))
    (runbook-run-receive run (format "\n==> header of block %d\n" index))
    (runbook-run-receive run (runbook--marker nonce 'start index))
    (runbook-run-receive run output)
    (runbook-run-receive run (runbook--marker nonce 'end index exit))))

(defun runbook-test-runner (&rest blocks)
  "Return a runner that acts like the driver script running BLOCKS.
Each of BLOCKS is (OUTPUT . EXIT) for the next block of the run.  As
the driver does, it goes on to the next block only when told go-NONCE."
  (lambda (run)
    (push run runbook-test-runs)
    (let ((replies nil)
          (exit 0)
          (stopped nil)
          (last-block (car (last (runbook-run-blocks run)))))
      (setf (runbook-run-send-function run) (lambda (reply) (push reply replies)))
      (cl-loop for block in (runbook-run-blocks run)
               for (output . code) in blocks
               until stopped
               do (runbook-test-feed-block run (runbook-block-run-index block) output code)
               (setq exit code)
               (unless (or (eq block last-block)
                           (equal (car replies) (format "go-%s\r" (runbook-run-nonce run))))
                 (setq stopped t
                       exit (if (zerop code) 1 code))))
      (runbook-run-finish run exit))))

(defun runbook-test-deferred-runner (run)
  "A runner that leaves RUN going until the test finishes it."
  (push run runbook-test-runs))

(defmacro runbook-test-with-book (content &rest body)
  "Run BODY in a buffer visiting a runbook file holding CONTENT.
`file' and `dir' are bound to the file and its directory."
  (declare (indent 1) (debug t))
  `(let* ((dir (file-name-as-directory (make-temp-file "runbook-test" t)))
          (file (expand-file-name "book.org" dir))
          ;; Sensitive values and sl_tmp go under the runtime directory.
          (process-environment (cons (concat "XDG_RUNTIME_DIR=" dir "run") process-environment))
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
       (cancel-function-timers #'runbook--offer-choices)
       ;; A manual run still open fails when its buffer goes, into the book.
       (dolist (name (list "*runbook*" runbook-result-buffer-name))
         (when (get-buffer name)
           (kill-buffer name)))
       (when (buffer-live-p buffer)
         (with-current-buffer buffer (set-buffer-modified-p nil))
         (kill-buffer buffer))
       (delete-directory dir t))))

(defun runbook-test-run (id output exit)
  "Run step ID with a runner printing OUTPUT and ending with EXIT."
  (runbook-test-run-blocks id nil (cons output exit)))

(defun runbook-test-run-blocks (id block &rest blocks)
  "Run step ID, or only its BLOCK, with a runner acting out BLOCKS.
BLOCKS are as for `runbook-test-runner'."
  (let ((runbook-run-function (apply #'runbook-test-runner blocks)))
    (runbook--start (current-buffer) (runbook-resolve-step id block))))

(defun runbook-test-block-states (id)
  "Return the latest state of each block of step ID, as one string."
  (save-excursion
    (goto-char (runbook-find-step id))
    (string-join (runbook-step-block-states) " ")))

(defun runbook-test-replace-in-book (from to)
  "Replace the text FROM with TO in the runbook buffer and save it."
  (save-excursion
    (goto-char (point-min))
    (search-forward from)
    (replace-match to t t))
  (save-buffer))

(defun runbook-test-block-results (id index)
  "Return the #+RESULTS text of block INDEX of step ID, or nil."
  (save-excursion
    (goto-char (runbook-find-step id))
    (goto-char (nth (1- index) (runbook--entry-commands)))
    (when-let* ((result (org-babel-where-is-src-block-result)))
      (goto-char result)
      (forward-line 1)
      (buffer-substring-no-properties
       (point)
       (progn (while (looking-at "^: ") (forward-line 1)) (point))))))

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

(defun runbook-test-preview-block (id index)
  "Open the preview of block INDEX of step ID, then make the runbook current."
  (let ((book (current-buffer)))
    (goto-char (runbook-find-step id))
    (goto-char (nth (1- index) (runbook--entry-commands)))
    (forward-line 1)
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
              "* NEXT Current\n* FAIL Failed\n* AGNT Waiting\n* CNCL Skipped\n* DONE Done\n")
    (should (equal (mapcar (lambda (step) (plist-get step :status)) (runbook-steps))
                   '("TODO" "TODO" "NEXT" "FAIL" "AGNT" "CNCL" "DONE")))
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
    (let* ((resolution (runbook-resolve-step "first"))
           (block (car (plist-get resolution :blocks))))
      (should (equal (plist-get resolution :scope) 'all))
      (should (equal (plist-get resolution :block-count) 1))
      (should (equal (length (plist-get resolution :blocks)) 1))
      (should (equal (plist-get block :index) 1))
      (should (equal (plist-get block :command) "echo hello"))
      (should (equal (plist-get block :noweb) '("greeting")))
      (should (equal (plist-get block :lang) "sh"))
      (should (equal (plist-get block :shell) "sh"))
      (should (equal (plist-get block :errexit) "set -eu"))
      (should (equal (plist-get resolution :where)
                     (list :host (system-name)
                           :directory dir
                           :source "default: the runbook's directory on the Emacs host")))
      (should (equal (plist-get block :expect) '((contains . "hello"))))
      (should-not (plist-get block :sensitive))
      (should (equal (plist-get resolution :attempt) 1))
      (should (equal (plist-get resolution :runner) "ghostel"))
      (should-not (plist-get resolution :pending))
      (should-not (plist-get resolution :problems)))
    (let* ((resolution (runbook-resolve-step "second"))
           (block (car (plist-get resolution :blocks))))
      (should (plist-get block :sensitive))
      (should (equal (plist-get block :shell) "bash"))
      (should (equal (plist-get block :errexit) "set -euo pipefail"))
      (should (equal (plist-get resolution :blocked-by) '("first (TODO)"))))))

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
#+begin_src python
print(1)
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
#+begin_src sh :var x=1 :dir /tmp :runner docker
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
    ;; Out of order, so earlier steps don't add their own problems.
    (cl-flet ((problems (id) (string-join (plist-get (runbook-resolve-step id nil t) :problems) "\n")))
      (should (string-match-p "no :ID:"
                              (string-join (plist-get (runbook-resolve-step-at (point-min)) :problems)
                                           "\n")))
      (should (equal (plist-get (runbook-resolve-step "two" 1 t) :problems) nil))
      (should (string-match-p "^block 2: language python" (problems "two")))
      (should (string-match-p "no block 3" (string-join (plist-get (runbook-resolve-step "two" 3 t) :problems))))
      (should (string-match-p "language python" (problems "python")))
      (should (string-match-p ":var is not supported; declare :VAR-name: properties" (problems "elsewhere")))
      (should (string-match-p ":dir is not supported; use :where" (problems "elsewhere")))
      (should (string-match-p "runner docker is not supported" (problems "elsewhere")))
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
    (runbook--set-status "CNCL")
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
    (let ((block (car (runbook-run-blocks (car runbook-test-runs)))))
      (should (equal (runbook-block-run-command block) "echo hello"))
      (should (equal (runbook-block-run-errexit block) "set -eu")))
    (let ((disk (runbook-test-disk-text file)))
      (should-not (buffer-modified-p))
      (should (string-match-p "^\\*\\* DONE First step" disk))
      (should (string-match-p "^#\\+RESULTS:\n: hello$" disk))
      (should-not (string-match-p "\e" disk)))
    (let ((log (runbook-test-disk-text (expand-file-name "book.d/first.log" dir))))
      (should (string-match-p "^# runbook step first, attempt 1$" log))
      (should (string-match-p (concat "^# Emacs host: " (regexp-quote (system-name)) "$") log))
      (should (string-match-p (concat "^# execution location: local " (regexp-quote dir) "$") log))
      (should (string-match-p "^# exit 0$" log))
      (should (string-match-p "^hello$" log))
      (should-not (string-match-p "\e" log)))
    (should-not (runbook--live-run (runbook--file-key) "first"))))

(ert-deftest runbook-test-multiline-expect-verdict-keeps-property-drawer ()
  (runbook-test-with-book "\
#+TODO: TODO NEXT FAIL AGNT | DONE CNCL

* TODO Check two lines
:PROPERTIES:
:ID: multiline
:END:
#+begin_src sh :expect regex \"^first\\nsecond$\"
printf 'first\\nthird\\n'
#+end_src
"
    (let ((print-escape-newlines nil))
      (runbook-test-run "multiline" "first\nthird\n" 0))
    (let ((verdict "fail: no match for regex \"^first\\nsecond$\""))
      (should (equal (runbook-test-status "multiline") "FAIL"))
      (should (equal (runbook-test-property "multiline" "VERDICT") verdict))
      (should (equal (runbook-test-block-results "multiline" 1) ": first\n: third\n"))
      (let ((log (runbook-test-disk-text (runbook-log-file file "multiline"))))
        (should (string-search "no match for regex \"^first\nsecond$\"" log))
        (should (string-search "# output:\nfirst\nthird\n" log)))
      (goto-char (runbook-find-step "multiline"))
      (org-todo "DONE")
      (save-buffer)
      (revert-buffer t t)
      (should (= (count-matches "^[ \t]*:PROPERTIES:[ \t]*$" (point-min) (point-max)) 1))
      (should (equal (runbook-test-status "multiline") "DONE"))
      (should (equal (runbook-test-property "multiline" "ID") "multiline"))
      (should (equal (runbook-test-property "multiline" "ATTEMPTS") "1"))
      (should (equal (runbook-test-property "multiline" "EXIT") "0"))
      (should (equal (runbook-test-property "multiline" "VERDICT") verdict))
      (should (equal (runbook-test-block-states "multiline") "FAIL"))
      (should (equal (runbook-test-property "multiline" "SET_BY") "hand"))
      (should (runbook-test-property "multiline" "SET_AT")))
    ;; Only persistence escapes the newline: matching still spans lines.
    (runbook-test-run "multiline" "first\nsecond\n" 0)
    (should (equal (runbook-test-status "multiline") "DONE"))
    (should (equal (runbook-test-property "multiline" "VERDICT") "pass"))))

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
    (let ((runbook-run-function (lambda (_run) (error "No terminal\r\nCheck the runner"))))
      (should-error (runbook--start (current-buffer) (runbook-resolve-step "first"))))
    (should (equal (runbook-test-status "first") "FAIL"))
    (should (equal (runbook-test-property "first" "VERDICT")
                   "runner error: No terminal\\r\\nCheck the runner"))
    (should-not runbook--live-runs)))

(ert-deftest runbook-test-running-step-refuses-second-run ()
  (runbook-test-with-book runbook-test-book
    (let ((runbook-run-function #'runbook-test-deferred-runner))
      (runbook--start (current-buffer) (runbook-resolve-step "first"))
      (should (equal (runbook-test-status "first") "NEXT"))
      (should (string-match-p "^\\*\\* NEXT First" (runbook-test-disk-text file)))
      (should (equal (cadr (should-error (runbook--start (current-buffer) (runbook-resolve-step "first"))
                                         :type 'user-error))
                     "Step first is still running"))
      ;; Nothing else runs, or previews, while a step runs.
      (should-error (runbook--start (current-buffer) (runbook-resolve-step "second"))
                    :type 'user-error)
      (runbook-test-goto-block "second")
      (should (equal (cadr (should-error (runbook-preview) :type 'user-error))
                     "Step first is still running"))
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
      (runbook-test-feed-block run 1 "hello\n" 0)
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

(defun runbook-test-heading-summary (id)
  "Return the summary shown on the heading of step ID."
  (save-excursion
    (goto-char (runbook-find-step id))
    (cl-some (lambda (overlay) (and (overlay-get overlay 'runbook-summary)
                                    (overlay-get overlay 'display)))
             (overlays-in (1- (line-end-position)) (line-end-position)))))

(ert-deftest runbook-test-mode-opens-the-current-step ()
  (runbook-test-with-book runbook-test-book
    (goto-char (runbook-find-step "first"))
    (re-search-forward "^#\\+begin_src")
    (should-not (org-invisible-p))
    (goto-char (runbook-find-step "second"))
    (forward-line 1)
    (should (org-invisible-p))))

(ert-deftest runbook-test-run-leaves-point-and-folding ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-goto-block "first")
    (should (looking-at "echo <<greeting>>$"))
    (progn
      (runbook-test-run "first" "hello\n" 0)
      ;; Point stays on the same text; the property drawer above it grew.
      (should (looking-at "echo <<greeting>>$"))
      (should-not (org-invisible-p))
      (should (equal (runbook-test-status "first") "DONE"))
      (should (equal (substring-no-properties (runbook-test-heading-summary "first"))
                     "p  exit 0, expect pass"))
      ;; The second step stays folded: nothing jumps ahead.
      (goto-char (runbook-find-step "second"))
      (forward-line 1)
      (should (org-invisible-p))
      ;; Leaving the done step with n folds it.
      (goto-char (runbook-find-step "first"))
      (runbook-next-unfinished)
      (should (equal (org-entry-get nil "ID") "second"))
      (goto-char (runbook-find-step "first"))
      (forward-line 1)
      (should (org-invisible-p)))))

(ert-deftest runbook-test-running-another-step-folds-the-done-one ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-goto-block "first")
    (runbook-test-run "first" "hello\n" 0)
    (forward-line 1)
    (should-not (org-invisible-p))
    (runbook-test-run "second" "x\n" 0)
    (goto-char (runbook-find-step "first"))
    (forward-line 1)
    (should (org-invisible-p))))

(ert-deftest runbook-test-terminal-footer-and-keys ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-goto-block "first")
    (runbook-test-run "first" "hello\n" 0)
    (let ((run (car runbook-test-runs))
          (book (current-buffer))
          (terminal (get-buffer-create runbook-buffer-name)))
      (should (equal (runbook-run-footer run)
                     "DONE · exit 0 · expect pass  —  n: next step, q: close"))
      (runbook-terminal-finished run terminal)
      (with-current-buffer terminal
        (should runbook-terminal-mode)
        (should (string-match-p "DONE · exit 0 · expect pass  —  n: next step, q: close\n\\'"
                                (buffer-string)))
        (should (eq (key-binding "n") 'runbook-terminal-next))
        (should (eq (key-binding "q") 'runbook-terminal-close))
        (should-error (runbook-terminal-no-rerun) :type 'user-error)
        (runbook-terminal-next))
      (should (eq (current-buffer) book))
      (should (equal (org-entry-get nil "ID") "second"))
      (save-excursion
        (goto-char (runbook-find-step "first"))
        (forward-line 1)
        (should (org-invisible-p))))))

(ert-deftest runbook-test-footer-of-a-failed-run ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-run "first" "nope\n" 3)
    (should (equal (runbook-run-footer (car runbook-test-runs))
                   "FAIL · exit 3 · expect fail: missing \"hello\"  —  n: next step, q: close"))))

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

(defun runbook-test-visible-text ()
  "Return the text of the current buffer that is not hidden."
  (let ((pos (point-min)) parts)
    (while (< pos (point-max))
      (let ((next (next-single-char-property-change pos 'invisible)))
        (unless (invisible-p pos)
          (push (buffer-substring-no-properties pos next) parts))
        (setq pos next)))
    (apply #'concat (nreverse parts))))

(ert-deftest runbook-test-ctrl-c-ctrl-c-opens-preview ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-goto-block "first")
    (should (save-current-buffer (runbook--ctrl-c-ctrl-c)))
    (with-current-buffer "*runbook*"
      ;; What runs, and where; the defaults are left out.
      (should (equal (runbook-test-visible-text)
                     (concat "first — First step    attempt 1\n"
                             "on " (system-name) ":" dir "\n"
                             "  ▸ details\n"
                             "\n"
                             "    echo hello\n"
                             "  ▸ details\n")))
      (should (string-match-p "RET: run.*TAB: details.*q: cancel" header-line-format))
      ;; The rest is in the folded details.
      (let ((text (buffer-string)))
        (should (string-match-p "^      directory default: the runbook's directory on the Emacs host$" text))
        (should (string-match-p "^      runner    ghostel, one fresh interactive terminal; its one block$" text))
        (should (string-match-p "^      expect    contains \"hello\"$" text))
        (should (string-match-p "^      latest    TODO (block [0-9a-f]\\{16\\})$" text))
        (should (string-match-p "^      shell     sh, set -eu$" text))
        (should (string-match-p "^      expanded  from <<greeting>> (Library, line [0-9]+)$" text)))
      ;; The command stands out.
      (goto-char (point-min))
      (search-forward "echo hello")
      (should (memq 'org-block (ensure-list (get-text-property (1- (point)) 'face))))
      (search-forward "<<greeting>>")
      (should (equal (get-text-property (1- (point)) 'runbook-noweb) "greeting")))
    (goto-char (point-min))
    (should-not (runbook--ctrl-c-ctrl-c))))

(ert-deftest runbook-test-preview-run-runs-step ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-preview "first")
    (let ((runbook-run-function (runbook-test-runner (cons "hello\n" 0))))
      (with-current-buffer "*runbook*"
        (runbook-preview-run)))
    (should (equal (runbook-test-status "first") "DONE"))
    (with-current-buffer runbook-buffer-name
      (should (string-match-p "Starting\\.\\.\\.\n\\'" (buffer-string))))))

(ert-deftest runbook-test-preview-shows-refusal ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-run "first" "nope\n" 0)
    (runbook-test-preview "second")
    (with-current-buffer "*runbook*"
      (let ((text (runbook-test-visible-text)))
        ;; Refusals and what blocks the step are never folded.
        (should (string-match-p "^✗ blocked by step first (FAIL)" text))
        ;; Non-defaults show in one line under the command.
        (should (string-match-p "^    read -r -s secret; echo \"\\$secret\"\n    ⚠ sensitive\n" text)))
      (should (string-match-p "This cannot run" header-line-format))
      (should-error (runbook-preview-run) :type 'user-error))
    (should (equal (runbook-test-status "second") "TODO"))))

(ert-deftest runbook-test-preview-rerenders-changed-step ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-preview "first")
    (let ((text (runbook-test-disk-text file)))
      (with-temp-file file
        (insert (replace-regexp-in-string "echo <<greeting>>" "echo changed" text t t))))
    (runbook-test-touch-later file)
    (let ((runbook-run-function (runbook-test-runner (cons "hello\n" 0))))
      (with-current-buffer "*runbook*"
        (runbook-preview-run)))
    (should-not runbook-test-runs)
    (should (equal (runbook-test-status "first") "TODO"))
    (with-current-buffer "*runbook*"
      (should (string-match-p "^    echo changed$" (buffer-string))))))

(ert-deftest runbook-test-preview-jump ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-preview "first")
    (set-buffer "*runbook*")
    (runbook-preview-jump)
    (should (eq (current-buffer) (get-file-buffer file)))
    (should (looking-at "#\\+begin_src sh :expect"))
    (set-buffer "*runbook*")
    (goto-char (point-min))
    (search-forward "<<greeting>>")
    (backward-char 3)
    (runbook-preview-jump)
    (should (eq (current-buffer) (get-file-buffer file)))
    (should (looking-at "#\\+\\(?:name: greeting\\|begin_src sh$\\)"))
    ;; RET on the reference jumps too, rather than running the step.
    (set-buffer "*runbook*")
    (goto-char (point-min))
    (search-forward "<<greeting>>")
    (backward-char 3)
    (runbook-preview-run)
    (should-not runbook-test-runs)
    (should (eq (current-buffer) (get-file-buffer file)))
    (should (looking-at "#\\+\\(?:name: greeting\\|begin_src sh$\\)"))))


;;; Steps with several blocks

(defconst runbook-test-multi-book "\
* TODO Several blocks
:PROPERTIES:
:ID: multi
:END:
#+begin_src sh
echo one
#+end_src
Some text between the blocks.
#+begin_src bash :expect contains \"two\" :errexit no
echo two
#+end_src
#+begin_src sh :sensitive t
echo three
#+end_src
")

(ert-deftest runbook-test-replaced-command-during-run-is-not-proven ()
  (runbook-test-with-book (string-replace " :sensitive t" "" runbook-test-multi-book)
    (let ((runbook-run-function #'runbook-test-deferred-runner))
      (runbook--start (current-buffer) (runbook-resolve-step "multi")))
    (let ((text (runbook-test-disk-text file)))
      (with-temp-file file (insert (string-replace "echo three" "echo replacement" text))))
    (runbook-test-touch-later file)
    (let ((run (car runbook-test-runs)))
      (runbook-test-feed-block run 1 "one\n" 0)
      (runbook-test-feed-block run 2 "two\n" 0)
      (runbook-test-feed-block run 3 "three\n" 0)
      (should (equal (runbook-run-finish run 0) "DONE")))
    (should (equal (runbook-test-status "multi") "NEXT"))
    (should (equal (runbook-test-block-states "multi") "DONE DONE TODO"))
    (should-not (runbook-test-block-results "multi" 3))
    (should (string-match-p "^three$"
                            (runbook-test-disk-text (runbook-log-file file "multi"))))))

(ert-deftest runbook-test-changed-expect-during-run-is-not-proven ()
  (runbook-test-with-book runbook-test-book
    (let ((runbook-run-function #'runbook-test-deferred-runner))
      (runbook--start (current-buffer) (runbook-resolve-step "first")))
    (let ((text (runbook-test-disk-text file)))
      (with-temp-file file
        (insert (string-replace ":expect contains \"hello\"" ":expect contains \"other\"" text))))
    (runbook-test-touch-later file)
    (let ((run (car runbook-test-runs)))
      (runbook-test-feed-block run 1 "hello\n" 0)
      (should (equal (runbook-run-finish run 0) "DONE")))
    (should (equal (runbook-test-status "first") "TODO"))
    (should (equal (runbook-test-block-states "first") "TODO"))
    (should-not (runbook-test-block-results "first" 1))
    (should (string-match-p "^hello$"
                            (runbook-test-disk-text (runbook-log-file file "first"))))))

(ert-deftest runbook-test-deleted-command-during-run-is-not-done ()
  (runbook-test-with-book runbook-test-book
    (let ((runbook-run-function #'runbook-test-deferred-runner))
      (runbook--start (current-buffer) (runbook-resolve-step "first")))
    (runbook-test-replace-in-book "#+begin_src sh :expect contains \"hello\"\necho <<greeting>>\n#+end_src\n" "")
    (let ((run (car runbook-test-runs)))
      (runbook-test-feed-block run 1 "hello\n" 0)
      (should (equal (runbook-run-finish run 0) "DONE")))
    (should (equal (runbook-test-status "first") "TODO"))
    (should (equal (runbook-test-block-states "first") ""))
    (should (equal (runbook-test-property "first" "VERDICT") "pass"))
    (should (string-match-p "^hello$"
                            (runbook-test-disk-text (runbook-log-file file "first"))))))

(ert-deftest runbook-test-resolve-whole-step-and-one-block ()
  (runbook-test-with-book runbook-test-multi-book
    (let ((resolution (runbook-resolve-step "multi")))
      (should (equal (plist-get resolution :scope) 'all))
      (should (equal (plist-get resolution :block-count) 3))
      (should (equal (mapcar (lambda (block) (list (plist-get block :index)
                                                   (plist-get block :command)
                                                   (plist-get block :errexit)))
                             (plist-get resolution :blocks))
                     '((1 "echo one" "set -eu")
                       (2 "echo two" nil)
                       (3 "echo three" "set -eu")))))
    (let ((resolution (runbook-resolve-step "multi" 2)))
      (should (equal (plist-get resolution :scope) 2))
      (should (equal (mapcar (lambda (block) (plist-get block :index))
                             (plist-get resolution :blocks))
                     '(2))))))

(ert-deftest runbook-test-whole-step-run-passes ()
  (runbook-test-with-book runbook-test-multi-book
    (runbook-test-run-blocks "multi" nil '("one\n" . 0) '("two\n" . 0) '("s3cret\n" . 0))
    (should (equal (runbook-test-status "multi") "DONE"))
    (should (equal (runbook-test-block-states "multi") "DONE DONE DONE"))
    (should (equal (runbook-test-property "multi" "EXIT") "0"))
    (should (equal (runbook-test-property "multi" "VERDICT") "pass"))
    (should (equal (runbook-test-property "multi" "ATTEMPTS") "1"))
    (should (equal (runbook-test-block-results "multi" 1) ": one\n"))
    (should (equal (runbook-test-block-results "multi" 2) ": two\n"))
    (should (equal (runbook-test-block-results "multi" 3) ": output not stored (sensitive block)\n"))
    (should-not (string-match-p "header of block" (runbook-test-disk-text file)))
    (let ((log (runbook-test-disk-text (expand-file-name "book.d/multi.log" dir))))
      (should (string-match-p "^# ==== block 1 of 3: exit 0$" log))
      (should (string-match-p "^# ==== block 2 of 3: exit 0, pass$" log))
      (should (string-match-p "^# shell: bash$" log))
      (should (string-match-p "^# shell: sh, set -eu$" log))
      (should (string-match-p "^one$" log))
      (should (string-match-p "\\[output not stored: sensitive block\\]" log))
      (should-not (string-match-p "s3cret" log)))))

(ert-deftest runbook-test-whole-step-run-stops-at-failed-expect ()
  (runbook-test-with-book runbook-test-multi-book
    (runbook-test-run-blocks "multi" nil '("one\n" . 0) '("three\n" . 0) '("s3cret\n" . 0))
    (let ((run (car runbook-test-runs)))
      (should-not (runbook-block-run-exit (nth 2 (runbook-run-blocks run)))))
    (should (equal (runbook-test-status "multi") "FAIL"))
    (should (equal (runbook-test-block-states "multi") "DONE FAIL TODO"))
    (should (equal (runbook-test-property "multi" "VERDICT") "fail: block 2: missing \"two\""))
    (should (equal (runbook-test-block-results "multi" 2) ": three\n"))
    (should-not (runbook-test-block-results "multi" 3))
    (should (string-match-p "^# ==== block 3 of 3: not run$"
                            (runbook-test-disk-text (expand-file-name "book.d/multi.log" dir))))))

(ert-deftest runbook-test-whole-step-run-stops-at-failed-command ()
  (runbook-test-with-book runbook-test-multi-book
    (runbook-test-run-blocks "multi" nil '("all\n" . 0) '("two\n" . 0) '("three\n" . 0))
    (should (equal (runbook-test-status "multi") "DONE"))
    (runbook-test-run-blocks "multi" nil '("broken\n" . 1) '("two\n" . 0))
    (should (equal (runbook-test-status "multi") "FAIL"))
    (should (equal (runbook-test-block-states "multi") "FAIL TODO TODO"))
    (should (equal (runbook-test-property "multi" "EXIT") "1"))
    (should (equal (runbook-test-property "multi" "ATTEMPTS") "2"))
    (should (equal (runbook-test-block-results "multi" 1) ": broken\n"))
    ;; Blocks the run did not reach lose the results of the earlier run.
    (should-not (runbook-test-block-results "multi" 2))
    (should-not (runbook-test-block-results "multi" 3))
    (should (string-match-p "all" (runbook-test-disk-text (expand-file-name "book.d/multi.1.log" dir))))))

(ert-deftest runbook-test-single-block-runs-complete-a-step ()
  (runbook-test-with-book runbook-test-multi-book
    (runbook-test-run-blocks "multi" 1 '("one\n" . 0))
    (should (equal (runbook-test-status "multi") "NEXT"))
    (should (equal (runbook-test-block-states "multi") "DONE TODO TODO"))
    (should-not (runbook-test-block-results "multi" 2))
    (runbook-test-run-blocks "multi" 2 '("nope\n" . 0))
    (should (equal (runbook-test-status "multi") "FAIL"))
    (should (equal (runbook-test-block-states "multi") "DONE FAIL TODO"))
    (runbook-test-run-blocks "multi" 2 '("two\n" . 0))
    (should (equal (runbook-test-status "multi") "NEXT"))
    (runbook-test-run-blocks "multi" 3 '("three\n" . 0))
    (should (equal (runbook-test-status "multi") "DONE"))
    (should (equal (runbook-test-block-states "multi") "DONE DONE DONE"))
    (should (equal (runbook-test-property "multi" "ATTEMPTS") "4"))
    (should (equal (runbook-test-block-results "multi" 1) ": one\n"))))

(ert-deftest runbook-test-markers-split-across-chunks ()
  (runbook-test-with-book runbook-test-multi-book
    (let ((runbook-run-function #'runbook-test-deferred-runner)
          replies)
      (runbook--start (current-buffer) (runbook-resolve-step "multi"))
      (let* ((run (car runbook-test-runs))
             (nonce (runbook-run-nonce run))
             (stream (concat "==> header\n" (runbook--marker nonce 'start 1)
                             "one\r\n" (runbook--marker nonce 'end 1 0)
                             "==> header\n" (runbook--marker nonce 'start 2)
                             "\e[1mtwo\e[0m\r\n" (runbook--marker nonce 'end 2 0)
                             (runbook--marker nonce 'start 3)
                             "three\r\n" (runbook--marker nonce 'end 3 0))))
        (setf (runbook-run-send-function run) (lambda (reply) (push reply replies)))
        (dotimes (i (length stream))
          (runbook-run-receive run (substring stream i (1+ i))))
        (should (equal replies (list (format "go-%s\r" nonce) (format "go-%s\r" nonce))))
        (should (equal (runbook-run-finish run 0) "DONE"))))
    (should (equal (runbook-test-block-results "multi" 1) ": one\n"))
    (should (equal (runbook-test-block-results "multi" 2) ": two\n"))))

(ert-deftest runbook-test-capture-function-sees-output-up-to-each-marker ()
  (runbook-test-with-book runbook-test-multi-book
    (let ((runbook-run-function #'runbook-test-deferred-runner)
          (received "")
          (chunk "")
          shown)
      (runbook--start (current-buffer) (runbook-resolve-step "multi"))
      (let* ((run (car runbook-test-runs))
             (nonce (runbook-run-nonce run))
             (stream (concat "==> header\n" (runbook--marker nonce 'start 1)
                             "\e[1mone\e[0m\r\n" (runbook--marker nonce 'end 1 0)
                             "==> header\n" (runbook--marker nonce 'start 2)
                             "two, cut off\r\n")))
        (setf (runbook-run-send-function run) #'ignore
              (runbook-run-capture-function run)
              (lambda (kind tail)
                ;; What a terminal fed up to the marker would have got.
                (push (cons kind (substring (concat received chunk)
                                            0 (- (+ (length received) (length chunk)) tail)))
                      shown)
                (and (eq kind 'end) "captured\n")))
        (dolist (piece (seq-partition stream 7))
          (setq chunk piece)
          (runbook-run-receive run piece)
          (setq received (concat received piece)
                chunk ""))
        (runbook-run-finish run 1)
        (should (equal (reverse shown)
                       (list (cons 'start (concat "==> header\n" (runbook--marker nonce 'start 1)))
                             (cons 'end (concat "==> header\n" (runbook--marker nonce 'start 1)
                                                "\e[1mone\e[0m\r\n" (runbook--marker nonce 'end 1 0)))
                             (cons 'start (substring stream 0 (- (length stream) (length "two, cut off\r\n"))))
                             (cons 'end stream))))
        ;; Raw output is not kept when the runner captures it.
        (should-not (cl-some #'runbook-block-run-chunks (runbook-run-blocks run)))))
    (should (equal (runbook-test-block-results "multi" 1) ": captured\n"))
    (should (equal (runbook-test-block-results "multi" 2) ": captured\n"))))

(ert-deftest runbook-test-marker-of-another-run-is-output ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-run "first" (concat "hello\n" (runbook--marker "0000" 'end 1 0) "after\n") 0)
    (should (equal (runbook-test-status "first") "DONE"))
    (should (string-match-p "^: after$" (runbook-test-disk-text file)))))

(ert-deftest runbook-test-driver-script-runs-blocks-in-order ()
  (runbook-test-with-book runbook-test-multi-book
    (let ((runbook-run-function #'runbook-test-deferred-runner))
      (runbook--start (current-buffer) (runbook-resolve-step "multi"))
      (let* ((run (car runbook-test-runs))
             (nonce (runbook-run-nonce run))
             (driver (car (runbook-run-environment run))))
        (should (equal (runbook-run-shell run) "bash"))
        (should (equal (runbook-run-command run) "eval \"$RUNBOOK_DRIVER\""))
        (should (string-prefix-p "RUNBOOK_DRIVER=unset RUNBOOK_DRIVER\n" driver))
        (should (string-match-p (regexp-quote "sh -c set\\ -eu'\n'echo\\ one") driver))
        (should (string-match-p (regexp-quote "bash -c echo\\ two") driver))
        ;; It waits for a reply between blocks, not after the last one.
        (should (= 2 (cl-count-if (lambda (line) (string-search (concat "go-" nonce) line))
                                  (split-string driver "\n"))))
        (runbook-run-finish run 1)))))

(ert-deftest runbook-test-preview-of-whole-step-and-block ()
  (runbook-test-with-book runbook-test-multi-book
    (goto-char (runbook-find-step "multi"))
    (should (save-current-buffer (runbook--ctrl-c-ctrl-c)))
    (with-current-buffer "*runbook*"
      (let ((text (runbook-test-visible-text)))
        (should (string-match-p "^multi — Several blocks    attempt 1$" text))
        (should (string-match-p "\nblock 1\n    echo one\n  ▸ details\n" text))
        (should (string-match-p "\nblock 2\n    echo two\n    ⚠ errexit off\n  ▸ details\n" text))
        (should (string-match-p "\nblock 3\n    echo three\n    ⚠ sensitive\n  ▸ details\n" text)))
      (should (string-match-p "all 3 blocks in order, stopping at the first that fails"
                              (buffer-string))))
    (set-buffer (get-file-buffer file))
    (runbook-test-preview-block "multi" 2)
    (with-current-buffer "*runbook*"
      (let ((text (runbook-test-visible-text)))
        (should (string-match-p "^multi — Several blocks    attempt 1, block 2 of 3 only$" text))
        (should-not (string-match-p "^block 1" text))
        (should (string-match-p "^    echo two$" text)))
      (let ((runbook-run-function (runbook-test-runner (cons "two\n" 0))))
        (runbook-preview-run)))
    (set-buffer (get-file-buffer file))
    (should (equal (runbook-test-block-states "multi") "TODO DONE TODO"))))

(ert-deftest runbook-test-block-states-are-kept-by-hash ()
  (runbook-test-with-book runbook-test-multi-book
    (runbook-test-run-blocks "multi" nil '("one\n" . 0) '("two\n" . 0) '("s3cret\n" . 0))
    (let ((stored (runbook-test-property "multi" "BLOCKS"))
          (hashes (save-excursion (goto-char (runbook-find-step "multi"))
                                  (runbook--current-block-hashes))))
      (should (string-match-p "\\`[0-9a-f]\\{16\\}=DONE [0-9a-f]\\{16\\}=DONE [0-9a-f]\\{16\\}=DONE\\'" stored))
      (should (equal stored (mapconcat (lambda (hash) (concat hash "=DONE")) hashes " "))))
    ;; The hash covers the expanded command, the language and errexit.
    (should-not (equal (runbook-block-hash "sh" "set -eu" "echo one")
                       (runbook-block-hash "bash" "set -eu" "echo one")))
    (should-not (equal (runbook-block-hash "sh" "set -eu" "echo one")
                       (runbook-block-hash "sh" nil "echo one")))
    (should (equal (runbook-block-hash "sh" "set -eu" "echo one")
                   (runbook-block-hash "sh" "set -eu" "echo one")))))

(ert-deftest runbook-test-edited-expect-keeps-history-not-proof ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-run "first" "hello\n" 0)
    (runbook-test-replace-in-book ":expect contains \"hello\"" ":expect contains   \"hello\"")
    (should (equal (runbook-test-block-states "first") "DONE"))
    (runbook-test-replace-in-book ":expect contains   \"hello\"" ":expect contains \"other\"")
    (should (equal (runbook-test-status "first") "DONE"))
    (should (equal (runbook-test-block-states "first") "TODO"))
    (should (equal (runbook-test-property "first" "VERDICT") "pass"))
    (should (equal (runbook-test-block-results "first" 1) ": hello\n"))
    (goto-char (runbook-find-step "first"))
    (should (equal (runbook-step-summary) "exit 0, expect pass, blocks 0/1 done"))
    (runbook-test-run "first" "hello\n" 0)
    (should (equal (runbook-test-status "first") "FAIL"))
    (should (equal (runbook-test-block-states "first") "FAIL"))
    (should (string-match-p "^hello$"
                            (runbook-test-disk-text (runbook-log-file file "first" 1))))))

(ert-deftest runbook-test-legacy-block-hash-with-removed-expect-is-unverified ()
  (runbook-test-with-book
      (string-replace ":ID: first\n" ":ID: first\n:BLOCKS: 4b3d026d=DONE\n:ATTEMPTS: 1\n:EXIT: 0\n:VERDICT: pass\n"
                      (string-replace "** TODO First" "** DONE First" runbook-test-book))
    ;; The old hash for `echo hello' would also match once :expect is removed.
    (runbook-test-replace-in-book " :expect contains \"hello\"" "")
    (let ((before (runbook-test-disk-text file)))
      (should (equal (runbook-test-status "first") "DONE"))
      (should (equal (runbook-test-block-states "first") "UNKNOWN"))
      (should-not (plist-get (runbook-resolve-step "second") :blocked-by))
      (goto-char (runbook-find-step "first"))
      (should (equal (runbook-step-summary) "exit 0, expect pass, blocks 0/1 done, 1 unverified"))
      (runbook-test-preview "first")
      (with-current-buffer runbook-buffer-name
        (should (string-match-p "^      latest    UNKNOWN (unverified)$" (buffer-string))))
      (should (equal (runbook-test-disk-text file) before)))
    (runbook-test-run "first" "hello\n" 0)
    (should (equal (runbook-test-block-states "first") "DONE"))
    (should (string-match-p "\\`[0-9a-f]\\{16\\}=DONE\\'" (runbook-test-property "first" "BLOCKS")))
    (runbook-test-replace-in-book "#+begin_src sh\necho <<greeting>>" "#+begin_src sh :expect contains\necho <<greeting>>")
    (should (equal (runbook-test-block-states "first") "TODO"))
    (should (plist-get (runbook-resolve-step "first") :problems))))

(ert-deftest runbook-test-edited-block-reads-as-todo ()
  (runbook-test-with-book runbook-test-multi-book
    (runbook-test-run-blocks "multi" nil '("one\n" . 0) '("two\n" . 0) '("s3cret\n" . 0))
    (should (equal (runbook-test-status "multi") "DONE"))
    (runbook-test-replace-in-book "echo two" "echo two again")
    (should (equal (runbook-test-block-states "multi") "DONE TODO DONE"))
    (should (equal (plist-get (cadr (plist-get (runbook-resolve-step "multi") :blocks)) :state) "TODO"))
    (let ((old-hash (runbook-block-hash "bash" nil "echo two" nil '((contains . "two")))))
      (should (string-search old-hash (runbook-test-property "multi" "BLOCKS")))
      ;; The next write drops the state of the old text.
      (runbook-test-run-blocks "multi" 1 '("one\n" . 0))
      (should-not (string-search old-hash (runbook-test-property "multi" "BLOCKS"))))
    (should (equal (runbook-test-status "multi") "NEXT"))
    (runbook-test-run-blocks "multi" 2 '("two again\n" . 0))
    (should (equal (runbook-test-status "multi") "DONE"))))

(ert-deftest runbook-test-reordered-blocks-keep-their-states ()
  (runbook-test-with-book runbook-test-multi-book
    (runbook-test-run-blocks "multi" nil '("one\n" . 0) '("nope\n" . 0))
    (should (equal (runbook-test-block-states "multi") "DONE FAIL TODO"))
    ;; Swap the sources of the first and the second block.
    (let ((one "#+begin_src sh\necho one\n#+end_src")
          (two "#+begin_src bash :expect contains \"two\" :errexit no\necho two\n#+end_src"))
      (runbook-test-replace-in-book one "PLACEHOLDER")
      (runbook-test-replace-in-book two one)
      (runbook-test-replace-in-book "PLACEHOLDER" two))
    (should (equal (runbook-test-block-states "multi") "FAIL DONE TODO"))
    (should (equal (runbook-test-status "multi") "FAIL"))
    (runbook-test-run-blocks "multi" 1 '("two\n" . 0))
    (should (equal (runbook-test-block-states "multi") "DONE DONE TODO"))
    (should (equal (runbook-test-block-results "multi" 1) ": two\n"))
    (should (equal (runbook-test-status "multi") "NEXT"))))

(ert-deftest runbook-test-inserted-block-reads-as-todo ()
  (runbook-test-with-book runbook-test-multi-book
    (runbook-test-run-blocks "multi" nil '("one\n" . 0) '("two\n" . 0) '("s3cret\n" . 0))
    (runbook-test-replace-in-book "Some text between the blocks.\n"
                                  "Some text between the blocks.\n#+begin_src sh\necho new\n#+end_src\n")
    (should (equal (runbook-test-block-states "multi") "DONE TODO DONE DONE"))
    (runbook-test-preview-block "multi" 2)
    (with-current-buffer "*runbook*"
      (should (string-match-p "^      latest    TODO (block [0-9a-f]\\{16\\})$" (buffer-string))))
    (runbook-test-run-blocks "multi" 2 '("new\n" . 0))
    (should (equal (runbook-test-block-states "multi") "DONE DONE DONE DONE"))
    (should (equal (runbook-test-block-results "multi" 2) ": new\n"))
    (should (equal (runbook-test-status "multi") "DONE"))))

(ert-deftest runbook-test-one-block-step-states ()
  (runbook-test-with-book runbook-test-book
    ;; An old heading without :BLOCKS: still controls workflow, but
    ;; cannot prove what the command or its expectation used to be.
    (goto-char (runbook-find-step "first"))
    (runbook--set-status "DONE")
    (org-entry-put nil "ATTEMPTS" "1")
    (should (equal (runbook-test-block-states "first") "UNKNOWN"))
    (should (equal (plist-get (car (plist-get (runbook-resolve-step "first") :blocks)) :state) "UNKNOWN"))
    (should-not (plist-get (runbook-resolve-step "second") :blocked-by))
    (runbook--set-status "FAIL")
    (should (equal (runbook-test-block-states "first") "UNKNOWN"))
    (runbook--set-status "TODO")
    (should (equal (runbook-test-block-states "first") "TODO"))
    ;; A run stores it, so a block added later starts as TODO beside it.
    (runbook-test-run "first" "hello\n" 0)
    (should (string-match-p "\\`[0-9a-f]\\{16\\}=DONE\\'" (runbook-test-property "first" "BLOCKS")))
    (runbook-test-replace-in-book "echo <<greeting>>\n#+end_src\n"
                                  "echo <<greeting>>\n#+end_src\n#+begin_src sh\necho more\n#+end_src\n")
    (should (equal (runbook-test-block-states "first") "DONE TODO"))
    (runbook-test-run-blocks "first" 2 '("more\n" . 0))
    (should (equal (runbook-test-status "first") "DONE"))))

(ert-deftest runbook-test-partly-done-step-is-next ()
  (runbook-test-with-book runbook-test-multi-book
    (runbook-test-run-blocks "multi" 1 '("one\n" . 0))
    (should (equal (runbook-test-status "multi") "NEXT"))
    (should-not (plist-get (runbook-resolve-step "multi") :problems))))

;;; Windows and focus

(defmacro runbook-test-with-windows (&rest body)
  "Run BODY with the runbook in the selected window `book-window'.
`other-window' is a second window of the frame."
  (declare (indent 0) (debug t))
  `(save-window-excursion
     (delete-other-windows)
     (switch-to-buffer (current-buffer))
     (let* ((book-window (selected-window))
            (other-window (split-window book-window)))
       (set-window-buffer other-window (get-buffer-create "*scratch*"))
       ,@body)))

(defvar runbook-test-displays nil
  "What `runbook-test-display-in-other-window' saw, latest first.")

(defun runbook-test-display-in-other-window (buffer alist)
  "A `display-buffer' action that shows BUFFER in the other window.
It records ALIST and `display-buffer-overriding-action'."
  (push (list alist display-buffer-overriding-action) runbook-test-displays)
  (let ((window (next-window (selected-window) 'nomini)))
    (window--display-buffer buffer window 'reuse alist)))

(ert-deftest runbook-test-preview-honours-display-buffer-alist ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-with-windows
      (let ((display-buffer-alist '(("\\`\\*runbook\\*\\'" (runbook-test-display-in-other-window))))
            (runbook-test-displays nil))
        (runbook-test-goto-block "first")
        (save-current-buffer (runbook-preview))
        (should runbook-test-displays)
        (should (equal (nth 1 (car runbook-test-displays)) '(nil)))
        (should (eq (window-buffer other-window) (get-buffer runbook-buffer-name)))
        (should (eq (window-buffer book-window) (current-buffer)))))))

(defmacro runbook-test-as-if-other-frame (&rest body)
  "Run BODY as if the preview landed on another frame.
Batch Emacs has one frame, so the frame test is replaced."
  (declare (indent 0) (debug t))
  `(cl-letf (((symbol-function 'runbook--same-frame-p) #'ignore))
     ,@body))

(ert-deftest runbook-test-preview-focus-depends-on-its-frame ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-with-windows
      (let ((book (current-buffer)))
        ;; On the runbook's frame the preview gets the focus, so its keys work.
        (runbook-test-goto-block "first")
        (runbook-preview)
        (should (eq (selected-window) (get-buffer-window runbook-buffer-name)))
        (should (eq (key-binding "q") 'runbook-preview-cancel))
        ;; q closes it and goes back to the runbook.
        (runbook-preview-cancel)
        (should (eq (selected-window) book-window))
        (should (eq (current-buffer) book))
        (should-not (get-buffer runbook-buffer-name))
        ;; On another frame the focus stays in the runbook.
        (runbook-test-goto-block "first")
        (runbook-test-as-if-other-frame
          (runbook-preview))
        (should (eq (selected-window) book-window))
        (should (get-buffer-window runbook-buffer-name))))))

(ert-deftest runbook-test-preview-reuses-the-runbook-window ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-with-windows
      (set-window-buffer other-window (get-buffer-create runbook-buffer-name))
      (runbook-test-goto-block "first")
      (save-current-buffer (runbook-preview))
      (should (= (length (window-list)) 2))
      (should (eq (window-buffer other-window) (get-buffer runbook-buffer-name)))
      ;; The default pops up a window when none shows the buffer.
      (select-window book-window)
      (set-window-buffer other-window (get-buffer "*scratch*"))
      (runbook-test-goto-block "second")
      (save-current-buffer (runbook-preview))
      (should (get-buffer-window runbook-buffer-name)))))

(ert-deftest runbook-test-ret-in-the-runbook-runs-the-previewed-step ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-with-windows
      (runbook-test-goto-block "first")
      (should (eq (key-binding (kbd "RET")) 'org-return))
      ;; For a preview on another frame, RET in the runbook runs it.
      (runbook-test-as-if-other-frame
        (runbook-preview))
      (should (eq (key-binding (kbd "RET")) 'runbook-run-previewed))
      ;; Only in the previewed step.
      (save-excursion
        (goto-char (runbook-find-step "second"))
        (should (eq (key-binding (kbd "RET")) 'org-return)))
      (let ((runbook-run-function (runbook-test-runner (cons "hello\n" 0))))
        (call-interactively (key-binding (kbd "RET"))))
      (should (equal (runbook-test-status "first") "DONE"))
      (should runbook-test-runs)
      ;; The preview has gone, so RET is Org's again.
      (should (eq (key-binding (kbd "RET")) 'org-return)))))

(defun runbook-test-runner-in-window (window)
  "Return a runner that shows its terminal in WINDOW and keeps running."
  (lambda (run)
    (push run runbook-test-runs)
    (let ((terminal (get-buffer-create runbook-buffer-name)))
      (set-window-buffer window terminal)
      (setf (runbook-run-terminal run) terminal))))

(ert-deftest runbook-test-focus-moves-to-the-terminal-and-back ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-with-windows
      (let ((book (current-buffer)))
        (runbook-test-goto-block "first")
        (let ((runbook-run-function (runbook-test-runner-in-window other-window)))
          (runbook--start book (runbook-resolve-step "first")))
        (should (eq (selected-window) other-window))
        (let ((run (car runbook-test-runs)))
          (runbook-test-feed-block run 1 "hello\n" 0)
          (runbook-run-finish run 0)
          ;; When the run ends nothing moves.
          (should (eq (selected-window) other-window))
          (runbook-terminal-finished run (runbook-run-terminal run)))
        ;; n closes the terminal, goes back to the runbook's window, folds
        ;; the done step and moves on to the next one.
        (with-current-buffer runbook-buffer-name
          (runbook-terminal-next))
        (should-not (get-buffer runbook-buffer-name))
        (should (eq (selected-window) book-window))
        (should (eq (current-buffer) book))
        (should (equal (org-entry-get nil "ID") "second"))
        (save-excursion
          (goto-char (runbook-find-step "first"))
          (forward-line 1)
          (should (org-invisible-p)))
        ;; q closes the terminal and goes back to the runbook too.
        (let* ((terminal-window (split-window book-window))
               (runbook-run-function (runbook-test-runner-in-window terminal-window)))
          (runbook--start book (runbook-resolve-step "second"))
          (should (eq (selected-window) terminal-window))
          (let ((run (car runbook-test-runs)))
            (runbook-test-feed-block run 1 "x\n" 0)
            (runbook-run-finish run 0)
            (runbook-terminal-finished run (runbook-run-terminal run)))
          (with-current-buffer runbook-buffer-name
            (runbook-terminal-close))
          ;; The split window falls back to the runbook too; either way the
          ;; focus is on the runbook.
          (should (eq (window-buffer (selected-window)) book))
          (should-not (get-buffer runbook-buffer-name)))))))

(ert-deftest runbook-test-preview-details-toggle ()
  (runbook-test-with-book runbook-test-multi-book
    (goto-char (runbook-find-step "multi"))
    (runbook-preview)
    (with-current-buffer "*runbook*"
      (should (= (length (runbook--details-overlays)) 4))
      (should (cl-every (lambda (overlay) (overlay-get overlay 'invisible))
                        (runbook--details-overlays)))
      ;; TAB on a block shows its details only.
      (goto-char (point-min))
      (search-forward "echo two")
      (runbook-preview-toggle-details)
      (let ((text (runbook-test-visible-text)))
        (should (string-match-p "^  ▾ details\n      expect    contains \"two\"$" text))
        (should-not (string-match-p "expect    (none)" text)))
      ;; TAB on the details line hides them again.
      (search-forward "details")
      (runbook-preview-toggle-details)
      (should-not (string-match-p "expect" (runbook-test-visible-text)))
      ;; S-TAB shows all, then hides all.
      (runbook-preview-toggle-all-details)
      (should (cl-notany (lambda (overlay) (overlay-get overlay 'invisible))
                         (runbook--details-overlays)))
      (should-not (string-match-p "▸" (runbook-test-visible-text)))
      (runbook-preview-toggle-all-details)
      (should (cl-every (lambda (overlay) (overlay-get overlay 'invisible))
                        (runbook--details-overlays)))
      (should (eq (key-binding (kbd "TAB")) 'runbook-preview-toggle-details))
      (should (eq (key-binding (kbd "<backtab>")) 'runbook-preview-toggle-all-details)))))

(ert-deftest runbook-test-preview-wraps-long-lines ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-preview "first")
    (with-current-buffer runbook-buffer-name
      (should-not truncate-lines)
      (should-not truncate-partial-width-windows)
      (should word-wrap)
      (goto-char (point-min))
      (search-forward "echo hello")
      (should (equal (get-text-property (1- (point)) 'wrap-prefix) "      ")))))

;;; Order, hand changes, new steps

(ert-deftest runbook-test-unfinished-earlier-steps-block ()
  (runbook-test-with-book (concat runbook-test-book "* TODO Third\n:PROPERTIES:\n:ID: third\n:END:\n#+begin_src sh\ntrue\n#+end_src\n")
    (cl-flet ((problems (id) (plist-get (runbook-resolve-step id) :problems)))
      (should (equal (problems "second")
                     '("blocked by step first (TODO): run it first, mark it CNCL, or C-u C-c C-c to run out of order")))
      (should-error (runbook-test-run "second" "x" 0) :type 'user-error)
      (should (equal (runbook-test-status "second") "TODO"))
      (goto-char (runbook-find-step "first"))
      (runbook--set-status "NEXT")
      (should (string-prefix-p "blocked by step first (NEXT)" (car (problems "second"))))
      (should (= (length (problems "third")) 2))
      ;; Done and skipped steps, and headings without a keyword, don't block.
      (runbook--set-status "DONE")
      (should-not (problems "second"))
      (goto-char (runbook-find-step "second"))
      (runbook--set-status "CNCL")
      (should-not (problems "third")))))

(ert-deftest runbook-test-prefix-runs-out-of-order ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-goto-block "second")
    (save-current-buffer (runbook--ctrl-c-ctrl-c))
    (with-current-buffer runbook-buffer-name
      (should (string-match-p "^✗ blocked by step first (TODO)" (runbook-test-visible-text)))
      (should-error (runbook-preview-run) :type 'user-error))
    (let ((current-prefix-arg '(4)))
      (save-current-buffer (runbook--ctrl-c-ctrl-c)))
    (with-current-buffer runbook-buffer-name
      (let ((text (runbook-test-visible-text)))
        (should (string-match-p "^⚠ OUT OF ORDER: runs before unfinished first (TODO)$" text))
        (should-not (string-match-p "✗" text)))
      (should (string-match-p "RET: run" header-line-format))
      (let ((runbook-run-function (runbook-test-runner (cons "s3cret\n" 0))))
        (runbook-preview-run)))
    (should (equal (runbook-test-status "second") "DONE"))
    (should (equal (runbook-test-status "first") "TODO"))))

(ert-deftest runbook-test-run-keeps-colours ()
  (runbook-test-with-book runbook-test-book
    (let ((runbook-run-function #'runbook-test-deferred-runner))
      (runbook--start (current-buffer) (runbook-resolve-step "first"))
      (let ((environment (runbook-run-environment (car runbook-test-runs))))
        (should (equal (length environment) 1))
        (should (string-prefix-p "RUNBOOK_DRIVER=" (car environment)))
        (should-not (cl-find-if (lambda (entry) (string-prefix-p "TERM=" entry)) environment)))
      (runbook-run-finish (car runbook-test-runs) 1))))

(ert-deftest runbook-test-status-set-by-hand ()
  (runbook-test-with-book runbook-test-book
    (runbook-test-run "first" "nope\n" 1)
    (should (equal (runbook-test-status "first") "FAIL"))
    ;; The runner's own changes are not marked.
    (should-not (runbook-test-property "first" "SET_BY"))
    (goto-char (runbook-find-step "first"))
    (org-todo "DONE")
    (should (equal (runbook-test-property "first" "SET_BY") "hand"))
    (should (string-match-p "\\`\\[[0-9]\\{4\\}-[0-9]\\{2\\}-[0-9]\\{2\\} .* [0-9]\\{2\\}:[0-9]\\{2\\}\\]\\'"
                            (runbook-test-property "first" "SET_AT")))
    (should (equal (runbook-step-hand-note) "DONE (by hand; last run failed, exit 1)"))
    (should (string-prefix-p "DONE (by hand; last run failed, exit 1)"
                             (substring (runbook-test-heading-summary "first") 3)))
    (runbook-test-preview "second")
    (with-current-buffer runbook-buffer-name
      (should (string-match-p "^on " (runbook-test-visible-text))))
    (runbook-test-preview "first")
    (with-current-buffer runbook-buffer-name
      (should (string-match-p "^status DONE (by hand; last run failed, exit 1)$"
                              (runbook-test-visible-text))))
    ;; A hand change that agrees with the last run says just that.
    (goto-char (runbook-find-step "first"))
    (org-todo "FAIL")
    (should (equal (runbook-step-hand-note) "FAIL (by hand)"))
    ;; The next run clears it.
    (runbook-test-run "first" "hello\n" 0)
    (should-not (runbook-test-property "first" "SET_BY"))
    (should-not (runbook-test-property "first" "SET_AT"))
    (should (equal (runbook-test-status "first") "DONE"))))

(ert-deftest runbook-test-first-run-clears-new-tag ()
  (runbook-test-with-book (replace-regexp-in-string "^\\*\\* TODO First step$" "** TODO First step :new:"
                                                    runbook-test-book)
    (goto-char (runbook-find-step "first"))
    (should (member "new" (org-get-tags nil t)))
    (should (assoc "new" org-tag-faces))
    (runbook-test-run "first" "hello\n" 0)
    (goto-char (runbook-find-step "first"))
    (should-not (member "new" (org-get-tags nil t)))
    (should-not (string-match-p ":new:" (runbook-test-disk-text file)))))

;;; Variables

(defconst runbook-test-vars-book "\
#+PROPERTY: VAR-greeting hello
#+PROPERTY: VAR-target
* Find the key
:PROPERTIES:
:VAR-dev:
:VAR-serial:
:END:
** TODO List keys
:PROPERTIES:
:ID: find-key
:END:
#+begin_src sh :extract (dev \"^\\\\(/dev/hidraw[0-9]+\\\\):\") (serial \"serial \\\\([0-9]+\\\\)\")
fido2-token -L
#+end_src
** TODO Use the key
:PROPERTIES:
:ID: use-key
:END:
#+begin_src sh
echo \"$dev ${serial} $greeting $own\"
#+end_src
* Elsewhere
:PROPERTIES:
:VAR-greeting: hi
:END:
** TODO A sibling phase's step
:PROPERTIES:
:ID: sibling
:END:
#+begin_src sh
echo \"$greeting $serial\"
#+end_src
")

(defun runbook-test-variable (resolution name)
  "Return the variable NAME of RESOLUTION."
  (cl-find name (plist-get resolution :variables)
           :key (lambda (variable) (plist-get variable :name)) :test #'equal))

(defun runbook-test-done (&rest ids)
  "Mark the steps IDS done, as if they ran."
  (save-excursion
    (dolist (id ids)
      (goto-char (runbook-find-step id))
      (runbook--set-status "DONE"))))

(ert-deftest runbook-test-variables-follow-babel-scoping ()
  (runbook-test-with-book runbook-test-vars-book
    (let ((use (runbook-resolve-step "use-key" nil t))
          (sibling (runbook-resolve-step "sibling" nil t)))
      ;; A step gets the variables its commands mention, from its own
      ;; heading, its ancestors or the file; $own is its own variable.
      (should (equal (mapcar (lambda (variable) (plist-get variable :name)) (plist-get use :variables))
                     '("dev" "serial" "greeting")))
      (should (equal (plist-get (runbook-test-variable use "greeting") :value) "hello"))
      (should (equal (plist-get (runbook-test-variable use "greeting") :source) "#+PROPERTY: VAR-greeting"))
      ;; The nearest declaration wins.
      (should (equal (plist-get (runbook-test-variable sibling "greeting") :value) "hi"))
      (should (equal (plist-get (runbook-test-variable sibling "greeting") :source)
                     ":VAR-greeting: on \"Elsewhere\""))
      ;; Nothing passes between siblings: serial is declared in another phase.
      (should-not (runbook-test-variable sibling "serial"))
      (should-not (plist-get sibling :problems))
      ;; Empty slots are unresolved and refuse the run.
      (let ((problems (plist-get use :problems)))
        (should (= (length problems) 2))
        (should (string-prefix-p "dev is unresolved: :VAR-dev: on \"Find the key\" is empty" (car problems)))
        (should (string-prefix-p "serial is unresolved: :VAR-serial: on \"Find the key\" is empty" (cadr problems))))
      (should-error (runbook-test-run "use-key" "x" 0) :type 'user-error))))

(ert-deftest runbook-test-shell-assignment-does-not-fill-empty-slot ()
  (runbook-test-with-book "* Phase
:PROPERTIES:
:VAR-temporal_ip:
:END:
** TODO Inspect the fixture
:PROPERTIES:
:ID: inspect
:END:
#+begin_src bash
temporal_ip=$(printf %s sample)
printf '%s\\n' \"$temporal_ip\"
#+end_src
"
    (runbook-test-preview "inspect")
    (with-current-buffer runbook-buffer-name
      (let ((preview (runbook-test-visible-text)))
        (should (string-match-p "^✗ temporal_ip is unresolved: :VAR-temporal_ip: on \"Phase\" is empty" preview))
        (dolist (hint '("shell assignments do not fill runbook slots" ":extract in an earlier block"
                        ":INPUT in an earlier step" "remove the declaration"))
          (should (string-search hint preview)))))
    (should-error (runbook-test-run "inspect" "sample\n" 0) :type 'user-error)
    (should-not runbook-test-runs)
    (runbook-test-replace-in-book ":VAR-temporal_ip:\n" "")
    (let ((resolution (runbook-resolve-step "inspect")))
      (should-not (plist-get resolution :problems))
      (should-not (runbook-test-variable resolution "temporal_ip")))))

(ert-deftest runbook-test-uppercase-and-generated-declarations-are-refused ()
  (runbook-test-with-book "\
* Phase
:PROPERTIES:
:VAR-Dev: x
:VAR-sl_tmp: /tmp
:VAR-pin+secret: 1
:END:
** TODO Step
:PROPERTIES:
:ID: step
:END:
#+begin_src sh
true
#+end_src
* TODO Outside
:PROPERTIES:
:ID: outside
:END:
#+begin_src sh
true
#+end_src
"
    (should (equal (plist-get (runbook-resolve-step "step") :problems)
                   '(":VAR-Dev: on \"Phase\": runbook variables are lowercase shell names"
                     ":VAR-sl_tmp: on \"Phase\": sl_tmp is set by the runner, not declared"
                     ":VAR-pin+secret: on \"Phase\": only +sensitive may follow a variable's name")))
    ;; Only steps that see them are refused.
    (should-not (plist-get (runbook-resolve-step "outside" nil t) :problems))))

(ert-deftest runbook-test-extract-fills-the-declared-slot ()
  (runbook-test-with-book runbook-test-vars-book
    ;; The preview names the slot each target fills.
    (runbook-test-preview "find-key")
    (with-current-buffer runbook-buffer-name
      (should (string-match-p (concat "^    fido2-token -L\n"
                                      "    → dev into :VAR-dev: on \"Find the key\"\n"
                                      "    → serial into :VAR-serial: on \"Find the key\"\n")
                              (runbook-test-visible-text))))
    (runbook-test-run "find-key" "\e[1m/dev/hidraw3\e[0m: serial 1234 (YubiKey)\r\n" 0)
    (should (equal (runbook-test-status "find-key") "DONE"))
    (should (equal (runbook-test-property "find-key" "VERDICT") "pass"))
    ;; Group 1 of each regexp, from the output without escape codes, into
    ;; the nearest ancestor that declares it.
    (let ((disk (runbook-test-disk-text file)))
      (should (string-match-p "^:VAR-dev: /dev/hidraw3$" disk))
      (should (string-match-p "^:VAR-serial: 1234$" disk))
      (should (string-match-p "^:SET_BY-dev: find-key$" disk)))
    (let* ((use (runbook-resolve-step "use-key"))
           (dev (runbook-test-variable use "dev")))
      (should-not (plist-get use :problems))
      (should (equal (plist-get dev :value) "/dev/hidraw3"))
      (should (equal (runbook-describe-variable dev)
                     "dev = /dev/hidraw3 ← :VAR-dev: on \"Find the key\", set by find-key")))
    ;; The preview names each variable's slot and the step that filled it.
    (runbook-test-preview "use-key")
    (with-current-buffer runbook-buffer-name
      (should (string-match-p "^dev = /dev/hidraw3 ← :VAR-dev: on \"Find the key\", set by find-key$"
                              (runbook-test-visible-text)))
      (should (string-match-p "^greeting = hello ← #\\+PROPERTY: VAR-greeting$" (runbook-test-visible-text))))
    ;; A re-run overwrites the slot.
    (runbook-test-run "find-key" "/dev/hidraw5: serial 99\n" 0)
    (should (string-match-p "^:VAR-dev: /dev/hidraw5$" (runbook-test-disk-text file)))
    (should (string-match-p "^:VAR-serial: 99$" (runbook-test-disk-text file)))))

(ert-deftest runbook-test-extract-whole-match-and-file-slot ()
  (runbook-test-with-book "\
#+PROPERTY: VAR-version
* TODO Read the version
:PROPERTIES:
:ID: version
:END:
#+begin_src sh :extract (version \"v[0-9.]+\")
tool --version
#+end_src
"
    (runbook-test-run "version" "tool v1.2.3 (build 7)\n" 0)
    (should (equal (runbook-test-status "version") "DONE"))
    (should (string-match-p "^#\\+PROPERTY: VAR-version v1\\.2\\.3$" (runbook-test-disk-text file)))
    (should (string-match-p "^#\\+PROPERTY: SET_BY-version version$" (runbook-test-disk-text file)))))

(ert-deftest runbook-test-extract-target-needs-a-slot ()
  (runbook-test-with-book "\
* TODO No slot
:PROPERTIES:
:ID: no-slot
:END:
#+begin_src sh :extract (dev \"x\")
true
#+end_src
* TODO Bad extract
:PROPERTIES:
:ID: bad
:VAR-dev:
:END:
#+begin_src sh :extract (Dev \"x\") (dev \"\\\\(\")
true
#+end_src
"
    (should (equal (plist-get (runbook-resolve-step "no-slot") :problems)
                   '("extract dev: no :VAR-dev: slot on the step, its ancestors or the file; declare it empty where the steps using it see it")))
    (should (string-match-p "extract Dev: runbook variables are lowercase"
                            (string-join (plist-get (runbook-resolve-step "bad" nil t) :problems))))
    (runbook-test-preview "no-slot")
    (with-current-buffer runbook-buffer-name
      (should (string-match-p "^✗ extract dev: no :VAR-dev: slot" (runbook-test-visible-text))))))

(ert-deftest runbook-test-parse-extract ()
  (should (equal (runbook-parse-extract nil) nil))
  (should (equal (runbook-parse-extract "(dev \"^\\\\(/dev/hidraw[0-9]+\\\\)\") (pin \"[0-9]+\")")
                 '(("dev" . "^\\(/dev/hidraw[0-9]+\\)") ("pin" . "[0-9]+"))))
  (should-error (runbook-parse-extract "dev \"x\"") :type 'user-error)
  (should-error (runbook-parse-extract "(dev \"x\") (dev \"y\")") :type 'user-error)
  (should-error (runbook-parse-extract "(sl_tmp \"x\")") :type 'user-error)
  (should-error (runbook-parse-extract "(dev \"\\\\(\")") :type 'user-error)
  (should (equal (runbook-extract-matches "^\\(/dev/[a-z0-9]+\\)" "/dev/a1 x\n/dev/b2 y\n/dev/a1 z")
                 '("/dev/a1" "/dev/b2")))
  (should (equal (runbook-extract-matches "v[0-9]" "v1 v2") '("v1" "v2")))
  (should (equal (runbook-extract-matches "V[0-9]" "v1") nil)))

(ert-deftest runbook-test-extract-several-matches-make-a-checkbox-list ()
  (runbook-test-with-book runbook-test-vars-book
    (runbook-test-run "find-key" "/dev/hidraw3: serial 1\n/dev/hidraw5: serial 1\n" 0)
    ;; The run passed; dev waits for a choice, serial had one value.
    (should (equal (runbook-test-status "find-key") "DONE"))
    (let ((disk (runbook-test-disk-text file)))
      (should (string-match-p "^:VAR-dev:$" disk))
      (should (string-match-p "^:VAR-serial: 1$" disk))
      (should (string-match-p (concat "^#\\+RESULTS:\n: /dev/hidraw3: serial 1\n: /dev/hidraw5: serial 1\n"
                                      "#\\+attr_runbook: :extract dev\n"
                                      "- \\[ \\] /dev/hidraw3\n"
                                      "- \\[ \\] /dev/hidraw5\n")
                              disk)))
    (should (string-match-p "dev is unresolved" (string-join (plist-get (runbook-resolve-step "use-key") :problems))))
    ;; A completing-read is offered at once; picking ticks the item.
    (should (timer--function (car (cl-remove-if-not (lambda (timer) (eq (timer--function timer) #'runbook--offer-choices))
                                                    timer-list))))
    (let ((asked nil))
      (cl-letf (((symbol-function 'completing-read)
                 (lambda (_prompt collection &rest _) (setq asked collection) "/dev/hidraw5")))
        (runbook-test-run-timers))
      (should (equal asked '("/dev/hidraw3" "/dev/hidraw5"))))
    (let ((disk (runbook-test-disk-text file)))
      (should (string-match-p "^- \\[ \\] /dev/hidraw3\n- \\[X\\] /dev/hidraw5$" disk))
      (should (string-match-p "^:VAR-dev: /dev/hidraw5$" disk)))
    (should-not (plist-get (runbook-resolve-step "use-key") :problems))
    ;; C-c C-c on another item ticks it instead.
    (goto-char (point-min))
    (search-forward "- [ ] /dev/hidraw3")
    (should (runbook--ctrl-c-ctrl-c))
    (let ((disk (runbook-test-disk-text file)))
      (should (string-match-p "^- \\[X\\] /dev/hidraw3\n- \\[ \\] /dev/hidraw5$" disk))
      (should (string-match-p "^:VAR-dev: /dev/hidraw3$" disk)))
    ;; On the ticked one it unticks it: the slot is empty again.
    (goto-char (point-min))
    (search-forward "- [X] /dev/hidraw3")
    (should (runbook--ctrl-c-ctrl-c))
    (should (string-match-p "^:VAR-dev:$" (runbook-test-disk-text file)))
    ;; A re-run with one match replaces the list.
    (runbook-test-run "find-key" "/dev/hidraw7: serial 1\n" 0)
    (let ((disk (runbook-test-disk-text file)))
      (should-not (string-match-p "attr_runbook" disk))
      (should (string-match-p "^:VAR-dev: /dev/hidraw7$" disk)))))

(defun runbook-test-run-timers ()
  "Run the timers that are due."
  (accept-process-output nil 0.01))

(ert-deftest runbook-test-extract-no-match-asks-for-a-value ()
  (runbook-test-with-book runbook-test-vars-book
    ;; Cancelled: the step stays failed.
    (runbook-test-run "find-key" "/dev/hidraw3: no serial\n" 0)
    (should (equal (runbook-test-status "find-key") "FAIL"))
    (should (equal (runbook-test-property "find-key" "VERDICT") "fail: extract: no match for serial"))
    (cl-letf (((symbol-function 'read-string) (lambda (&rest _) (signal 'quit nil))))
      (runbook-test-run-timers))
    (should (equal (runbook-test-status "find-key") "FAIL"))
    (should (string-match-p "^:VAR-serial:$" (runbook-test-disk-text file)))
    ;; A typed value fills the slot, and the step is done.
    (runbook-test-run "find-key" "/dev/hidraw3: no serial\n" 0)
    (cl-letf (((symbol-function 'read-string) (lambda (&rest _) "4242")))
      (runbook-test-run-timers))
    (should (equal (runbook-test-status "find-key") "DONE"))
    (should (equal (runbook-test-property "find-key" "VERDICT") "pass"))
    (should (equal (runbook-test-block-states "find-key") "DONE"))
    (let ((disk (runbook-test-disk-text file)))
      (should (string-match-p "^:VAR-serial: 4242$" disk))
      (should (string-match-p "^:VAR-dev: /dev/hidraw3$" disk)))))

(defconst runbook-test-sensitive-book "\
* Keys
:PROPERTIES:
:VAR-pin+sensitive:
:VAR-token+sensitive:
:VAR-name+sensitive: alice-the-admin
:END:
** TODO Enter the PIN
:PROPERTIES:
:ID: enter-pin
:INPUT: pin+sensitive
:END:
** TODO Make a token
:PROPERTIES:
:ID: make-token
:END:
#+begin_src bash :sensitive t :extract (token \"^token: \\\\(.*\\\\)$\")
make-token
#+end_src
** TODO Use them
:PROPERTIES:
:ID: use
:END:
#+begin_src bash
echo \"pin $pin, token $token, name $name\"
#+end_src
")

(ert-deftest runbook-test-input-step-fills-its-slot ()
  (runbook-test-with-book (concat runbook-test-vars-book "\
* Ask
:PROPERTIES:
:VAR-host:
:END:
** TODO Name the host
:PROPERTIES:
:ID: name-host
:INPUT: host
:END:
** TODO Use it
:PROPERTIES:
:ID: use-host
:END:
#+begin_src sh
ssh \"$host\" true
#+end_src
")
    (runbook-test-done "find-key" "use-key" "sibling")
    (goto-char (runbook-find-step "name-host"))
    ;; Cancelling leaves it unchanged.
    (cl-letf (((symbol-function 'read-string) (lambda (&rest _) (signal 'quit nil))))
      (should (eq (condition-case nil (runbook--ctrl-c-ctrl-c) (quit 'quit)) 'quit)))
    (should (equal (runbook-test-status "name-host") "TODO"))
    (cl-letf (((symbol-function 'read-string) (lambda (prompt &rest _)
                                               (should (equal prompt "host (Name the host): "))
                                               "sitri")))
      (goto-char (runbook-find-step "name-host"))
      (should (runbook--ctrl-c-ctrl-c)))
    (should (equal (runbook-test-status "name-host") "DONE"))
    (should (string-match-p "^:VAR-host: sitri\n:SET_BY-host: name-host$" (runbook-test-disk-text file)))
    (should (equal (runbook-describe-variable (runbook-test-variable (runbook-resolve-step "use-host") "host"))
                   "host = sitri ← :VAR-host: on \"Ask\", set by name-host"))
    ;; Run again, it overwrites the slot.
    (cl-letf (((symbol-function 'read-string) (lambda (&rest _) "furfur")))
      (goto-char (runbook-find-step "name-host"))
      (runbook--ctrl-c-ctrl-c))
    (should (string-match-p "^:VAR-host: furfur$" (runbook-test-disk-text file)))))

(ert-deftest runbook-test-input-step-problems ()
  (runbook-test-with-book "\
* Keys
:PROPERTIES:
:VAR-pin+sensitive:
:VAR-host:
:END:
** TODO Plain into sensitive
:PROPERTIES:
:ID: plain
:INPUT: pin
:END:
** TODO Sensitive into plain
:PROPERTIES:
:ID: secret
:INPUT: host+sensitive
:END:
** TODO No slot
:PROPERTIES:
:ID: none
:INPUT: user
:END:
"
    (cl-flet ((problems (id) (plist-get (runbook-resolve-step id nil t) :problems)))
      (should (equal (problems "plain")
                     '("input pin: its slot :VAR-pin+sensitive: on \"Keys\" is sensitive; write :INPUT: pin+sensitive")))
      (should (equal (problems "secret")
                     '("input host: a sensitive value needs a :VAR-host+sensitive: slot, not :VAR-host: on \"Keys\"")))
      (should (string-match-p "input user: no :VAR-user: slot" (car (problems "none")))))
    ;; With problems C-c C-c shows them rather than asking.
    (goto-char (runbook-find-step "plain"))
    (cl-letf (((symbol-function 'read-passwd) (lambda (&rest _) (error "Asked"))))
      (save-current-buffer (runbook--ctrl-c-ctrl-c)))
    (with-current-buffer runbook-buffer-name
      (should (string-match-p "^✗ input pin: its slot" (runbook-test-visible-text))))))

(ert-deftest runbook-test-sensitive-values-stay-off-the-file ()
  (runbook-test-with-book runbook-test-sensitive-book
    (cl-letf (((symbol-function 'read-passwd) (lambda (&rest _) (copy-sequence "123456"))))
      (goto-char (runbook-find-step "enter-pin"))
      (runbook--ctrl-c-ctrl-c))
    (should (equal (runbook-test-status "enter-pin") "DONE"))
    ;; Extracted from a sensitive block, from the output in memory.
    (runbook-test-run "make-token" "token: tok-very-secret\n" 0)
    (should (equal (runbook-test-status "make-token") "DONE"))
    (let ((disk (runbook-test-disk-text file))
          (store (runbook--store-file (runbook--file-key))))
      (should (string-match-p "^:VAR-pin\\+sensitive: ••••$" disk))
      (should (string-match-p "^:VAR-token\\+sensitive: ••••$" disk))
      (should-not (string-match-p "123456\\|tok-very-secret" disk))
      ;; The values are kept under XDG_RUNTIME_DIR, for the user only.
      (should (string-prefix-p (expand-file-name "run/runbook/" dir) store))
      (should (= (file-modes store) #o600))
      (should (= (file-modes (file-name-directory store)) #o700))
      (should (string-match-p "tok-very-secret" (runbook-test-disk-text store))))
    (let ((use (runbook-resolve-step "use")))
      (should-not (plist-get use :problems))
      (should (equal (plist-get (runbook-test-variable use "pin") :value) "123456"))
      ;; An author's literal value is only masked on display.
      (should (equal (plist-get (runbook-test-variable use "name") :value) "alice-the-admin"))
      (should (equal (runbook-describe-variable (runbook-test-variable use "pin"))
                     "pin = •••• ← :VAR-pin+sensitive: on \"Keys\", set by enter-pin")))
    (runbook-test-preview "use")
    (with-current-buffer runbook-buffer-name
      (let ((text (buffer-string)))
        (should (string-match-p "^name = •••• ← :VAR-name\\+sensitive: on \"Keys\"$" text))
        (should-not (string-match-p "123456\\|tok-very-secret\\|alice-the-admin" text))))
    ;; The block hash tells nothing about the values: it changes with them.
    (let ((hash (plist-get (car (plist-get (runbook-resolve-step "use") :blocks)) :hash)))
      (runbook-test-run "use" "pin 123456, token tok-very-secret, name alice-the-admin; 12\n" 0)
      ;; Output that shows a sensitive value of 4 characters or more is masked.
      (should (equal (runbook-test-block-results "use" 1) ": pin ••••, token ••••, name ••••; 12\n"))
      (let ((log (runbook-test-disk-text (expand-file-name "book.d/use.log" dir))))
        (should (string-match-p "^# variables:\n#   pin=••••\n#   token=••••\n#   name=••••\n" log))
        (should (string-match-p "^pin ••••, token ••••, name ••••; 12$" log))
        (should-not (string-match-p "123456\\|tok-very-secret\\|alice-the-admin" log)))
      (cl-letf (((symbol-function 'read-passwd) (lambda (&rest _) (copy-sequence "654321"))))
        (goto-char (runbook-find-step "enter-pin"))
        (runbook--ctrl-c-ctrl-c))
      (let ((block (car (plist-get (runbook-resolve-step "use") :blocks))))
        (should-not (equal (plist-get block :hash) hash))
        (should (equal (plist-get block :state) "TODO"))
        (should (plist-get block :changed)))
      (runbook-test-preview "use")
      (with-current-buffer runbook-buffer-name
        (should (string-match-p "^    ⚠ changed since last run$" (runbook-test-visible-text)))))
    ;; After a reboot the value is gone; the producer must run again.
    (delete-file (runbook--store-file (runbook--file-key)))
    (should (member "pin is unresolved: its value is no longer kept on the Emacs host; run enter-pin again"
                    (plist-get (runbook-resolve-step "use") :problems)))))

(ert-deftest runbook-test-sensitive-extract-needs-a-sensitive-slot ()
  (runbook-test-with-book "\
* Keys
:PROPERTIES:
:VAR-token:
:END:
** TODO Make a token
:PROPERTIES:
:ID: make-token
:END:
#+begin_src bash :sensitive t :extract (token \"token: \\\\(.*\\\\)\")
make-token
#+end_src
"
    (should (equal (plist-get (runbook-resolve-step "make-token") :problems)
                   '("extract token: the block is sensitive, so its slot must be :VAR-token+sensitive:, not :VAR-token: on \"Keys\"")))))

(ert-deftest runbook-test-sensitive-extract-with-several-matches-asks ()
  (runbook-test-with-book runbook-test-sensitive-book
    (runbook-test-done "enter-pin")
    (runbook-test-run "make-token" "token: aaaa1\ntoken: bbbb2\n" 0)
    ;; The values can't be listed in the file: the step fails until one is picked.
    (should (equal (runbook-test-status "make-token") "FAIL"))
    (should-not (string-match-p "aaaa1\\|bbbb2\\|attr_runbook" (runbook-test-disk-text file)))
    (cl-letf (((symbol-function 'completing-read) (lambda (&rest _) "bbbb2")))
      (runbook-test-run-timers))
    (should (equal (runbook-test-status "make-token") "DONE"))
    (should (equal (plist-get (runbook-test-variable (runbook-resolve-step "use" nil t) "token") :value)
                   "bbbb2"))))

(ert-deftest runbook-test-preamble-in-the-driver ()
  (runbook-test-with-book runbook-test-sensitive-book
    (runbook-test-done "enter-pin" "make-token")
    (goto-char (point-min))
    (search-forward ":VAR-token+sensitive:")
    (insert " it's a token")
    (cl-letf (((symbol-function 'read-passwd) (lambda (&rest _) (copy-sequence "123456"))))
      (goto-char (runbook-find-step "enter-pin"))
      (runbook--ctrl-c-ctrl-c))
    (let ((runbook-run-function #'runbook-test-deferred-runner))
      (runbook--start (current-buffer) (runbook-resolve-step "use"))
      (let* ((run (car runbook-test-runs))
             (driver (string-remove-prefix "RUNBOOK_DRIVER=" (car (runbook-run-environment run)))))
        ;; The terminal shows the assignments, sensitive values masked.
        (should (string-search (shell-quote-argument "    pin=••••\n    token=••••\n    name=••••\n    echo") driver))
        ;; The shell gets the real ones, quoted, through its environment.
        (should (string-search (concat "RUNBOOK_VARS="
                                       (shell-quote-argument "pin=123456\ntoken=it\\'s\\ a\\ token\nname=alice-the-admin\n")
                                       " bash -c "
                                       (shell-quote-argument "eval \"$RUNBOOK_VARS\"; unset RUNBOOK_VARS\nset -euo pipefail\necho"))
                               driver))
        (runbook-run-finish run 1)))))

(ert-deftest runbook-test-mask-output ()
  (should (equal (runbook-mask-output "pin 123 is 1234; 12345 too" '("123" "1234" "12345"))
                 "pin 123 is ••••; •••• too")))


;;; Manual runner

(defconst runbook-test-manual-book "\
#+PROPERTY: VAR-dev /dev/hidraw3
* Phase
:PROPERTIES:
:RUNNER: manual
:VAR-pin+sensitive: 9876
:VAR-model:
:END:
** TODO Read the key in the browser
:PROPERTIES:
:ID: browser
:END:
#+begin_src sh :expect contains \"clientPin\" :extract (model \"model: \\\\(.*\\\\)\")
fido2-token -I \"$dev\" $pin
#+end_src
** TODO Touch the key
:PROPERTIES:
:ID: touch
:END:
- [ ] The key blinks
- [ ] Touched it
** TODO Mixed
:PROPERTIES:
:ID: mixed
:END:
#+begin_src sh
true
#+end_src
#+begin_src sh :runner ghostel
true
#+end_src
")

(ert-deftest runbook-test-manual-run-copies-and-takes-a-paste ()
  (runbook-test-with-book runbook-test-manual-book
    (let ((kill-ring nil))
      (runbook-test-preview "browser")
      (with-current-buffer runbook-buffer-name
        (should (string-match-p "RET: copy the commands" header-line-format))
        (should (string-match-p "^      runner    manual: RET copies the commands" (buffer-string)))
        (should (string-match-p "^pin = •••• ← :VAR-pin\\+sensitive: on \"Phase\"$" (buffer-string)))
        (runbook-preview-run))
      ;; The commands, with the real values, are in the kill ring.
      (should (equal (car kill-ring) "dev=/dev/hidraw3\npin=9876\nfido2-token -I \"$dev\" $pin\n"))
      (should (equal (runbook-test-status "browser") "NEXT"))
      (with-current-buffer runbook-result-buffer-name
        (should (derived-mode-p 'runbook-result-mode))
        (should (eq (key-binding (kbd "C-c C-c")) 'runbook-result-done))
        ;; :expect and :extract need a paste.
        (should-error (runbook-result-done) :type 'user-error)
        (insert "options: clientPin\nmodel: YubiKey 5\npin was 9876\n")
        (runbook-result-done))
      (should-not (get-buffer runbook-result-buffer-name))
      (should (equal (runbook-test-status "browser") "DONE"))
      (should (equal (runbook-test-property "browser" "VERDICT") "pass"))
      (should-not (runbook-test-property "browser" "EXIT"))
      (should (equal (runbook-test-block-results "browser" 1)
                     ": options: clientPin\n: model: YubiKey 5\n: pin was ••••\n"))
      (should (string-match-p "^:VAR-model: YubiKey 5$" (runbook-test-disk-text file)))
      (let ((log (runbook-test-disk-text (expand-file-name "book.d/browser.log" dir))))
        (should (string-match-p "^# configured location: local " log))
        (should (string-match-p "^# run by hand (manual runner); output as pasted$" log))
        (should (string-match-p "^#   pin=••••$" log))
        (should (string-match-p "^# ==== block 1 of 1: done, pass$" log))))))

(ert-deftest runbook-test-manual-run-failed-or-not-matching ()
  (runbook-test-with-book runbook-test-manual-book
    (let ((kill-ring nil))
      (runbook--start (current-buffer) (runbook-resolve-step "browser"))
      (with-current-buffer runbook-result-buffer-name
        (runbook-result-failed))
      (should (equal (runbook-test-status "browser") "FAIL"))
      (should (equal (runbook-test-property "browser" "VERDICT") "fail: marked failed by hand"))
      ;; The pasted text is judged: a failed :expect fails it.
      (runbook--start (current-buffer) (runbook-resolve-step "browser"))
      (with-current-buffer runbook-result-buffer-name
        (insert "options: none\nmodel: x\n")
        (runbook-result-done))
      (should (equal (runbook-test-status "browser") "FAIL"))
      (should (equal (runbook-test-property "browser" "VERDICT") "fail: missing \"clientPin\""))
      ;; Killing the result buffer fails the run too.
      (runbook--start (current-buffer) (runbook-resolve-step "browser"))
      (kill-buffer runbook-result-buffer-name)
      (should-not runbook--live-runs)
      (should (equal (runbook-test-status "browser") "FAIL")))))

(ert-deftest runbook-test-manual-checklist-and-mixed-runners ()
  (runbook-test-with-book runbook-test-manual-book
    (should (string-match-p "the blocks mix runners (manual, ghostel)"
                            (string-join (plist-get (runbook-resolve-step "mixed" nil t) :problems))))
    (should (eq (plist-get (runbook-resolve-step "touch" nil t) :kind) 'checklist))
    (goto-char (runbook-find-step "touch"))
    (should-error (runbook--ctrl-c-ctrl-c) :type 'user-error)
    (search-forward "- [ ] The key blinks")
    (should (runbook--ctrl-c-ctrl-c))
    (should (equal (runbook-test-status "touch") "NEXT"))
    (search-forward "- [ ] Touched it")
    (should (runbook--ctrl-c-ctrl-c))
    (should (equal (runbook-test-status "touch") "DONE"))
    (should (string-match-p "^\\*\\* DONE Touch the key\n\\(?:.*\n\\)*- \\[X\\] The key blinks\n- \\[X\\] Touched it$"
                            (runbook-test-disk-text file)))))


;;; Where

(ert-deftest runbook-test-where-directory ()
  (should (equal (runbook-where-directory "sitri:/srv/x" "/base/") "/ssh:sitri:/srv/x"))
  (should (equal (runbook-where-directory "root@sitri:" "/base/") "/ssh:root@sitri:"))
  (should (equal (runbook-where-directory "/sudo::/etc" "/base/") "/sudo::/etc"))
  (should (equal (runbook-where-directory "/ssh:a|sudo:b:/etc" "/base/") "/ssh:a|sudo:b:/etc"))
  (should (equal (runbook-where-directory "/var/tmp" "/base/") "/var/tmp/"))
  (should (equal (runbook-where-directory "sub" "/base/") "/base/sub/"))
  (should-error (runbook-where-directory "sitri:$dir" "/base/") :type 'user-error))

(ert-deftest runbook-test-where-from-properties-and-header ()
  (runbook-test-with-book "\
#+PROPERTY: WHERE furfur:/srv
* Phase
:PROPERTIES:
:WHERE: sitri:
:END:
** TODO Inherited
:PROPERTIES:
:ID: inherited
:END:
#+begin_src sh
echo \"$sl_tmp\"
#+end_src
** TODO Header wins
:PROPERTIES:
:ID: header
:END:
#+begin_src sh :where /var/tmp
true
#+end_src
* TODO File level
:PROPERTIES:
:ID: file-level
:END:
#+begin_src sh
true
#+end_src
* TODO Two places
:PROPERTIES:
:ID: two-places
:END:
#+begin_src sh :where /tmp
true
#+end_src
#+begin_src sh
true
#+end_src
* TODO Variable in where
:PROPERTIES:
:ID: variable
:WHERE: host:$dir
:END:
#+begin_src sh
true
#+end_src
"
    (let ((where (plist-get (runbook-resolve-step "inherited" nil t) :where)))
      (should (equal (plist-get where :directory) "/ssh:sitri:"))
      (should (equal (plist-get where :host) "sitri"))
      (should (plist-get where :remote))
      (should (equal (plist-get where :source) ":WHERE: sitri: on \"Phase\"")))
    ;; sl_tmp is on the Emacs host.
    (should (member "sl_tmp is on the Emacs host; not available on sitri"
                    (plist-get (runbook-resolve-step "inherited" nil t) :problems)))
    (let ((where (plist-get (runbook-resolve-step "header" nil t) :where)))
      (should (equal (plist-get where :directory) "/var/tmp/"))
      (should-not (plist-get where :remote))
      (should (equal (plist-get where :source) ":where /var/tmp on the block")))
    (let ((where (plist-get (runbook-resolve-step "file-level" nil t) :where)))
      (should (equal (plist-get where :directory) "/ssh:furfur:/srv"))
      (should (equal (plist-get where :source) "#+PROPERTY: WHERE furfur:/srv")))
    (should (string-match-p "the blocks name different places"
                            (string-join (plist-get (runbook-resolve-step "two-places" nil t) :problems))))
    (should (member ":where host:$dir: no variables in :where; it is used as written"
                    (plist-get (runbook-resolve-step "variable" nil t) :problems)))
    ;; The preview says where it runs and where that came from.
    (goto-char (runbook-find-step "file-level"))
    (let ((current-prefix-arg '(4)))
      (save-current-buffer (runbook--ctrl-c-ctrl-c)))
    (with-current-buffer runbook-buffer-name
      (should (string-match-p "^on /ssh:furfur:/srv ← #\\+PROPERTY: WHERE furfur:/srv$"
                              (runbook-test-visible-text))))))

(ert-deftest runbook-test-remote-where-writes-a-driver-there ()
  (runbook-test-with-book "\
* TODO Remote
:PROPERTIES:
:ID: remote
:WHERE: /mock::/tmp
:END:
#+begin_src sh
hostname
#+end_src
"
    ;; The remote host is stood in for by files and checks on this one.
    (let ((runbook-run-function #'runbook-test-deferred-runner)
          (written nil))
      (cl-letf (((symbol-function 'runbook--run-directory) (lambda (_where) "/mock::/tmp/"))
                ((symbol-function 'executable-find) (lambda (&rest _) "/bin/sh"))
                ((symbol-function 'runbook--write-remote-driver)
                 (lambda (directory script) (setq written (cons directory script)) "/mock::/tmp/runbook-driver-x")))
        (runbook--start (current-buffer) (runbook-resolve-step "remote")))
      (let ((run (car runbook-test-runs)))
        (should (equal (car written) "/mock::/tmp/"))
        (should (string-prefix-p "rm -f -- \"$0\"\n" (cdr written)))
        (should (equal (runbook-run-command run) "exec bash /tmp/runbook-driver-x"))
        (should-not (runbook-run-environment run))
        (runbook-run-finish run 1)))))


(ert-deftest runbook-test-log-separates-emacs-host-from-tramp-location ()
  (runbook-test-with-book "\
* TODO Remote
:PROPERTIES:
:ID: remote
:WHERE: /ssh:fixture-account@runbook-remote.example:/srv/fixture-token
:VAR-token+sensitive: fixture-token
:END:
#+begin_src sh
echo \"$token\"
#+end_src
"
    ;; Mock only the operations that would need a connection.
    (cl-letf (((symbol-function 'runbook--run-directory)
               (lambda (where) (file-name-as-directory (plist-get where :directory))))
              ((symbol-function 'executable-find) (lambda (&rest _) "/bin/sh"))
              ((symbol-function 'runbook--write-remote-driver)
               (lambda (directory _script) (concat directory "runbook-driver-x"))))
      (runbook-test-run "remote" "fixture-token\n" 0))
    (let ((log (runbook-test-disk-text (runbook-log-file file "remote"))))
      (should (string-match-p (concat "^# Emacs host: " (regexp-quote (system-name)) "$") log))
      (should (string-match-p "^# execution location: TRAMP (ssh) runbook-remote\\.example:/srv/••••/$" log))
      (should (string-match-p "^••••$" log))
      (should-not (string-match-p "fixture-account\\|fixture-token" log)))))


;;; sl_tmp

(ert-deftest runbook-test-sl-tmp-lives-until-the-runbook-is-finished ()
  (runbook-test-with-book "\
* TODO Write a file
:PROPERTIES:
:ID: write
:END:
#+begin_src sh
echo x > \"$sl_tmp/x\"
#+end_src
* TODO Use sl_row
:PROPERTIES:
:ID: row
:END:
#+begin_src sh
echo \"$sl_row\"
#+end_src
"
    (let* ((resolution (runbook-resolve-step "write"))
           (tmp (runbook-test-variable resolution "sl_tmp")))
      (should (equal (plist-get tmp :value)
                     (expand-file-name "tmp/" (runbook-runtime-directory (runbook--file-key)))))
      (should (string-prefix-p (expand-file-name "run/runbook/" dir) (plist-get tmp :value)))
      (should-not (file-exists-p (plist-get tmp :value)))
      (should (member "sl_row is unresolved: the step is not in a matrix row"
                      (plist-get (runbook-resolve-step "row" nil t) :problems)))
      ;; Created on first use.
      (runbook-test-run "write" "" 0)
      (should (file-directory-p (plist-get tmp :value)))
      (should (= (file-modes (plist-get tmp :value)) #o700))
      (runbook-clean-tmp)
      (should-not (file-exists-p (plist-get tmp :value)))
      (runbook-test-run "write" "" 0)
      (should (file-directory-p (plist-get tmp :value)))
      ;; Removed once every step is done or skipped.
      (goto-char (runbook-find-step "row"))
      (org-todo "CNCL")
      (should-not (file-exists-p (plist-get tmp :value))))))


;;; The variables demo

(defconst runbook-test-variables-demo
  (expand-file-name "../examples/sl-335-demo.org"
                    (file-name-directory (or load-file-name buffer-file-name)))
  "The example runbook of variables, input, manual steps and :where.")

(ert-deftest runbook-test-variables-demo-walkthrough ()
  (runbook-test-with-book (with-temp-buffer
                            (insert-file-contents runbook-test-variables-demo)
                            (buffer-string))
    (runbook-test-run "has-fido2-token" "/run/current-system/sw/bin/fido2-token\n" 0)
    (should (equal (runbook-test-status "has-fido2-token") "DONE"))
    (should (equal (plist-get (plist-get (runbook-resolve-step "find-key") :where) :source)
                   ":WHERE: ~/ on \"Find the key\""))
    ;; Two keys: a list to pick from.
    (runbook-test-run "find-key" "/dev/hidraw3: vendor=0x1050, product=0x0407 (Yubico YubiKey OTP+FIDO+CCID)\n/dev/hidraw7: vendor=0x1050, product=0x0407 (Yubico YubiKey OTP+FIDO+CCID)\n" 0)
    (should (string-match-p "^- \\[ \\] /dev/hidraw3\n- \\[ \\] /dev/hidraw7$" (runbook-test-disk-text file)))
    (cl-letf (((symbol-function 'completing-read) (lambda (&rest _) "/dev/hidraw7")))
      (runbook-test-run-timers))
    (runbook-test-preview "check-pin")
    (with-current-buffer runbook-buffer-name
      (should (string-match-p "^dev = /dev/hidraw7 ← :VAR-dev: on \"Find the key\", set by find-key$"
                              (runbook-test-visible-text))))
    (runbook-test-run "check-pin" "options: rk, up, noplat, clientPin\n" 0)
    (should (equal (runbook-test-status "check-pin") "DONE"))
    (goto-char (runbook-find-step "touch-key"))
    (dolist (item '("- [ ] The key is still plugged in" "- [ ] Touched it"))
      (search-forward item)
      (runbook--ctrl-c-ctrl-c))
    (should (equal (runbook-test-status "touch-key") "DONE"))
    (cl-letf (((symbol-function 'read-passwd) (lambda (&rest _) (copy-sequence "hunter22"))))
      (goto-char (runbook-find-step "type-passphrase"))
      (runbook--ctrl-c-ctrl-c))
    (should (equal (runbook-test-status "type-passphrase") "DONE"))
    (runbook-test-preview "show-values")
    (with-current-buffer runbook-buffer-name
      (should (string-match-p "^secret = •••• ← :VAR-secret\\+sensitive: on \"Find the key\", set by type-passphrase$"
                              (runbook-test-visible-text))))
    (runbook-test-run "show-values" "key at /dev/hidraw7; the passphrase has 8 characters: hunter22\n" 0)
    (should (equal (runbook-test-block-results "show-values" 1)
                   ": key at /dev/hidraw7; the passphrase has 8 characters: ••••\n"))
    (should-not (string-search "hunter22" (runbook-test-disk-text file)))
    (should-not (string-search "hunter22" (runbook-test-disk-text (expand-file-name "book.d/show-values.log" dir))))
    (let ((resolution (runbook-resolve-step "remote-hostname")))
      (should-not (plist-get resolution :problems))
      (should (equal (plist-get resolution :where)
                     (list :host "claude-nixos-config" :directory "/rpc:claude-nixos-config:/tmp"
                           :value "/rpc:claude-nixos-config:/tmp"
                           :source "#+PROPERTY: WHERE /rpc:claude-nixos-config:/tmp" :remote t :given t))))))

(provide 'runbook-tests)
;;; runbook-tests.el ends here
