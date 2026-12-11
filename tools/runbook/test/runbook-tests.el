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
       (when (get-buffer "*runbook*")
         (kill-buffer "*runbook*"))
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
    (goto-char (nth (1- index) (runbook--entry-src-blocks)))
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
    (goto-char (nth (1- index) (runbook--entry-src-blocks)))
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
    ;; Out of order, so earlier steps don't add their own problems.
    (cl-flet ((problems (id) (string-join (plist-get (runbook-resolve-step id nil t) :problems) "\n")))
      (should (string-match-p "no :ID:"
                              (string-join (plist-get (runbook-resolve-step-at (point-min)) :problems)
                                           "\n")))
      (should (equal (plist-get (runbook-resolve-step "two" 1 t) :problems) nil))
      (should (string-match-p "^block 2: language python" (problems "two")))
      (should (string-match-p "no block 3" (string-join (plist-get (runbook-resolve-step "two" 3 t) :problems))))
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
      (should (string-match-p "^# exit 0$" log))
      (should (string-match-p "^hello$" log))
      (should-not (string-match-p "\e" log)))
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
        (should (string-match-p "^      latest    TODO (block [0-9a-f]\\{8\\})$" text))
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
      (should (string-match-p "^# ==== block 2 of 3: exit 0, expect pass$" log))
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
      (should (string-match-p "\\`[0-9a-f]\\{8\\}=DONE [0-9a-f]\\{8\\}=DONE [0-9a-f]\\{8\\}=DONE\\'" stored))
      (should (equal stored (mapconcat (lambda (hash) (concat hash "=DONE")) hashes " "))))
    ;; The hash covers the expanded command, the language and errexit.
    (should-not (equal (runbook-block-hash "sh" "set -eu" "echo one")
                       (runbook-block-hash "bash" "set -eu" "echo one")))
    (should-not (equal (runbook-block-hash "sh" "set -eu" "echo one")
                       (runbook-block-hash "sh" nil "echo one")))
    (should (equal (runbook-block-hash "sh" "set -eu" "echo one")
                   (runbook-block-hash "sh" "set -eu" "echo one")))))

(ert-deftest runbook-test-edited-block-reads-as-todo ()
  (runbook-test-with-book runbook-test-multi-book
    (runbook-test-run-blocks "multi" nil '("one\n" . 0) '("two\n" . 0) '("s3cret\n" . 0))
    (should (equal (runbook-test-status "multi") "DONE"))
    (runbook-test-replace-in-book "echo two" "echo two again")
    (should (equal (runbook-test-block-states "multi") "DONE TODO DONE"))
    (should (equal (plist-get (cadr (plist-get (runbook-resolve-step "multi") :blocks)) :state) "TODO"))
    (let ((old-hash (runbook-block-hash "bash" nil "echo two")))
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
      (should (string-match-p "^      latest    TODO (block [0-9a-f]\\{8\\})$" (buffer-string))))
    (runbook-test-run-blocks "multi" 2 '("new\n" . 0))
    (should (equal (runbook-test-block-states "multi") "DONE DONE DONE DONE"))
    (should (equal (runbook-test-block-results "multi" 2) ": new\n"))
    (should (equal (runbook-test-status "multi") "DONE"))))

(ert-deftest runbook-test-one-block-step-states ()
  (runbook-test-with-book runbook-test-book
    ;; A step run before :BLOCKS: was kept for one block takes its state
    ;; from the step.
    (goto-char (runbook-find-step "first"))
    (runbook--set-status "DONE")
    (org-entry-put nil "ATTEMPTS" "1")
    (should (equal (runbook-test-block-states "first") "DONE"))
    (should (equal (plist-get (car (plist-get (runbook-resolve-step "first") :blocks)) :state) "DONE"))
    (runbook--set-status "FAIL")
    (should (equal (runbook-test-block-states "first") "FAIL"))
    (runbook--set-status "TODO")
    (should (equal (runbook-test-block-states "first") "TODO"))
    ;; A run stores it, so a block added later starts as TODO beside it.
    (runbook-test-run "first" "hello\n" 0)
    (should (string-match-p "\\`[0-9a-f]\\{8\\}=DONE\\'" (runbook-test-property "first" "BLOCKS")))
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

(ert-deftest runbook-test-run-sets-no-color ()
  (runbook-test-with-book runbook-test-book
    (let ((runbook-run-function #'runbook-test-deferred-runner))
      (runbook--start (current-buffer) (runbook-resolve-step "first"))
      (let ((environment (runbook-run-environment (car runbook-test-runs))))
        (should (member "NO_COLOR=1" environment))
        (should (member "CLICOLOR=0" environment))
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

(provide 'runbook-tests)
;;; runbook-tests.el ends here
