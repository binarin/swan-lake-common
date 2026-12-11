;;; runbook.el --- Run Org runbooks step by step -*- lexical-binding: t; -*-

;; Version: 0.1.0
;; Package-Requires: ((emacs "30.1"))

;;; Commentary:

;; A runbook is an Org file that holds a procedure a human runs by hand
;; and its execution state.  A step is a heading with a TODO keyword from
;; `runbook-todo-keywords' and a stable :ID: property; it holds one or
;; more shell src blocks, its commands in order.  `runbook-mode' turns
;; \\`C-c C-c' on a block, or on the step's heading, into a preview of
;; exactly what would run: that block, or all of them.  RET in the preview
;; runs it in one fresh interactive terminal on the Emacs host
;; (`runbook-run-function'), stopping at the first block that fails.
;;
;; The outcome goes back into the file: the TODO keyword, the :ATTEMPTS:,
;; :EXIT:, :VERDICT: and (for several blocks) :BLOCKS: properties, and the
;; last lines of each block's output as its #+RESULTS.  The full output
;; of every attempt is kept in FILE.d/<id>.log next to the file.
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

(defvar runbook--runner-writing nil
  "Non-nil while the runner changes the runbook.")

(defgroup runbook nil
  "Run Org runbooks step by step."
  :group 'org)

(defcustom runbook-results-lines 20
  "Number of output lines a step keeps in its #+RESULTS."
  :type 'natnum)

(autoload 'runbook-ghostel-run "runbook-ghostel")

(defcustom runbook-run-function #'runbook-ghostel-run
  "Function that runs a step in a terminal.
It is called with a `runbook-run' and must run `runbook-run-command'
with the shell `runbook-run-shell' in `runbook-run-directory' on the
Emacs host, with `runbook-run-environment' added to the process
environment.  It sets `runbook-run-send-function' to a function that
types a string into the terminal, passes every chunk of raw output to
`runbook-run-receive', and calls `runbook-run-finish' once with the exit
status when the command ends."
  :type 'function)

(defconst runbook-todo-keywords '("TODO" "NEXT" "FAIL" "AGNT" "|" "DONE" "CNCL")
  "The TODO keyword sequence of a runbook; the keyword is a step's status.
TODO: not started.  NEXT: the current step: running, or partly done.
FAIL: failed.  AGNT: waiting on the agent at a review point.  DONE:
done.  CNCL: skipped.")

(defconst runbook--statuses (remove "|" runbook-todo-keywords))

(defconst runbook--finished-statuses '("DONE" "CNCL")
  "Statuses of steps that are out of the way of the following steps.")

(defconst runbook--failed-statuses '("FAIL" "AGNT")
  "Statuses of steps that went wrong or wait on the agent.
Like every step not yet done or skipped, they block the following steps.")

(defconst runbook-buffer-name "*runbook*"
  "The buffer that shows the preview, then the terminal of the run.")

(defcustom runbook-display-action
  '((display-buffer-reuse-window display-buffer-pop-up-window)
    (reusable-frames . visible))
  "The `display-buffer' action that shows `runbook-buffer-name'.
It is the ordinary ACTION argument, so an entry for the buffer in
`display-buffer-alist' takes precedence.  The default reuses a window
already showing the buffer on any visible frame, else pops up a window."
  :type 'sexp)

(defun runbook--select-window (window)
  "Select WINDOW and give its frame the input focus."
  (select-frame-set-input-focus (window-frame window))
  (select-window window))

(defun runbook--show-buffer (buffer)
  "Return a window showing BUFFER, displaying it when no visible frame does.
The window is not selected."
  (or (get-buffer-window buffer 'visible)
      (display-buffer buffer runbook-display-action)))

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

(defun runbook-resolve-step (id &optional block out-of-order)
  "Resolve step ID of the current buffer; see `runbook-resolve-step-at'."
  (runbook-resolve-step-at (runbook-find-step id) block out-of-order))

(defun runbook-errexit-preamble (shell)
  "Return the line that makes SHELL stop at the first failing command.
SHELL is a program name, or nil for `shell-file-name'."
  (if (member (file-name-nondirectory (or shell shell-file-name)) '("bash" "zsh" "ksh" "mksh"))
      "set -euo pipefail"
    "set -eu"))

(defun runbook--resolve-block (pos)
  "Resolve the src block at POS.
Return (PLIST . PROBLEMS); see `runbook-resolve-step-at' for PLIST."
  (save-excursion
    (goto-char pos)
    (let* ((info (org-babel-get-src-block-info 'light))
           (params (nth 2 info))
           (lang (nth 0 info))
           (errexit (assq :errexit params))
           problems shell command expect)
      (if (assoc lang runbook--shells)
          (setq shell (cdr (assoc lang runbook--shells)))
        (push (format "language %s is not a shell (one of %s)" lang
                      (mapconcat #'car runbook--shells ", "))
              problems))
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
      (when-let* ((runner (cdr (assq :runner params))))
        (unless (equal (format "%s" runner) "ghostel")
          (push (format "runner %s is not supported; only ghostel" runner) problems)))
      (dolist (unsupported '(:where :dir :var))
        (when (assq unsupported params)
          (push (format "%s is not supported yet" unsupported) problems)))
      (let ((errexit-line (and (or (null errexit) (runbook--flag-true-p (cdr errexit)))
                               (runbook-errexit-preamble shell))))
        (cons (list :lang lang
                    :shell shell
                    :command command
                    :noweb (runbook--noweb-names (nth 1 info))
                    :expect expect
                    :sensitive (runbook--flag-true-p (cdr (assq :sensitive params)))
                    :errexit errexit-line
                    :hash (runbook-block-hash lang errexit-line command))
              (nreverse problems))))))

(defun runbook-block-hash (lang errexit command)
  "Return the short hash that identifies what a block runs.
It covers LANG, which picks the shell, the ERREXIT line and the COMMAND
after noweb expansion, so a change to any of them gives a new hash."
  (substring (secure-hash 'sha1 (string-join (list (or lang "") (or errexit "") (or command ""))
                                             "\0"))
             0 8))

(defun runbook--stored-block-states (hashes)
  "Return the block states of the step at point as an alist (HASH . STATE).
They come from its :BLOCKS:.  A step with one block, HASHES, and no
:BLOCKS: yet, takes the block's state from the step's own status."
  (if-let* ((value (org-entry-get nil "BLOCKS")))
      (delq nil (mapcar (lambda (entry)
                          (when (string-match "\\`\\([0-9a-f]+\\)=\\([A-Z]+\\)\\'" entry)
                            (cons (match-string 1 entry) (match-string 2 entry))))
                        (split-string value)))
    (let ((status (org-get-todo-state)))
      (when (and (= (length hashes) 1) (member status '("DONE" "FAIL")))
        (list (cons (car hashes) status))))))

(defun runbook--current-block-hashes ()
  "Return the hash of each src block of the step at point, in order."
  (mapcar (lambda (position) (plist-get (car (runbook--resolve-block position)) :hash))
          (runbook--entry-src-blocks)))

(defun runbook-step-block-states ()
  "Return the latest state of each src block of the step at point, in order.
States are kept by block hash, so a block edited since its last run, or
one never run, is TODO."
  (let* ((hashes (runbook--current-block-hashes))
         (stored (runbook--stored-block-states hashes)))
    (mapcar (lambda (hash) (or (cdr (assoc hash stored)) "TODO")) hashes)))

(defun runbook-resolve-step-at (pos &optional block out-of-order)
  "Return what running the step whose heading is at POS would do.
With BLOCK, a 1-based index, only that src block of the step runs;
without it, all of them in order, stopping at the first that fails.
Every earlier step not yet done or skipped blocks the run, unless
OUT-OF-ORDER is non-nil: then the run goes ahead of them on purpose.
The result is a plist:

  :id :title :status  the step
  :attempt            the number this run would get
  :scope              `all' or the index of the one block that runs
  :block-count        how many src blocks the step has
  :blocks             what runs, in order; each a plist:
    :index              the block's 1-based place in the step
    :lang :shell        its language and the shell that runs it
                        (nil: `shell-file-name')
    :command            the command, noweb references expanded
    :noweb              names of the blocks it references
    :expect             parsed :expect checks
    :sensitive          non-nil when no output may be stored
    :errexit            the line run before the command, or nil
                        when the block says `:errexit no'
    :hash               `runbook-block-hash' of what the block runs
    :state              its latest state by that hash: DONE, FAIL
                        or TODO (never run, or edited since)
  :where              plist (:host :directory :source)
  :runner             the runner's name
  :by-hand            the status set by hand, as text, or nil
  :blocked-by         earlier steps not yet done or skipped, each
                      ID (STATUS)
  :out-of-order       non-nil when the run goes ahead of them anyway
  :problems           reasons the run is refused; nil when it can go

Nothing in the buffer or elsewhere is changed."
  (org-with-wide-buffer
   (goto-char pos)
   (let* ((id (org-entry-get nil "ID"))
          (heading-pos (point))
          (positions (runbook--entry-src-blocks))
          (stored (runbook--stored-block-states (runbook--current-block-hashes)))
          (count (length positions))
          problems blocks blocked-by)
     (unless (and id (not (string-blank-p id)))
       (push "the step has no :ID: property" problems))
     (unless buffer-file-name
       (push "the runbook is not saved to a file" problems))
     (cond
      ((null positions) (push "the step has no src block" problems))
      ((and block (not (<= 1 block count)))
       (push (format "the step has no block %d" block) problems))
      (t
       (cl-loop
        for position in positions
        for index from 1
        when (or (null block) (= index block))
        do (pcase-let ((`(,plist . ,block-problems) (runbook--resolve-block position)))
             (push (append (list :index index) plist
                           (list :state (or (cdr (assoc (plist-get plist :hash) stored)) "TODO")))
                   blocks)
             (dolist (problem block-problems)
               (push (if (> count 1) (format "block %d: %s" index problem) problem)
                     problems))))))
     (dolist (step (runbook-steps))
       (when (< (plist-get step :pos) heading-pos)
         (let ((status (plist-get step :status))
               (name (or (plist-get step :id) (plist-get step :title))))
           (unless (member status runbook--finished-statuses)
             (push (format "%s (%s)" name status) blocked-by)
             (unless out-of-order
               (push (format "blocked by step %s (%s): %s" name status
                             (if (member status runbook--failed-statuses)
                                 "fix and re-run it, or mark it CNCL"
                               "run it first, mark it CNCL, or C-u C-c C-c to run out of order"))
                     problems))))))
     (goto-char heading-pos)
     (list :id id
           :title (org-get-heading t t t t)
           :status (org-get-todo-state)
           :attempt (1+ (runbook--attempts))
           :scope (or block 'all)
           :block-count count
           :blocks (nreverse blocks)
           :where (runbook-default-where buffer-file-name)
           :runner "ghostel"
           :by-hand (runbook-step-hand-note)
           :blocked-by (nreverse blocked-by)
           :out-of-order (and out-of-order blocked-by t)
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
    (let ((conflict (runbook--sync-from-disk))
          (runbook--runner-writing t))
      (org-with-wide-buffer
       (goto-char (runbook-find-step id))
       (funcall fn))
      (if (eq conflict 'conflict)
          (display-warning 'runbook
                           (format "%s changed on disk and has unsaved changes; step %s was updated in the buffer only"
                                   (buffer-name) id))
        (runbook--save)))))

(defun runbook--note-hand-change ()
  "Record that the human set the status of the step at point.
On `org-after-todo-state-change-hook'; the runner's own changes don't
count, and neither do edits to the file outside Emacs."
  (when (and (not runbook--runner-writing)
             (runbook-step-status-p (org-get-todo-state)))
    (org-entry-put nil "SET_BY" "hand")
    (org-entry-put nil "SET_AT" (format-time-string (org-time-stamp-format t t)))
    (runbook--refresh-summaries)))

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

(cl-defstruct (runbook-block-run (:constructor runbook-block-run--create) (:copier nil))
  "One src block within a run: what it runs and how it ended."
  index hash lang shell command expect sensitive errexit chunks exit failures)

(cl-defstruct (runbook-run (:constructor runbook-run--create) (:copier nil))
  "One attempt at running a step, or one block of it."
  file buffer id attempt scope block-count blocks directory
  command shell environment nonce pending current send-function
  started finished terminal step-status verdict exit)

(defvar runbook--live-runs nil
  "Runs started in this Emacs that have not finished.")

(defconst runbook--marker-prefix "\e]7737;runbook:"
  "Start of the escape sequences that delimit each block's output.
Terminals ignore an OSC sequence they do not know, so the markers stay
invisible.")

(defun runbook--marker (nonce kind index &optional exit)
  "Return the marker of run NONCE for KIND (`start' or `end') of block INDEX.
An end marker also carries the block's EXIT status."
  (concat runbook--marker-prefix nonce ":" (symbol-name kind) ":"
          (number-to-string index) (if exit (format ":%d" exit) "") "\a"))

(defun runbook--live-run (file id)
  "Return the unfinished run of step ID of FILE, or nil."
  (cl-find-if (lambda (run) (and (equal (runbook-run-file run) file)
                                 (equal (runbook-run-id run) id)))
              runbook--live-runs))

(defun runbook--file-key ()
  "Return the current buffer's file name as runs record it."
  (expand-file-name buffer-file-name))

(defun runbook--nonce ()
  "Return a random hex string that tells one run's markers apart."
  (format "%08x%08x" (random #x100000000) (random #x100000000)))

(defun runbook--driver-script (run)
  "Return the bash script that runs the blocks of RUN in order.
Each block runs in its own shell, between a start and an end marker.
Between blocks the script waits for `runbook-run-receive' to type
go-NONCE or stop-NONCE, so a block whose :expect fails stops the run as
a failing command does."
  (let* ((nonce (runbook-run-nonce run))
         (count (runbook-run-block-count run))
         (blocks (runbook-run-blocks run))
         (last-block (car (last blocks))))
    (concat
     "unset RUNBOOK_DRIVER\n"
     (mapconcat
      (lambda (block)
        (let* ((index (runbook-block-run-index block))
               (errexit (runbook-block-run-errexit block))
               (title (if (> count 1)
                          (format "%s, block %d of %d" (runbook-run-id run) index count)
                        (runbook-run-id run))))
          (concat
           (format "printf '\\n\\033[1m==> %%s\\033[0m\\n' %s\n" (shell-quote-argument title))
           (format "printf '%%s\\n\\n' %s\n"
                   (shell-quote-argument
                    (replace-regexp-in-string "^" "    " (runbook-block-run-command block))))
           (format "printf '\\033]7737;runbook:%s:start:%d\\a'\n" nonce index)
           (format "%s -c %s\n"
                   (shell-quote-argument (runbook-block-run-shell block))
                   (shell-quote-argument
                    (concat (if errexit (concat errexit "\n") "")
                            (runbook-block-run-command block))))
           "runbook_rc=$?\n"
           (format "printf '\\033]7737;runbook:%s:end:%d:%%d\\a' \"$runbook_rc\"\n" nonce index)
           (if (eq block last-block)
               "exit \"$runbook_rc\"\n"
             (concat "IFS= read -r -s runbook_reply\n"
                     (format "case \"$runbook_reply\" in *go-%s) ;; *) exit $(( runbook_rc ? runbook_rc : 1 )) ;; esac\n"
                             nonce))))))
      blocks ""))))

(defvar-local runbook--open-step nil
  "Id of the step last run in this runbook; it stays open until left.")

(defun runbook--refuse-while-running ()
  "Signal a `user-error' while a step runs anywhere in this Emacs."
  (when-let* ((run (car runbook--live-runs)))
    (user-error "Step %s is still running" (runbook-run-id run))))

(defun runbook--leave-step (id)
  "Fold step ID when it is done or skipped; the human has left it."
  (when id
    (save-excursion
      (when-let* ((step (cl-find id (runbook-steps)
                                 :key (lambda (step) (plist-get step :id)) :test #'equal)))
        (when (member (plist-get step :status) runbook--finished-statuses)
          (goto-char (plist-get step :pos))
          (org-fold-hide-subtree))))))

(defun runbook--start (buffer resolution)
  "Start the run that RESOLUTION describes in BUFFER; return the run."
  (with-current-buffer buffer
    (let* ((id (plist-get resolution :id))
           (file (runbook--file-key))
           (directory (plist-get (plist-get resolution :where) :directory)))
      (when-let* ((problems (plist-get resolution :problems)))
        (user-error "Step %s cannot run: %s" id (string-join problems "; ")))
      (runbook--refuse-while-running)
      (when (and (runbook--file-changed-p) (buffer-modified-p))
        (user-error "%s changed on disk and has unsaved changes; save or revert it first"
                    (buffer-name)))
      (let* ((blocks (mapcar (lambda (block)
                               (runbook-block-run--create
                                :index (plist-get block :index)
                                :hash (plist-get block :hash)
                                :lang (plist-get block :lang)
                                :shell (or (plist-get block :shell) shell-file-name)
                                :command (plist-get block :command)
                                :expect (plist-get block :expect)
                                :sensitive (plist-get block :sensitive)
                                :errexit (plist-get block :errexit)))
                             (plist-get resolution :blocks)))
             (run (runbook-run--create
                   :file file
                   :buffer buffer
                   :id id
                   :attempt (plist-get resolution :attempt)
                   :scope (plist-get resolution :scope)
                   :block-count (plist-get resolution :block-count)
                   :blocks blocks
                   :directory directory
                   :shell "bash"
                   :command "eval \"$RUNBOOK_DRIVER\""
                   :nonce (runbook--nonce)
                   :started (current-time))))
        (let ((default-directory directory))
          (dolist (shell (cons "bash" (mapcar #'runbook-block-run-shell blocks)))
            (unless (executable-find shell)
              (user-error "No %s on this host" shell))))
        (setf (runbook-run-environment run)
              (list (concat "RUNBOOK_DRIVER=" (runbook--driver-script run))
                    ;; Output goes into the file and logs: no colours, but
                    ;; the terminal's TERM stays for interactive prompts.
                    "NO_COLOR=1"
                    "CLICOLOR=0"))
        (unless (equal runbook--open-step id)
          (runbook--leave-step runbook--open-step))
        (setq runbook--open-step id)
        (runbook--write-step
         buffer id
         (lambda ()
           (runbook--set-status "NEXT")
           (org-entry-put nil "ATTEMPTS" (number-to-string (runbook-run-attempt run)))
           (dolist (property '("EXIT" "VERDICT" "SET_BY" "SET_AT"))
             (org-entry-delete nil property))
           ;; A step the agent added late is new until it first runs.
           (when (member "new" (org-get-tags nil t))
             (org-toggle-tag "new" 'off))))
        (push run runbook--live-runs)
        (condition-case err
            (funcall runbook-run-function run)
          (error
           (runbook--finish run nil (format "runner error: %s" (error-message-string err)))
           (signal (car err) (cdr err))))
        ;; Input goes to the terminal, on whatever frame it is.
        (when-let* ((terminal (runbook-run-terminal run))
                    (window (and (buffer-live-p terminal)
                                 (get-buffer-window terminal 'visible))))
          (runbook--select-window window))
        run))))

(defun runbook-run-receive (run chunk)
  "Record CHUNK, raw terminal output of RUN."
  (unless (runbook-run-finished run)
    (setf (runbook-run-pending run) (concat (runbook-run-pending run) chunk))
    (while (runbook--consume-output run))))

(defun runbook--marker-tail-start (text)
  "Return where a marker may begin at the end of TEXT, or its length."
  (let ((escape (cl-position ?\e text :from-end t)))
    (if (and escape (< (- (length text) escape) 64)) escape (length text))))

(defun runbook--consume-output (run)
  "Move pending output of RUN into its blocks; non-nil if a marker was seen."
  (let* ((pending (runbook-run-pending run))
         (current (runbook-run-current run))
         (prefix (concat (regexp-quote runbook--marker-prefix) (runbook-run-nonce run))))
    (if (null current)
        ;; Between blocks: only the driver's own lines, shown but not kept.
        (if (string-match (concat prefix ":start:\\([0-9]+\\)\a") pending)
            (let ((index (string-to-number (match-string 1 pending))))
              (setf (runbook-run-pending run) (substring pending (match-end 0))
                    (runbook-run-current run)
                    (cl-find index (runbook-run-blocks run) :key #'runbook-block-run-index))
              t)
          (setf (runbook-run-pending run)
                (substring pending (runbook--marker-tail-start pending)))
          nil)
      (if (string-match (concat prefix ":end:[0-9]+:\\([0-9]+\\)\a") pending)
          (let ((exit (string-to-number (match-string 1 pending)))
                (rest (substring pending (match-end 0))))
            (push (substring pending 0 (match-beginning 0)) (runbook-block-run-chunks current))
            (setf (runbook-run-pending run) rest
                  (runbook-run-current run) nil)
            (runbook--end-block run current exit)
            t)
        (let ((keep (runbook--marker-tail-start pending)))
          (push (substring pending 0 keep) (runbook-block-run-chunks current))
          (setf (runbook-run-pending run) (substring pending keep))
          nil)))))

(defun runbook--block-raw-output (block)
  "Return all output of BLOCK as decoded text."
  (decode-coding-string (apply #'concat (reverse (runbook-block-run-chunks block))) 'utf-8))

(defun runbook--judge-block (block exit)
  "Record that BLOCK ended with EXIT and judge its :expect."
  (setf (runbook-block-run-exit block) exit
        (runbook-block-run-failures block)
        (runbook-judge-expect (runbook-block-run-expect block)
                              (runbook-clean-output (runbook--block-raw-output block)))))

(defun runbook--block-passed-p (block)
  "Return non-nil if BLOCK ended with exit 0 and its :expect held."
  (and (eql (runbook-block-run-exit block) 0)
       (null (runbook-block-run-failures block))))

(defun runbook--end-block (run block exit)
  "BLOCK of RUN ended with EXIT: judge it, and tell the driver whether to go on."
  (runbook--judge-block block exit)
  (unless (eq block (car (last (runbook-run-blocks run))))
    (when-let* ((send (runbook-run-send-function run)))
      (funcall send (format "%s-%s\r"
                            (if (runbook--block-passed-p block) "go" "stop")
                            (runbook-run-nonce run))))))

(defun runbook-run-finish (run exit)
  "Record that RUN's command ended with the status EXIT, an integer.
Write the outcome into the runbook and return the run's outcome,
\"DONE\" when every block it ran passed, else \"FAIL\"."
  (runbook--finish run exit nil))

(defun runbook--step-status (run-passed states)
  "Return a step's status from whether its run passed and its block STATES.
A step some of whose blocks are done, but not all, is NEXT."
  (cond ((or (not run-passed) (member "FAIL" states)) "FAIL")
        ((cl-every (lambda (state) (equal state "DONE")) states) "DONE")
        ((member "DONE" states) "NEXT")
        (t "TODO")))

(defun runbook--verdict (run error-message)
  "Return the :VERDICT: of RUN, or nil when none of its blocks has :expect."
  (let* ((multiple (> (runbook-run-block-count run) 1))
         (judged (cl-remove-if-not (lambda (block) (and (runbook-block-run-exit block)
                                                         (runbook-block-run-expect block)))
                                   (runbook-run-blocks run)))
         (failures (mapcan (lambda (block)
                             (mapcar (lambda (failure)
                                       (if multiple
                                           (format "block %d: %s" (runbook-block-run-index block) failure)
                                         failure))
                                     (runbook-block-run-failures block)))
                           judged)))
    (cond (error-message error-message)
          (failures (concat "fail: " (string-join failures "; ")))
          (judged "pass"))))

(defun runbook--finish (run exit error-message)
  "Finish RUN whose command ended with EXIT.
ERROR-MESSAGE is set when the runner failed to start."
  (unless (runbook-run-finished run)
    (setf (runbook-run-finished run) (current-time))
    (setq runbook--live-runs (delq run runbook--live-runs))
    ;; A block without an end marker ended with the whole command.
    (when-let* ((current (runbook-run-current run)))
      (push (runbook-run-pending run) (runbook-block-run-chunks current))
      (setf (runbook-run-pending run) nil
            (runbook-run-current run) nil)
      (runbook--judge-block current (if (eql exit 0) 1 (or exit 1))))
    (let* ((blocks (runbook-run-blocks run))
           (ran (cl-remove-if-not #'runbook-block-run-exit blocks))
           (passed (and (not error-message)
                        (= (length ran) (length blocks))
                        (cl-every #'runbook--block-passed-p ran)))
           (file (runbook-run-file run))
           (id (runbook-run-id run))
           (buffer (if (buffer-live-p (runbook-run-buffer run))
                       (runbook-run-buffer run)
                     (find-file-noselect file)))
           (log (runbook-log-file file id))
           (log-written (and ran (not (cl-every #'runbook-block-run-sensitive ran))))
           (verdict (runbook--verdict run error-message))
           (last-exit (if ran (runbook-block-run-exit (car (last ran))) exit))
           status)
      (when log-written
        (runbook--write-log run exit))
      (condition-case err
          (runbook--write-step
           buffer id
           (lambda ()
             (let* ((hashes (runbook--current-block-hashes))
                    (stored (runbook--stored-block-states hashes)))
               ;; A block the run did not reach has no state: it reads as TODO.
               (dolist (block blocks)
                 (setf (alist-get (runbook-block-run-hash block) stored nil 'remove #'equal)
                       (cond ((null (runbook-block-run-exit block)) nil)
                             ((runbook--block-passed-p block) "DONE")
                             (t "FAIL"))))
               (let ((states (mapcar (lambda (hash) (or (cdr (assoc hash stored)) "TODO")) hashes)))
                 (setq status (runbook--step-status passed states))
                 (runbook--set-status status)
                 ;; Only states of blocks still in the step are written back.
                 ;; Also for one block, so a block added later starts as
                 ;; TODO next to it.
                 (org-entry-put nil "BLOCKS"
                                (mapconcat (lambda (hash) (format "%s=%s" hash (or (cdr (assoc hash stored)) "TODO")))
                                           (delete-dups (copy-sequence hashes))
                                           " ")))
               (if last-exit
                   (org-entry-put nil "EXIT" (number-to-string last-exit))
                 (org-entry-delete nil "EXIT"))
               (if verdict
                   (org-entry-put nil "VERDICT" verdict)
                 (org-entry-delete nil "VERDICT"))
               (unless error-message
                 ;; Blocks are found by hash: an edited block gets no
                 ;; results from a run of its old text.  From the last
                 ;; block up, so earlier positions stay valid.
                 (let ((positions (runbook--entry-src-blocks))
                       targets)
                   (dolist (block blocks)
                     (when-let* ((index (runbook--block-position-index
                                         hashes (runbook-block-run-hash block)
                                         (runbook-block-run-index block))))
                       (push (cons (nth index positions) block) targets)))
                   (pcase-dolist (`(,position . ,block) (sort targets (lambda (a b) (> (car a) (car b)))))
                     (goto-char position)
                     (if (runbook-block-run-exit block)
                         (org-babel-insert-result
                          (runbook--block-results block log-written log file)
                          '("replace") (org-babel-get-src-block-info 'light))
                       (org-babel-remove-result))))))))
        (user-error
         (display-warning 'runbook (format "Step %s finished, but the runbook was not updated: %s"
                                           id (error-message-string err)))))
      (setf (runbook-run-step-status run) (or status (if passed "DONE" "FAIL"))
            (runbook-run-verdict run) verdict
            (runbook-run-exit run) last-exit)
      (with-current-buffer buffer
        (when runbook-mode (runbook--refresh-summaries)))
      (message "Runbook step %s: %s%s" id (runbook-run-step-status run)
               (if verdict (format " (%s)" verdict) ""))
      (if passed "DONE" "FAIL"))))

(defun runbook--block-position-index (hashes hash index)
  "Return the 0-based place in HASHES of the block with HASH, or nil.
Of several identical blocks, the one at the 1-based INDEX the run had
is preferred."
  (if (equal (nth (1- index) hashes) hash)
      (1- index)
    (cl-position hash hashes :test #'equal)))

(defun runbook--block-results (block log-written log file)
  "Return the #+RESULTS text of BLOCK.
LOG is the run's log next to the runbook FILE; LOG-WRITTEN says if it exists."
  (if (runbook-block-run-sensitive block)
      "output not stored (sensitive block)"
    (runbook-trim-output (runbook-clean-output (runbook--block-raw-output block))
                         runbook-results-lines
                         (and log-written
                              (file-relative-name log (file-name-directory file))))))

(defun runbook--write-log (run exit)
  "Write the output of RUN, whose command ended with EXIT, to the step's log.
The output is kept without terminal escapes, as in the results.
The log of the previous attempt is kept under its attempt number."
  (let* ((file (runbook-run-file run))
         (id (runbook-run-id run))
         (count (runbook-run-block-count run))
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
                (format "# exit %s\n" exit))
        (dolist (block (runbook-run-blocks run))
          (let ((index (runbook-block-run-index block)))
            (insert (format "\n# ==== block %d of %d: " index count))
            (if (null (runbook-block-run-exit block))
                (insert "not run\n")
              (insert (format "exit %d%s\n" (runbook-block-run-exit block)
                              (cond ((runbook-block-run-failures block)
                                     (concat ", expect fail: "
                                             (string-join (runbook-block-run-failures block) "; ")))
                                    ((runbook-block-run-expect block) ", expect pass")
                                    (t "")))
                      (format "# shell: %s%s\n" (runbook-block-run-shell block)
                              (if-let* ((errexit (runbook-block-run-errexit block)))
                                  (concat ", " errexit)
                                ""))
                      "# command:\n"
                      (replace-regexp-in-string "^" "#   " (runbook-block-run-command block))
                      "\n# output:\n"
                      (if (runbook-block-run-sensitive block)
                          "[output not stored: sensitive block]\n"
                        (runbook-clean-output (runbook--block-raw-output block)))))))))))

(defun runbook--log-attempt (log)
  "Return the attempt number recorded in the first line of LOG, or nil."
  (with-temp-buffer
    (insert-file-contents log nil 0 200)
    (goto-char (point-min))
    (when (looking-at "# runbook step .*, attempt \\([0-9]+\\)$")
      (string-to-number (match-string 1)))))


;;; Terminal after a run

(defvar-local runbook-terminal--run nil
  "The run whose output this terminal shows.")

(defvar-keymap runbook-terminal-mode-map
  "n" #'runbook-terminal-next
  "q" #'runbook-terminal-close
  "g" #'runbook-terminal-no-rerun)

(define-minor-mode runbook-terminal-mode
  "Keys of the runbook terminal once its run has ended.
\\<runbook-terminal-mode-map>\\[runbook-terminal-next] goes to the next unfinished \
step, \\[runbook-terminal-close] closes the terminal."
  :keymap runbook-terminal-mode-map)

(defun runbook-run-footer (run)
  "Return the line a terminal shows once RUN has ended."
  (let ((status (runbook-run-step-status run))
        (exit (runbook-run-exit run))
        (verdict (runbook-run-verdict run)))
    (concat (propertize (string-join (delq nil (list status
                                                     (and exit (format "exit %d" exit))
                                                     (and verdict (concat "expect " verdict))))
                                     " · ")
                        'face (if (equal status "FAIL") 'error 'success))
            "  —  n: next step, q: close")))

(defun runbook-terminal-finished (run terminal)
  "Show in TERMINAL how RUN ended, and give it `runbook-terminal-mode'.
The terminal stays open; nothing else moves."
  (when (buffer-live-p terminal)
    (with-current-buffer terminal
      (let ((inhibit-read-only t))
        (save-excursion
          (goto-char (point-max))
          (unless (bolp) (insert "\n"))
          (insert "\n" (runbook-run-footer run) "\n")))
      (setq runbook-terminal--run run)
      (runbook-terminal-mode 1)
      (dolist (window (get-buffer-window-list terminal nil t))
        (set-window-point window (point-max))))))

(defun runbook--terminal-quit ()
  "Close the runbook terminal; return the run it showed.
The focus goes back to the runbook's window and frame."
  (let* ((run runbook-terminal--run)
         (buffer (and run (runbook-run-buffer run)))
         (window (get-buffer-window (current-buffer) t)))
    (if window
        (quit-window t window)
      (kill-buffer (current-buffer)))
    (when (buffer-live-p buffer)
      (runbook--select-window (or (get-buffer-window buffer 'visible) (display-buffer buffer))))
    run))

(defun runbook-terminal-next ()
  "Close the terminal, go back to the runbook, on to the next unfinished step.
The step left behind folds when it is done or skipped."
  (interactive)
  (let ((run (runbook--terminal-quit)))
    (unless (and run (buffer-live-p (runbook-run-buffer run)))
      (user-error "The runbook buffer is gone"))
    (goto-char (runbook-find-step (runbook-run-id run)))
    (runbook-next-unfinished)))

(defun runbook-terminal-close ()
  "Close the runbook terminal and go back to the runbook.
Its output is in the runbook and the log."
  (interactive)
  (runbook--terminal-quit))

(defun runbook-terminal-no-rerun ()
  "Refuse to run the terminal's command again outside the runbook."
  (interactive)
  (user-error "Run steps from the runbook with C-c C-c"))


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

(defun runbook--last-run-failed-p ()
  "Return non-nil if the last run of the step at point failed."
  (let ((exit (org-entry-get nil "EXIT"))
        (verdict (org-entry-get nil "VERDICT")))
    (or (and exit (not (equal exit "0")))
        (and verdict (not (equal verdict "pass"))))))

(defun runbook-step-hand-note ()
  "Describe the status of the step at point when it was set by hand, or nil.
Such as \"DONE (by hand; last run failed, exit 1)\": the last run is
mentioned when it disagrees with the status."
  (when (equal (org-entry-get nil "SET_BY") "hand")
    (let* ((status (org-get-todo-state))
           (exit (org-entry-get nil "EXIT"))
           (ran (or exit (org-entry-get nil "VERDICT")))
           (failed (runbook--last-run-failed-p))
           (disagrees (and ran (if (equal status "FAIL") (not failed)
                                 (and failed (member status '("DONE" "CNCL")))))))
      (format "%s (by hand%s)" status
              (if disagrees
                  (format "; last run %s%s" (if failed "failed" "passed")
                          (if exit (concat ", exit " exit) ""))
                "")))))

(defun runbook-step-summary ()
  "Return the one-line summary of the step at point, or nil before any run.
A status set by hand comes first."
  (let ((exit (org-entry-get nil "EXIT"))
        (verdict (org-entry-get nil "VERDICT"))
        (blocks (let ((states (and (org-entry-get nil "BLOCKS") (runbook-step-block-states))))
                  (and (cdr states) states)))
        (attempts (runbook--attempts))
        (hand (runbook-step-hand-note)))
    (when (or exit verdict hand)
      (string-join (delq nil (list hand
                                   (and exit (concat "exit " exit))
                                   (and verdict (concat "expect " verdict))
                                   (and blocks
                                        (format "blocks %d/%d done"
                                                (cl-count "DONE" blocks :test #'equal)
                                                (length blocks)))
                                   (and (> attempts 1) (format "attempt %d" attempts))))
                   ", "))))

(defun runbook--refresh-summaries ()
  "Show each step's summary at the end of its heading."
  (remove-overlays (point-min) (point-max) 'runbook-summary t)
  (org-with-wide-buffer
   (dolist (step (runbook-steps))
     (goto-char (plist-get step :pos))
     ;; Shown with the heading's last character: a string after it would
     ;; sit where the folded body starts and be hidden with it.
     (when-let* ((summary (runbook-step-summary))
                 (end (line-end-position))
                 (overlay (make-overlay (1- end) end)))
       (when font-lock-mode
         (font-lock-ensure (line-beginning-position) end))
       (overlay-put overlay 'runbook-summary t)
       (overlay-put overlay 'display
                    (concat (buffer-substring (1- end) end)
                            (propertize (concat "  " summary) 'face 'shadow)))))))

(defun runbook--unfinished-step-positions ()
  "Return heading positions of steps not yet done or skipped."
  (mapcar (lambda (step) (plist-get step :pos))
          (cl-remove-if (lambda (step) (member (plist-get step :status) runbook--finished-statuses))
                        (runbook-steps))))

(defun runbook--leave-step-at-point ()
  "Fold the step around point if it is done or skipped."
  (when-let* ((pos (runbook--step-heading-at-point)))
    (runbook--leave-step (org-entry-get pos "ID"))))

(defun runbook-next-unfinished ()
  "Move to the next step that is not done or skipped.
The step left behind folds when it is done or skipped."
  (interactive)
  (runbook--leave-step-at-point)
  (let ((here (line-beginning-position)))
    (if-let* ((pos (cl-find-if (lambda (pos) (> pos here)) (runbook--unfinished-step-positions))))
        (progn (goto-char pos) (runbook--show-step pos))
      (user-error "No unfinished step after this one"))))

(defun runbook-previous-unfinished ()
  "Move to the previous step that is not done or skipped.
The step left behind folds when it is done or skipped."
  (interactive)
  (runbook--leave-step-at-point)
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
  "TAB" #'runbook-preview-toggle-details
  "<backtab>" #'runbook-preview-toggle-all-details
  "q" #'runbook-preview-cancel)

(define-derived-mode runbook-preview-mode special-mode "Runbook-Preview"
  "Shows what running a runbook step would do.
\\<runbook-preview-mode-map>
\\[runbook-preview-run] runs it, \\[runbook-preview-jump] jumps to the source at point,
\\[runbook-preview-toggle-details] shows or hides the details at point,
\\[runbook-preview-toggle-all-details] all of them, \\[runbook-preview-cancel] cancels."
  ;; Long lines wrap, as they do in the terminal; also in a narrow window,
  ;; where `truncate-partial-width-windows' would truncate them.
  (setq-local truncate-lines nil
              truncate-partial-width-windows nil
              word-wrap t)
  (add-to-invisibility-spec 'runbook-details))

(defun runbook--block-index-at-point (heading-pos)
  "Return the 1-based index of the src block at point in the step at HEADING-POS.
Return nil when point is not on one of the step's src blocks."
  (let ((element (org-element-at-point)))
    (when (eq (org-element-type element) 'src-block)
      (let ((position (org-element-post-affiliated element)))
        (save-excursion
          (goto-char heading-pos)
          (when-let* ((index (cl-position position (runbook--entry-src-blocks))))
            (1+ index)))))))

(defun runbook-preview (&optional out-of-order)
  "Preview a run of the step at point; RET in the preview runs it.
On a src block only that block runs; elsewhere in the step all its
blocks run in order.  Earlier steps not yet done or skipped block the
run; with a prefix argument, OUT-OF-ORDER, it runs ahead of them."
  (interactive "P")
  (runbook--refuse-while-running)
  (let ((pos (or (runbook--step-heading-at-point)
                 (user-error "Not in a runbook step (a heading with %s)"
                             (string-join runbook--statuses "/")))))
    (runbook--show-preview (current-buffer)
                           (runbook-resolve-step-at pos (runbook--block-index-at-point pos)
                                                    (and out-of-order t)))))

(defun runbook--show-preview (source resolution)
  "Display RESOLUTION of a step of the runbook buffer SOURCE.
The preview takes `runbook-buffer-name', replacing the terminal of an
earlier run, in its window.  On the runbook's own frame the preview's
window is selected; on another frame the focus stays in the runbook,
where RET runs the step too."
  (let ((buffer (get-buffer-create runbook-buffer-name)))
    (with-current-buffer buffer
      (runbook-preview-mode)
      (setq runbook-preview--buffer source
            runbook-preview--resolution resolution
            ;; The keys stay in sight when the window is short.
            header-line-format
            (concat (if (plist-get resolution :problems)
                        "This cannot run.  "
                      "RET: run   ")
                    "e: jump to source   TAB: details   q: cancel"))
      (let ((inhibit-read-only t))
        (erase-buffer)
        (runbook--insert-preview resolution source)
        (goto-char (point-min))))
    (let ((window (runbook--show-buffer buffer)))
      (when (runbook--same-frame-p window)
        (select-window window))
      window)))

(defun runbook--same-frame-p (window)
  "Return non-nil if WINDOW is on the selected frame."
  (eq (window-frame window) (selected-frame)))

(defun runbook--describe-scope (resolution)
  "Return which blocks of the step RESOLUTION runs, as text."
  (let ((count (plist-get resolution :block-count))
        (scope (plist-get resolution :scope)))
    (cond ((= count 1) "its one block")
          ((integerp scope) (format "block %d of %d only" scope count))
          (t (format "all %d blocks in order, stopping at the first that fails" count)))))

(defun runbook--noweb-source (source name)
  "Describe where the block NAME is in the runbook buffer SOURCE."
  (with-current-buffer source
    (org-with-wide-buffer
     (if-let* ((pos (org-babel-find-named-block name)))
         (progn
           (goto-char pos)
           (format "%s, line %d"
                   (if (org-before-first-heading-p)
                       "file header"
                     (save-excursion (org-back-to-heading t)
                                     (org-get-heading t t t t)))
                   (line-number-at-pos pos)))
       "not a named block in this file"))))

(defun runbook--block-flags (block)
  "Return what BLOCK does differently from the defaults, as one line, or nil.
The defaults are errexit on, not sensitive, and the ghostel runner."
  (let ((flags (delq nil (list (and (null (plist-get block :errexit)) "errexit off")
                               (and (plist-get block :sensitive) "sensitive")))))
    (and flags (string-join flags " · "))))

(defun runbook--insert-details (fields)
  "Insert a folded details section holding FIELDS, (LABEL . VALUE) pairs.
A VALUE may carry text properties, such as a jump target for `e'."
  (when fields
    (let ((header-start (point)))
      (insert (propertize "  ▸ details" 'face 'shadow) "\n")
      (let ((start (point)))
        (pcase-dolist (`(,label . ,value) fields)
          (insert (propertize (format "      %-9s " label) 'face 'shadow) value "\n"))
        (let ((overlay (make-overlay start (point))))
          (overlay-put overlay 'runbook-details t)
          (overlay-put overlay 'invisible 'runbook-details)
          (put-text-property header-start start 'runbook-details overlay))))))

(defun runbook--insert-preview (resolution source)
  "Insert the preview text of RESOLUTION of a step of SOURCE here.
What runs comes first; defaults are left out; the rest is in folded
details, except reasons the run is refused."
  (let* ((where (plist-get resolution :where))
         (count (plist-get resolution :block-count))
         (blocks (plist-get resolution :blocks)))
    (insert (propertize (format "%s — %s" (or (plist-get resolution :id) "(no id)")
                                (plist-get resolution :title))
                        'face 'bold)
            (format "    attempt %d" (plist-get resolution :attempt))
            (if (and (integerp (plist-get resolution :scope)) (> count 1))
                (format ", %s" (runbook--describe-scope resolution))
              "")
            "\n")
    (when-let* ((hand (plist-get resolution :by-hand)))
      (insert (propertize (concat "status " hand) 'face 'warning) "\n"))
    (insert (format "on %s:%s\n" (plist-get where :host) (plist-get where :directory)))
    (when (plist-get resolution :out-of-order)
      (insert (propertize (format "⚠ OUT OF ORDER: runs before unfinished %s"
                                  (string-join (plist-get resolution :blocked-by) ", "))
                          'face '(warning bold))
              "\n"))
    (dolist (problem (plist-get resolution :problems))
      (insert (propertize (concat "✗ " problem) 'face 'error) "\n"))
    (runbook--insert-details
     (list (cons "directory" (plist-get where :source))
           (cons "runner" (format "%s, one fresh interactive terminal; %s"
                                  (plist-get resolution :runner)
                                  (runbook--describe-scope resolution)))))
    (dolist (block blocks)
      (let ((start (point))
            (lang (plist-get block :lang)))
        (insert "\n")
        (when (> count 1)
          (insert (propertize (format "block %d" (plist-get block :index)) 'face 'bold) "\n"))
        (let ((command-start (point)))
          (insert (runbook--fontify lang (or (plist-get block :command) "")) "\n")
          (indent-rigidly command-start (point) 4)
          (add-face-text-property command-start (point) 'org-block t)
          ;; A wrapped command line goes on under its own text.
          (put-text-property command-start (point) 'wrap-prefix "      "))
        (when-let* ((flags (runbook--block-flags block)))
          (insert (propertize (concat "    ⚠ " flags) 'face 'warning) "\n"))
        (runbook--insert-details
         (delq nil
               (list (cons "expect" (if-let* ((expect (plist-get block :expect)))
                                        (runbook-describe-expect expect)
                                      "(none)"))
                     (cons "latest" (format "%s (block %s)" (plist-get block :state)
                                            (plist-get block :hash)))
                     (cons "shell" (format "%s, %s" (or (plist-get block :shell) shell-file-name)
                                           (or (plist-get block :errexit) "errexit off")))
                     (when-let* ((names (plist-get block :noweb)))
                       (cons "expanded"
                             (mapconcat
                              (lambda (name)
                                (concat "from "
                                        (propertize (format "<<%s>>" name)
                                                    'runbook-noweb name
                                                    'mouse-face 'highlight
                                                    'help-echo "e or RET: jump to this block")
                                        (format " (%s)" (runbook--noweb-source source name))))
                              names ", "))))))
        (put-text-property start (point) 'runbook-block (plist-get block :index))))))

(defun runbook--details-overlays ()
  "Return the details overlays of the preview."
  (cl-remove-if-not (lambda (overlay) (overlay-get overlay 'runbook-details))
                    (overlays-in (point-min) (point-max))))

(defun runbook--set-details-shown (overlay shown)
  "Show the details in OVERLAY when SHOWN, else hide them."
  (overlay-put overlay 'invisible (if shown nil 'runbook-details))
  (let ((inhibit-read-only t)
        (header (save-excursion (goto-char (overlay-start overlay))
                                (forward-line -1)
                                (point))))
    (save-excursion
      (goto-char header)
      (when (looking-at "  \\([▸▾]\\)")
        (replace-match (if shown "▾" "▸") t t nil 1)))))

(defun runbook-preview-toggle-details ()
  "Show or hide the details at point: on a details line, or of the block at point."
  (interactive)
  (let ((overlay (or (get-text-property (point) 'runbook-details)
                     (cl-find-if (lambda (overlay) (<= (overlay-start overlay) (point) (overlay-end overlay)))
                                 (runbook--details-overlays))
                     (save-excursion
                       (let ((index (get-text-property (point) 'runbook-block)))
                         (cl-find-if (lambda (overlay)
                                       (equal (get-text-property (overlay-start overlay) 'runbook-block)
                                              index))
                                     (runbook--details-overlays)))))))
    (unless overlay (user-error "No details here"))
    (runbook--set-details-shown overlay (overlay-get overlay 'invisible))))

(defun runbook-preview-toggle-all-details ()
  "Show all details of the preview, or hide them all when all are shown."
  (interactive)
  (let* ((overlays (runbook--details-overlays))
         (show (cl-some (lambda (overlay) (overlay-get overlay 'invisible)) overlays)))
    (dolist (overlay overlays)
      (runbook--set-details-shown overlay show))))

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

(defun runbook--pending-preview ()
  "Return the visible preview of the step at point, or nil."
  (when-let* ((preview (get-buffer runbook-buffer-name))
              (step (runbook--step-heading-at-point))
              (book (current-buffer))
              (id (org-entry-get step "ID")))
    (with-current-buffer preview
      (and (derived-mode-p 'runbook-preview-mode)
           (eq runbook-preview--buffer book)
           (get-buffer-window preview 'visible)
           (equal (plist-get runbook-preview--resolution :id) id)
           preview))))

(defun runbook-run-previewed ()
  "Run what the preview of the step at point shows, as RET there does."
  (interactive)
  (let ((preview (or (runbook--pending-preview)
                     (user-error "No preview of this step is showing; C-c C-c first"))))
    (with-current-buffer preview
      (runbook--preview-run))))

(defvar-keymap runbook-mode-map
  ;; RET only runs while the preview of the step at point is showing;
  ;; elsewhere it stays Org's RET.
  "RET" `(menu-item "" runbook-run-previewed
                    :filter ,(lambda (command) (and (runbook--pending-preview) command))))

(defun runbook-preview-run ()
  "Run what the preview shows, unless the step changed since it was shown.
On an `expanded from <<name>>' reference, jump to that block instead."
  (interactive)
  (if (get-text-property (point) 'runbook-noweb)
      (runbook-preview-jump)
    (runbook--preview-run)))

(defun runbook--preview-run ()
  "Run what the preview shows, unless the step changed since it was shown."
  (let* ((preview (current-buffer))
         (source runbook-preview--buffer)
         (shown runbook-preview--resolution)
         (id (plist-get shown :id))
         (scope (plist-get shown :scope)))
    (unless shown (user-error "This preview has run; C-c C-c shows a new one"))
    (unless (buffer-live-p source) (user-error "The runbook buffer is gone"))
    (when-let* ((problems (plist-get shown :problems)))
      (user-error "Step cannot run: %s" (string-join problems "; ")))
    (let ((current (with-current-buffer source
                     (when (eq (runbook--sync-from-disk) 'conflict)
                       (user-error "%s changed on disk and has unsaved changes; save or revert it first"
                                   (buffer-name)))
                     (runbook-resolve-step id (and (integerp scope) scope)
                                           (plist-get shown :out-of-order)))))
      (if (not (equal current shown))
          (progn
            (runbook--show-preview source current)
            (message "The step changed since the preview; check it and press RET again"))
        (with-current-buffer preview
          ;; A preview runs once.
          (setq runbook-preview--resolution nil)
          (let ((inhibit-read-only t))
            (goto-char (point-max))
            (insert "\nStarting...\n")))
        (runbook--start source current)))))

(defun runbook-preview-jump ()
  "Jump to the source at point in the preview.
That is the referenced block of a <<name>> at point, else the block
whose section point is in, else the first block that runs."
  (interactive)
  (let* ((source runbook-preview--buffer)
         (noweb (get-text-property (point) 'runbook-noweb))
         (resolution runbook-preview--resolution)
         (index (or (get-text-property (point) 'runbook-block)
                    (plist-get (car (plist-get resolution :blocks)) :index)))
         (id (plist-get resolution :id)))
    (unless resolution (user-error "This preview has run"))
    (unless (buffer-live-p source) (user-error "The runbook buffer is gone"))
    (runbook--select-window (or (get-buffer-window source 'visible) (display-buffer source)))
    (widen)
    (if noweb
        (let ((pos (org-babel-find-named-block noweb)))
          (unless pos (user-error "No block named %s" noweb))
          (goto-char pos))
      (goto-char (runbook-find-step id))
      (when-let* ((block (and index (nth (1- index) (runbook--entry-src-blocks)))))
        (goto-char block)))
    (org-fold-show-context 'ancestors)
    (org-fold-show-entry t)))

(defun runbook-preview-cancel ()
  "Close the preview without running anything, back to the runbook."
  (interactive)
  (let ((source runbook-preview--buffer))
    (quit-window t)
    (when-let* ((window (and (buffer-live-p source) (get-buffer-window source 'visible))))
      (runbook--select-window window))))


;;; Mode

(defun runbook--ctrl-c-ctrl-c ()
  "Preview a run for \\`C-c C-c' on a src block or a step heading.
Return nil elsewhere, so Org handles the key."
  (when (or (eq (org-element-type (org-element-context)) 'src-block)
            (and (org-at-heading-p) (runbook--step-heading-at-point)))
    (runbook-preview current-prefix-arg)
    t))

(defun runbook--after-revert ()
  "Show the step summaries again after the file was reloaded.
Folding and point are left as they are."
  (runbook--refresh-summaries))

(defvar-local runbook--enabled-auto-revert nil
  "Non-nil when `runbook-mode' turned on `auto-revert-mode'.")

(defun runbook--setup-keywords ()
  "Make the runbook statuses the TODO keywords of the current buffer.
A #+TODO line in the file still takes precedence."
  (setq-local org-todo-keyword-faces
              ;; Faces the configuration gives these keywords come first.
              (append org-todo-keyword-faces
                      '(("NEXT" . warning) ("FAIL" . error) ("AGNT" . warning) ("CNCL" . shadow))))
  ;; A step the agent added late stands out until it first runs.
  (setq-local org-tag-faces (append org-tag-faces '(("new" . warning))))
  ;; Org reads the default value of `org-todo-keywords', so it is bound
  ;; rather than made buffer-local; the keywords it derives are local.
  (let ((org-todo-keywords (list (cons 'sequence runbook-todo-keywords))))
    (org-set-regexps-and-options)
    (org-set-font-lock-defaults))
  (font-lock-refresh-defaults))

;;;###autoload
(define-minor-mode runbook-mode
  "Run the steps of an Org runbook.
\\`C-c C-c' on a step's src block previews running that block, on the
step's heading running all its blocks.  RET in the preview, or in the
step while its preview shows, runs it in a terminal on the Emacs host.
At the start of a step heading the speed keys \\`n' and \\`p' move
between unfinished steps.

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
        (add-hook 'org-after-todo-state-change-hook #'runbook--note-hand-change nil t)
        (runbook-pace))
    (remove-hook 'org-ctrl-c-ctrl-c-hook #'runbook--ctrl-c-ctrl-c t)
    (remove-hook 'after-revert-hook #'runbook--after-revert t)
    (remove-hook 'org-after-todo-state-change-hook #'runbook--note-hand-change t)
    (when runbook--enabled-auto-revert
      (setq runbook--enabled-auto-revert nil)
      (auto-revert-mode -1))
    (remove-overlays (point-min) (point-max) 'runbook-summary t)
    (dolist (var '(org-todo-keyword-faces org-tag-faces org-babel-default-header-args
                   org-use-speed-commands org-speed-commands auto-revert-remote-files))
      (kill-local-variable var))
    (org-set-regexps-and-options)
    (org-set-font-lock-defaults)
    (font-lock-refresh-defaults)))

(provide 'runbook)
;;; runbook.el ends here
