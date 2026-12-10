;;; runbook.el --- Run Org runbooks step by step -*- lexical-binding: t; -*-

;; Version: 0.1.0
;; Package-Requires: ((emacs "30.1"))

;;; Commentary:

;; A runbook is an Org file that holds a procedure a human runs by hand
;; and its execution state.  A step is a heading with a TODO keyword from
;; `runbook-todo-keywords' and a stable :ID: property; it holds one shell
;; src block.  `runbook-mode' turns \\`C-c C-c' on such a block into a
;; preview of exactly what would run, and RET in the preview runs it in a
;; fresh interactive terminal on the Emacs host (`runbook-run-function').
;;
;; The outcome goes back into the file: the TODO keyword (DONE or FAIL),
;; the :ATTEMPTS:, :EXIT: and :VERDICT: properties, and the last lines of
;; output as #+RESULTS.  The full output of every attempt is kept in
;; FILE.d/<id>.log next to the file.
;;
;; Resolution (`runbook-resolve-step') is a pure function of the buffer,
;; so tools other than the preview can report the same answer.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'org)
(require 'org-element)
(require 'org-fold)
(require 'ob-core)
(require 'org-src)
(require 'autorevert)

(defvar runbook-mode)

(defgroup runbook nil
  "Run Org runbooks step by step."
  :group 'org)

(defcustom runbook-results-lines 20
  "Number of output lines a step keeps in its #+RESULTS."
  :type 'natnum)

(autoload 'runbook-ghostel-run "runbook-ghostel")

(defcustom runbook-run-function #'runbook-ghostel-run
  "Function that runs a step's command.
It is called with a `runbook-run' and must run `runbook-run-command'
with the shell `runbook-run-shell' in `runbook-run-directory' on the
Emacs host.  It passes every chunk of raw output to
`runbook-run-receive' and calls `runbook-run-finish' once with the exit
status when the command ends."
  :type 'function)

(defconst runbook-todo-keywords '("TODO" "RUN" "FAIL" "|" "DONE" "SKIP")
  "The TODO keyword sequence of a runbook; the keyword is a step's status.")

(defconst runbook--statuses (remove "|" runbook-todo-keywords))

(defconst runbook--finished-statuses '("DONE" "SKIP")
  "Statuses of steps that are out of the way of the following steps.")

(defconst runbook--blocking-statuses '("FAIL" "RUN")
  "Statuses of steps that stop the following steps from running.")

(defconst runbook--shells
  '(("sh" . "sh") ("bash" . "bash") ("zsh" . "zsh") ("shell" . nil))
  "Src block languages a step can use, and the shell that runs each.
nil stands for `shell-file-name'.")

(defconst runbook--expect-kinds '(contains not_contains regex lines))


;;; Steps

(defun runbook-step-status-p (keyword)
  "Return non-nil if KEYWORD is a runbook step status."
  (member keyword runbook--statuses))

(defun runbook-steps ()
  "Return the steps of the current buffer in document order.
Each step is a plist with :id (nil when the heading has none), :title,
:status, :attempts and :pos, the position of its heading."
  (org-with-wide-buffer
   (goto-char (point-min))
   (let (steps)
     (while (re-search-forward org-outline-regexp-bol nil t)
       (let ((status (org-get-todo-state)))
         (when (runbook-step-status-p status)
           (push (list :id (org-entry-get nil "ID")
                       :title (org-get-heading t t t t)
                       :status status
                       :attempts (runbook--attempts)
                       :pos (line-beginning-position))
                 steps)))
       (end-of-line))
     (nreverse steps))))

(defun runbook--attempts ()
  "Return the :ATTEMPTS: of the heading at point as a number."
  (let ((value (org-entry-get nil "ATTEMPTS")))
    (if (and value (string-match-p "\\`[0-9]+\\'" value))
        (string-to-number value)
      0)))

(defun runbook-find-step (id)
  "Return the heading position of the step with ID, or signal a `user-error'."
  (let ((matches (cl-remove-if-not (lambda (step) (equal (plist-get step :id) id))
                                   (runbook-steps))))
    (cond ((null matches) (user-error "No step with :ID: %s" id))
          ((cdr matches) (user-error "Several steps have :ID: %s" id))
          (t (plist-get (car matches) :pos)))))

(defun runbook--step-heading-at-point ()
  "Return the heading position of the step around point, or nil."
  (save-excursion
    (when (and (ignore-errors (org-back-to-heading t))
               (runbook-step-status-p (org-get-todo-state)))
      (point))))

(defun runbook--entry-src-blocks ()
  "Return the src blocks in the entry at point, without its subheadings.
Each is the position of its #+begin_src line."
  (save-excursion
    (org-back-to-heading t)
    (let ((end (save-excursion (outline-next-heading) (point)))
          (case-fold-search t)
          blocks)
      (forward-line 1)
      (while (re-search-forward "^[ \t]*#\\+begin_src[ \t]" end t)
        (let ((element (save-excursion (beginning-of-line) (org-element-at-point))))
          (when (eq (org-element-type element) 'src-block)
            (push (org-element-post-affiliated element) blocks)
            (goto-char (org-element-end element)))))
      (nreverse blocks))))

(defun runbook-sidecar-directory (file)
  "Return the directory next to FILE that holds its run logs."
  (concat (file-name-sans-extension file) ".d/"))

(defun runbook-log-file (file id &optional attempt)
  "Return the log of step ID of the runbook FILE.
Without ATTEMPT, the log of the latest attempt; with it, the log kept
from that earlier attempt."
  (expand-file-name (if attempt (format "%s.%d.log" id attempt) (format "%s.log" id))
                    (runbook-sidecar-directory file)))


;;; Resolution

(defun runbook-default-where (file)
  "Return where a step of the runbook FILE runs when it names no place.
A plist with :host, :directory and :source.  Steps always run on the
Emacs host: in the runbook's directory when FILE is local, in the home
directory when FILE is remote."
  (let ((host (system-name)))
    (if (and file (file-remote-p file))
        (list :host host
              :directory (let ((default-directory "/")) (expand-file-name "~/"))
              :source "default: home directory on the Emacs host (the runbook is remote)")
      (list :host host
            :directory (if file
                           (file-name-directory (expand-file-name file))
                         (let ((default-directory "/")) (expand-file-name "~/")))
            :source "default: the runbook's directory on the Emacs host"))))

(defun runbook-parse-expect (value)
  "Parse the :expect header argument VALUE into a list of checks.
VALUE is either a plain string, which the output must contain, or
pairs of a kind and its argument, all of which must hold:

  contains \"text\"      the output contains text
  not_contains \"text\"  the output does not contain text
  regex \"re\"           an Emacs regexp matches somewhere in the output
  lines N              the output has N non-empty lines; N may also be
                       a string with a comparison, such as \">=2\"

Return a list of (KIND . ARG); signal `user-error' on a malformed VALUE."
  (let ((value (if (stringp value) value (and value (format "%s" value)))))
    (cond
     ((or (null value) (string-blank-p value)) nil)
     ((not (memq (ignore-errors (car (read-from-string value))) runbook--expect-kinds))
      (list (cons 'contains value)))
     (t
      (let ((pos 0) checks)
        (while (string-match-p "[^ \t\n]" value pos)
          (pcase-let* ((`(,kind . ,after-kind) (read-from-string value pos))
                       (`(,arg . ,after-arg)
                        (condition-case nil
                            (read-from-string value after-kind)
                          (end-of-file (user-error ":expect %s needs an argument" kind)))))
            (setq pos after-arg)
            (push (cons kind (runbook--expect-argument kind arg)) checks)))
        (nreverse checks))))))

(defun runbook--expect-argument (kind arg)
  "Validate ARG of the :expect check KIND and return its parsed form."
  (pcase kind
    ((or 'contains 'not_contains)
     (unless (stringp arg) (user-error ":expect %s needs a string, not %S" kind arg))
     arg)
    ('regex
     (unless (stringp arg) (user-error ":expect regex needs a string, not %S" arg))
     (condition-case err
         (progn (string-match-p arg "") arg)
       (invalid-regexp (user-error ":expect regex %S is invalid: %s" arg (cadr err)))))
    ('lines
     (cond ((natnump arg) (cons '= arg))
           ((and (stringp arg)
                 (string-match "\\`[ \t]*\\(<=\\|>=\\|<\\|>\\|=\\)?[ \t]*\\([0-9]+\\)[ \t]*\\'" arg))
            (cons (intern (or (match-string 1 arg) "="))
                  (string-to-number (match-string 2 arg))))
           (t (user-error ":expect lines needs a count such as 3 or \">=1\", not %S" arg))))
    (_ (user-error ":expect: unknown check %S (one of %s)" kind
                   (mapconcat #'symbol-name runbook--expect-kinds ", ")))))

(defun runbook-judge-expect (checks output)
  "Judge OUTPUT, text without terminal escapes, against CHECKS.
CHECKS is what `runbook-parse-expect' returns.  Return nil when every
check holds, else a list of strings describing the failed ones."
  (let (failures)
    (pcase-dolist (`(,kind . ,arg) checks)
      (pcase kind
        ('contains
         (unless (string-search arg output)
           (push (format "missing %S" arg) failures)))
        ('not_contains
         (when (string-search arg output)
           (push (format "unexpected %S" arg) failures)))
        ('regex
         (unless (string-match-p arg output)
           (push (format "no match for regex %S" arg) failures)))
        ('lines
         (let ((count (cl-count-if (lambda (line) (not (string-blank-p line)))
                                   (split-string output "\n")))
               (op (car arg))
               (want (cdr arg)))
           (unless (funcall (if (eq op '=) #'= (symbol-function op)) count want)
             (push (format "%d lines, expected %s%d" count (if (eq op '=) "" op) want)
                   failures))))))
    (nreverse failures)))

(defun runbook-describe-expect (checks)
  "Return CHECKS as one line for display."
  (mapconcat (pcase-lambda (`(,kind . ,arg))
               (if (eq kind 'lines)
                   (format "lines %s%d" (if (eq (car arg) '=) "" (car arg)) (cdr arg))
                 (format "%s %S" kind arg)))
             checks "; "))

(defun runbook--flag-true-p (value)
  "Return non-nil if the header argument VALUE turns a flag on."
  (and value (not (member (format "%s" value) '("no" "nil" "false" "")))))

(defun runbook-resolve-step (id)
  "Resolve the step ID of the current buffer; see `runbook-resolve-step-at'."
  (runbook-resolve-step-at (runbook-find-step id)))

(defun runbook-resolve-step-at (pos)
  "Return what running the step whose heading is at POS would do.
The result is a plist:

  :id :title :status  the step
  :attempt            the number this run would get
  :lang :shell        the block's language and the shell that runs it
                      (nil: `shell-file-name')
  :command            the command, noweb references expanded
  :noweb              names of the blocks it references
  :where              plist (:host :directory :source)
  :expect             parsed :expect checks
  :sensitive          non-nil when no output may be stored
  :runner             the runner's name
  :pending            ids of earlier steps not yet done or skipped
  :problems           reasons the step cannot run; nil when it can

Nothing in the buffer or elsewhere is changed."
  (org-with-wide-buffer
   (goto-char pos)
   (let* ((id (org-entry-get nil "ID"))
          (heading-pos (point))
          (blocks (runbook--entry-src-blocks))
          (where (runbook-default-where buffer-file-name))
          problems lang shell command noweb expect sensitive (runner "ghostel")
          pending)
     (unless (and id (not (string-blank-p id)))
       (push "the step has no :ID: property" problems))
     (unless buffer-file-name
       (push "the runbook is not saved to a file" problems))
     (cond
      ((null blocks) (push "the step has no src block" problems))
      ((cdr blocks) (push "the step has several src blocks; a step holds one" problems))
      (t
       (goto-char (car blocks))
       (let* ((info (org-babel-get-src-block-info 'light))
              (params (nth 2 info)))
         (setq lang (nth 0 info))
         (if (assoc lang runbook--shells)
             (setq shell (cdr (assoc lang runbook--shells)))
           (push (format "language %s is not a shell (one of %s)" lang
                         (mapconcat #'car runbook--shells ", "))
                 problems))
         (setq noweb (runbook--noweb-names (nth 1 info)))
         (setq command
               (condition-case err
                   (let ((org-babel-noweb-error-all-langs t))
                     (org-babel-expand-noweb-references info))
                 (error
                  (push (format "noweb: %s" (error-message-string err)) problems)
                  (nth 1 info))))
         (setq expect
               (condition-case err
                   (runbook-parse-expect (cdr (assq :expect params)))
                 (user-error (push (error-message-string err) problems) nil)))
         (setq sensitive (runbook--flag-true-p (cdr (assq :sensitive params))))
         (when-let* ((value (cdr (assq :runner params))))
           (setq runner (format "%s" value))
           (unless (equal runner "ghostel")
             (push (format "runner %s is not supported; only ghostel" runner) problems)))
         (dolist (unsupported '(:where :dir :var))
           (when (assq unsupported params)
             (push (format "%s is not supported yet" unsupported) problems))))))
     (dolist (step (runbook-steps))
       (when (< (plist-get step :pos) heading-pos)
         (let ((status (plist-get step :status))
               (name (or (plist-get step :id) (plist-get step :title))))
           (cond ((member status runbook--blocking-statuses)
                  (push (format "blocked by step %s (%s): fix and re-run it, or mark it SKIP"
                                name status)
                        problems))
                 ((not (member status runbook--finished-statuses))
                  (push name pending))))))
     (goto-char heading-pos)
     (list :id id
           :title (org-get-heading t t t t)
           :status (org-get-todo-state)
           :attempt (1+ (runbook--attempts))
           :lang lang
           :shell shell
           :command command
           :noweb noweb
           :where where
           :expect expect
           :sensitive sensitive
           :runner runner
           :pending (nreverse pending)
           :problems (nreverse problems)))))

(defun runbook--noweb-names (body)
  "Return the names of the noweb references in BODY, in order."
  (let ((re (org-babel-noweb-wrap)) names (start 0))
    (while (string-match re body start)
      (cl-pushnew (match-string 1 body) names :test #'equal)
      (setq start (match-end 0)))
    (nreverse names)))


;;; Output

(defun runbook-clean-output (raw)
  "Return RAW terminal output as plain text.
Drops escape sequences and control characters, turns CRLF into LF and
keeps only what follows the last carriage return on a line, which is
what a terminal leaves visible."
  (let ((text raw))
    ;; OSC strings end with BEL or ST; CSI sequences end with a final byte.
    (setq text (replace-regexp-in-string "\e][^\a\e]*\\(?:\a\\|\e\\\\\\)" "" text t t))
    (setq text (replace-regexp-in-string "\e\\[[0-?]*[ -/]*[@-~]" "" text t t))
    (setq text (replace-regexp-in-string "\e[()*+][0-9A-Za-z]" "" text t t))
    (setq text (replace-regexp-in-string "\e[0-~]?" "" text t t))
    (setq text (replace-regexp-in-string "\r+\n" "\n" text t t))
    (setq text (mapconcat (lambda (line)
                            (if-let* ((cr (cl-position ?\r line :from-end t)))
                                (substring line (1+ cr))
                              line))
                          (split-string text "\n")
                          "\n"))
    (replace-regexp-in-string "[\0-\b\v-\x1f\x7f]" "" text t t)))

(defun runbook-trim-output (text lines &optional log-name)
  "Return the last LINES lines of TEXT without trailing blank lines.
When lines were dropped, the first line says how many, and where they
are kept when LOG-NAME is given."
  (let* ((all (split-string (string-trim-right text) "\n"))
         (all (if (equal all '("")) nil all))
         (dropped (max 0 (- (length all) lines))))
    (string-join
     (if (zerop dropped)
         all
       (cons (if log-name
                 (format "[... %d earlier lines in %s]" dropped log-name)
               (format "[... %d earlier lines]" dropped))
             (nthcdr dropped all)))
     "\n")))


;;; File synchronisation

(defun runbook--file-changed-p ()
  "Return non-nil if the current buffer's file changed since it was read."
  (and buffer-file-name
       (file-exists-p buffer-file-name)
       (not (verify-visited-file-modtime (current-buffer)))))

(defun runbook--sync-from-disk ()
  "Revert the current buffer when its file changed on disk.
Return `conflict', without reverting, when the buffer has unsaved
changes as well; nil otherwise."
  (when (runbook--file-changed-p)
    (if (buffer-modified-p)
        'conflict
      (revert-buffer t t t)
      nil)))

(defun runbook--save ()
  "Save the current buffer to its file."
  (let ((save-silently t))
    (save-buffer)))

(defun runbook--write-step (buffer id fn)
  "Call FN at the heading of step ID in BUFFER, between a revert and a save.
The buffer is reverted first when its file changed on disk.  When the
buffer also has unsaved changes the step is still updated, but the
buffer is left unsaved and a warning is shown."
  (with-current-buffer buffer
    (let ((conflict (runbook--sync-from-disk)))
      (org-with-wide-buffer
       (goto-char (runbook-find-step id))
       (funcall fn))
      (if (eq conflict 'conflict)
          (display-warning 'runbook
                           (format "%s changed on disk and has unsaved changes; step %s was updated in the buffer only"
                                   (buffer-name) id))
        (runbook--save)))))

(defun runbook--set-status (keyword)
  "Set the TODO keyword of the heading at point to KEYWORD, without logging."
  (let ((org-inhibit-logging t)
        (org-log-done nil)
        (org-todo-log-states nil)
        (org-enforce-todo-dependencies nil)
        (org-enforce-todo-checkbox-dependencies nil)
        (org-blocker-hook nil)
        (org-after-todo-state-change-hook nil)
        (inhibit-message t))
    (org-todo keyword)))


;;; Runs

(cl-defstruct (runbook-run (:constructor runbook-run--create) (:copier nil))
  "One attempt at running a step."
  file buffer id attempt command shell directory sensitive expect
  started chunks finished terminal)

(defvar runbook--live-runs nil
  "Runs started in this Emacs that have not finished.")

(defun runbook--live-run (file id)
  "Return the unfinished run of step ID of FILE, or nil."
  (cl-find-if (lambda (run) (and (equal (runbook-run-file run) file)
                                 (equal (runbook-run-id run) id)))
              runbook--live-runs))

(defun runbook--file-key ()
  "Return the current buffer's file name as runs record it."
  (expand-file-name buffer-file-name))

(defun runbook--start (buffer resolution)
  "Start the step that RESOLUTION describes in BUFFER; return the run."
  (with-current-buffer buffer
    (let ((id (plist-get resolution :id))
          (file (runbook--file-key)))
      (when-let* ((problems (plist-get resolution :problems)))
        (user-error "Step %s cannot run: %s" id (string-join problems "; ")))
      (when (runbook--live-run file id)
        (user-error "Step %s is already running" id))
      (when (and (runbook--file-changed-p) (buffer-modified-p))
        (user-error "%s changed on disk and has unsaved changes; save or revert it first"
                    (buffer-name)))
      (let ((run (runbook-run--create
                  :file file
                  :buffer buffer
                  :id id
                  :attempt (plist-get resolution :attempt)
                  :command (plist-get resolution :command)
                  :shell (or (plist-get resolution :shell) shell-file-name)
                  :directory (plist-get (plist-get resolution :where) :directory)
                  :sensitive (plist-get resolution :sensitive)
                  :expect (plist-get resolution :expect)
                  :started (current-time))))
        (runbook--write-step
         buffer id
         (lambda ()
           (runbook--set-status "RUN")
           (org-entry-put nil "ATTEMPTS" (number-to-string (runbook-run-attempt run)))
           (org-entry-delete nil "EXIT")
           (org-entry-delete nil "VERDICT")))
        (push run runbook--live-runs)
        (condition-case err
            (funcall runbook-run-function run)
          (error
           (runbook--finish run nil (format "runner error: %s" (error-message-string err)))
           (signal (car err) (cdr err))))
        run))))

(defun runbook-run-receive (run chunk)
  "Record CHUNK, raw output of RUN."
  (unless (runbook-run-finished run)
    (push chunk (runbook-run-chunks run))))

(defun runbook-run-finish (run exit)
  "Record that RUN ended with the status EXIT, an integer.
Write the outcome into the runbook and return the step's new status,
\"DONE\" or \"FAIL\"."
  (runbook--finish run exit nil))

(defun runbook--run-raw-output (run)
  "Return all output of RUN as decoded text."
  (decode-coding-string (apply #'concat (reverse (runbook-run-chunks run))) 'utf-8))

(defun runbook--finish (run exit error-message)
  "Finish RUN with EXIT; ERROR-MESSAGE is set when the runner failed."
  (unless (runbook-run-finished run)
    (setf (runbook-run-finished run) (current-time))
    (setq runbook--live-runs (delq run runbook--live-runs))
    (let* ((raw (runbook--run-raw-output run))
           (clean (runbook-clean-output raw))
           (failures (and (not error-message)
                          (runbook-judge-expect (runbook-run-expect run) clean)))
           (verdict (cond (error-message error-message)
                          (failures (concat "fail: " (string-join failures "; ")))
                          ((runbook-run-expect run) "pass")))
           (status (if (and (eql exit 0) (not failures) (not error-message)) "DONE" "FAIL"))
           (file (runbook-run-file run))
           (id (runbook-run-id run))
           (buffer (if (buffer-live-p (runbook-run-buffer run))
                       (runbook-run-buffer run)
                     (find-file-noselect file)))
           (log (runbook-log-file file id))
           (results (if (runbook-run-sensitive run)
                        "output not stored (sensitive step)"
                      (runbook-trim-output clean runbook-results-lines
                                           (file-relative-name log (file-name-directory file))))))
      (unless (or (runbook-run-sensitive run) error-message)
        (runbook--write-log run raw exit))
      (condition-case err
          (runbook--write-step
           buffer id
           (lambda ()
             (runbook--set-status status)
             (if exit
                 (org-entry-put nil "EXIT" (number-to-string exit))
               (org-entry-delete nil "EXIT"))
             (if verdict
                 (org-entry-put nil "VERDICT" verdict)
               (org-entry-delete nil "VERDICT"))
             (when-let* ((block (car (runbook--entry-src-blocks))))
               (goto-char block)
               (org-babel-insert-result results '("replace") (org-babel-get-src-block-info 'light)))))
        (user-error
         (display-warning 'runbook (format "Step %s finished (%s), but the runbook was not updated: %s"
                                           id status (error-message-string err)))))
      (with-current-buffer buffer
        (when runbook-mode (runbook-pace)))
      (message "Runbook step %s: %s%s" id status
               (if verdict (format " (%s)" verdict) ""))
      status)))

(defun runbook--write-log (run raw exit)
  "Write RAW, the output of RUN that ended with EXIT, to the step's log.
The log of the previous attempt is kept under its attempt number."
  (let* ((file (runbook-run-file run))
         (id (runbook-run-id run))
         (log (runbook-log-file file id)))
    (make-directory (file-name-directory log) t)
    (when (file-exists-p log)
      (let ((previous (or (runbook--log-attempt log) (1- (runbook-run-attempt run)))))
        (rename-file log (runbook-log-file file id previous) t)))
    (let ((coding-system-for-write 'utf-8-unix))
      (with-temp-file log
        (insert (format "# runbook step %s, attempt %d\n" id (runbook-run-attempt run))
                (format "# started %s on %s in %s\n"
                        (format-time-string "%F %T %z" (runbook-run-started run))
                        (system-name) (runbook-run-directory run))
                (format "# exit %s\n" exit)
                "# command:\n"
                (replace-regexp-in-string "^" "#   " (runbook-run-command run))
                "\n"
                raw)))))

(defun runbook--log-attempt (log)
  "Return the attempt number recorded in the first line of LOG, or nil."
  (with-temp-buffer
    (insert-file-contents log nil 0 200)
    (goto-char (point-min))
    (when (looking-at "# runbook step .*, attempt \\([0-9]+\\)$")
      (string-to-number (match-string 1)))))


;;; Pacing

(defun runbook--current-step (steps)
  "Return the first of STEPS that is neither done nor skipped."
  (cl-find-if-not (lambda (step) (member (plist-get step :status) runbook--finished-statuses))
                  steps))

(defun runbook--show-step (pos)
  "Reveal the step at POS: its heading, text and blocks; drawers stay folded."
  (save-excursion
    (goto-char pos)
    (org-fold-show-context 'ancestors)
    (org-fold-show-entry t)
    (let ((end (save-excursion (outline-next-heading) (point)))
          (case-fold-search t))
      (while (re-search-forward "^[ \t]*#\\+begin_\\(?:src\\|example\\)" end t)
        (org-fold-hide-block-toggle 'off t)))))

(defun runbook-pace ()
  "Fold the runbook to its pace: headings shown, the current step open.
Done and skipped steps show a one-line summary on their heading."
  (interactive)
  (save-excursion
    (org-cycle-content)
    (when-let* ((current (runbook--current-step (runbook-steps))))
      (runbook--show-step (plist-get current :pos))))
  (runbook--refresh-summaries))

(defun runbook-step-summary ()
  "Return the one-line summary of the step at point, or nil before any run."
  (let ((exit (org-entry-get nil "EXIT"))
        (verdict (org-entry-get nil "VERDICT"))
        (attempts (runbook--attempts)))
    (when (or exit verdict)
      (string-join (delq nil (list (and exit (concat "exit " exit))
                                   (and verdict (concat "expect " verdict))
                                   (and (> attempts 1) (format "attempt %d" attempts))))
                   ", "))))

(defun runbook--refresh-summaries ()
  "Show each step's summary at the end of its heading."
  (remove-overlays (point-min) (point-max) 'runbook-summary t)
  (org-with-wide-buffer
   (dolist (step (runbook-steps))
     (goto-char (plist-get step :pos))
     (when-let* ((summary (runbook-step-summary))
                 (overlay (make-overlay (line-end-position) (line-end-position))))
       (overlay-put overlay 'runbook-summary t)
       (overlay-put overlay 'after-string
                    (propertize (concat "  " summary) 'face 'shadow))))))

(defun runbook--unfinished-step-positions ()
  "Return heading positions of steps not yet done or skipped."
  (mapcar (lambda (step) (plist-get step :pos))
          (cl-remove-if (lambda (step) (member (plist-get step :status) runbook--finished-statuses))
                        (runbook-steps))))

(defun runbook-next-unfinished ()
  "Move to the next step that is not done or skipped."
  (interactive)
  (let ((here (line-beginning-position)))
    (if-let* ((pos (cl-find-if (lambda (pos) (> pos here)) (runbook--unfinished-step-positions))))
        (progn (goto-char pos) (runbook--show-step pos))
      (user-error "No unfinished step after this one"))))

(defun runbook-previous-unfinished ()
  "Move to the previous step that is not done or skipped."
  (interactive)
  (let ((here (line-beginning-position)))
    (if-let* ((pos (cl-find-if (lambda (pos) (< pos here))
                               (reverse (runbook--unfinished-step-positions)))))
        (progn (goto-char pos) (runbook--show-step pos))
      (user-error "No unfinished step before this one"))))


;;; Preview

(defvar-local runbook-preview--buffer nil
  "The runbook buffer the preview belongs to.")

(defvar-local runbook-preview--resolution nil
  "The resolution the preview shows.")

(defvar-keymap runbook-preview-mode-map
  :parent special-mode-map
  "RET" #'runbook-preview-run
  "e" #'runbook-preview-jump
  "q" #'runbook-preview-cancel)

(define-derived-mode runbook-preview-mode special-mode "Runbook-Preview"
  "Shows what running a runbook step would do.
\\<runbook-preview-mode-map>\\[runbook-preview-run] runs it, \\[runbook-preview-jump] \
jumps to the source at point, \\[runbook-preview-cancel] cancels."
  (setq truncate-lines t))

(defun runbook-preview ()
  "Preview the step at point; RET in the preview runs it."
  (interactive)
  (let ((pos (or (runbook--step-heading-at-point)
                 (user-error "Not in a runbook step (a heading with %s)"
                             (string-join runbook--statuses "/")))))
    (runbook--show-preview (current-buffer) (runbook-resolve-step-at pos))))

(defun runbook--show-preview (source resolution)
  "Display RESOLUTION of a step of the runbook buffer SOURCE."
  (let ((buffer (get-buffer-create "*runbook preview*")))
    (with-current-buffer buffer
      (runbook-preview-mode)
      (setq runbook-preview--buffer source
            runbook-preview--resolution resolution)
      (let ((inhibit-read-only t))
        (erase-buffer)
        (runbook--insert-preview resolution)
        (goto-char (point-min))))
    (pop-to-buffer buffer)))

(defun runbook--preview-field (label value &optional face)
  "Insert a preview line with LABEL and VALUE."
  (insert (propertize (format "%-10s" label) 'face 'bold)
          (if face (propertize value 'face face) value)
          "\n"))

(defun runbook--insert-preview (resolution)
  "Insert the preview text of RESOLUTION into the current buffer."
  (let ((where (plist-get resolution :where))
        (problems (plist-get resolution :problems)))
    (runbook--preview-field "Step" (format "%s  %s" (or (plist-get resolution :id) "(no id)")
                                           (plist-get resolution :title)))
    (runbook--preview-field "Status" (format "%s, attempt %d" (plist-get resolution :status)
                                             (plist-get resolution :attempt)))
    (runbook--preview-field "Runner" (format "%s (fresh interactive terminal)"
                                             (plist-get resolution :runner)))
    (runbook--preview-field "Host" (format "%s (Emacs host)" (plist-get where :host)))
    (runbook--preview-field "Directory" (plist-get where :directory))
    (runbook--preview-field "" (plist-get where :source) 'shadow)
    (runbook--preview-field "Expect" (if-let* ((expect (plist-get resolution :expect)))
                                         (runbook-describe-expect expect)
                                       "(none)"))
    (runbook--preview-field "Sensitive" (if (plist-get resolution :sensitive)
                                            "yes: output is not stored"
                                          "no"))
    (when-let* ((pending (plist-get resolution :pending)))
      (runbook--preview-field "Pending" (format "earlier steps not done: %s"
                                                (string-join pending ", "))
                              'warning))
    (dolist (problem problems)
      (runbook--preview-field "Refused" problem 'error))
    (insert "\n" (propertize (format "Command (%s%s):"
                                     (or (plist-get resolution :lang) "?")
                                     (if-let* ((shell (plist-get resolution :shell)))
                                         (format ", run by %s" shell)
                                       ""))
                             'face 'bold)
            "\n")
    (let ((start (point)))
      (insert (runbook--fontify (plist-get resolution :lang)
                                (or (plist-get resolution :command) ""))
              "\n")
      (indent-rigidly start (point) 4))
    (when-let* ((names (plist-get resolution :noweb)))
      (insert "\n" (propertize "Uses:" 'face 'bold) "\n")
      (dolist (name names)
        (insert "    " (propertize (format "<<%s>>" name) 'runbook-noweb name 'face 'link) "\n")))
    (insert "\n" (if problems
                     (propertize "This step cannot run.  e: jump to source   q: cancel" 'face 'error)
                   "RET: run   e: jump to source   q: cancel")
            "\n")))

(defun runbook--fontify (lang code)
  "Return CODE with the faces the major mode of LANG gives it."
  (let ((mode (and lang (org-src-get-lang-mode lang))))
    (if (not (fboundp mode))
        code
      (with-temp-buffer
        (insert code)
        (delay-mode-hooks (funcall mode))
        (ignore-errors (font-lock-ensure))
        (buffer-string)))))

(defun runbook-preview-run ()
  "Run the previewed step, unless it changed since the preview was shown."
  (interactive)
  (let* ((preview (current-buffer))
         (source runbook-preview--buffer)
         (shown runbook-preview--resolution)
         (id (plist-get shown :id)))
    (unless (buffer-live-p source) (user-error "The runbook buffer is gone"))
    (when-let* ((problems (plist-get shown :problems)))
      (user-error "Step cannot run: %s" (string-join problems "; ")))
    (let ((current (with-current-buffer source
                     (when (eq (runbook--sync-from-disk) 'conflict)
                       (user-error "%s changed on disk and has unsaved changes; save or revert it first"
                                   (buffer-name)))
                     (runbook-resolve-step id))))
      (if (not (equal current shown))
          (progn
            (runbook--show-preview source current)
            (message "The step changed since the preview; check it and press RET again"))
        (if-let* ((window (get-buffer-window preview)))
            (quit-window t window)
          (kill-buffer preview))
        (runbook--start source current)))))

(defun runbook-preview-jump ()
  "Jump to the source of the preview: a referenced block at point, else the step."
  (interactive)
  (let ((source runbook-preview--buffer)
        (noweb (get-text-property (point) 'runbook-noweb))
        (id (plist-get runbook-preview--resolution :id)))
    (unless (buffer-live-p source) (user-error "The runbook buffer is gone"))
    (pop-to-buffer source)
    (widen)
    (if noweb
        (let ((pos (org-babel-find-named-block noweb)))
          (unless pos (user-error "No block named %s" noweb))
          (goto-char pos))
      (goto-char (runbook-find-step id))
      (when-let* ((block (car (runbook--entry-src-blocks))))
        (goto-char block)))
    (org-fold-show-context 'ancestors)
    (org-fold-show-entry t)))

(defun runbook-preview-cancel ()
  "Close the preview without running anything."
  (interactive)
  (quit-window t))


;;; Mode

(defun runbook--ctrl-c-ctrl-c ()
  "Preview the step when \\`C-c C-c' is on a src block; nil elsewhere."
  (when (eq (org-element-type (org-element-context)) 'src-block)
    (runbook-preview)
    t))

(defun runbook--after-revert ()
  "Restore the runbook's pacing after the file was reloaded."
  (runbook-pace))

(defvar-local runbook--enabled-auto-revert nil
  "Non-nil when `runbook-mode' turned on `auto-revert-mode'.")

(defun runbook--setup-keywords ()
  "Make the runbook statuses the TODO keywords of the current buffer.
A #+TODO line in the file still takes precedence."
  (setq-local org-todo-keyword-faces
              (append '(("RUN" . warning) ("FAIL" . error) ("SKIP" . shadow))
                      org-todo-keyword-faces))
  ;; Org reads the default value of `org-todo-keywords', so it is bound
  ;; rather than made buffer-local; the keywords it derives are local.
  (let ((org-todo-keywords (list (cons 'sequence runbook-todo-keywords))))
    (org-set-regexps-and-options)
    (org-set-font-lock-defaults))
  (font-lock-refresh-defaults))

;;;###autoload
(define-minor-mode runbook-mode
  "Run the steps of an Org runbook.
\\`C-c C-c' on a step's src block previews it; RET in the preview runs
it in a terminal on the Emacs host.  At the start of a step heading the
speed keys \\`n' and \\`p' move between unfinished steps.

The buffer follows its file (also a remote one), is reverted before and
saved after every change a run makes.  Plain Babel evaluation is off,
so no block runs where the file lives."
  :lighter " Runbook"
  (if runbook-mode
      (progn
        (unless (derived-mode-p 'org-mode)
          (setq runbook-mode nil)
          (user-error "Runbook mode needs an Org buffer"))
        (runbook--setup-keywords)
        (setq-local org-babel-default-header-args
                    (cons '(:eval . "never")
                          (assq-delete-all :eval (copy-alist org-babel-default-header-args))))
        (setq-local org-use-speed-commands t)
        (setq-local org-speed-commands
                    (append '(("n" . runbook-next-unfinished)
                              ("p" . runbook-previous-unfinished))
                            org-speed-commands))
        (setq-local auto-revert-remote-files t)
        (unless auto-revert-mode
          (setq runbook--enabled-auto-revert t)
          (auto-revert-mode 1))
        (add-hook 'org-ctrl-c-ctrl-c-hook #'runbook--ctrl-c-ctrl-c nil t)
        (add-hook 'after-revert-hook #'runbook--after-revert nil t)
        (runbook-pace))
    (remove-hook 'org-ctrl-c-ctrl-c-hook #'runbook--ctrl-c-ctrl-c t)
    (remove-hook 'after-revert-hook #'runbook--after-revert t)
    (when runbook--enabled-auto-revert
      (setq runbook--enabled-auto-revert nil)
      (auto-revert-mode -1))
    (remove-overlays (point-min) (point-max) 'runbook-summary t)
    (dolist (var '(org-todo-keyword-faces org-babel-default-header-args
                   org-use-speed-commands org-speed-commands auto-revert-remote-files))
      (kill-local-variable var))
    (org-set-regexps-and-options)
    (org-set-font-lock-defaults)
    (font-lock-refresh-defaults)))

(provide 'runbook)
;;; runbook.el ends here
