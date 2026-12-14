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
;; :EXIT:, :VERDICT: and :BLOCKS: properties, and the
;; last lines of each block's output as its #+RESULTS.  The full output
;; of every non-sensitive attempt is kept in FILE.d/<id>.log next to the
;; file.  The heading and the last verdict record workflow and history;
;; matching a current block fingerprint only verifies the command and
;; its :expect, not the current state of the world it ran against.
;;
;; Steps use runbook variables, plain shell variables declared as
;; :VAR-x: properties on a heading or as #+PROPERTY: VAR-x in the file;
;; a step sees those of its own heading, its ancestors and the file, the
;; nearest winning.  The runner sets the ones a step's commands mention
;; before each command.  A declaration left empty is a slot that an
;; :extract block or an input step fills.  Sensitive values never go
;; into the file: they stay on the Emacs host and show as "••••".
;;
;; Resolution (`runbook-resolve-step') is a pure function of the buffer
;; and those stored values, so tools other than the preview can report
;; the same answer: the `runbook' command (runbook-cli.el) does, for
;; agents on any host.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'org)
(require 'org-element)
(require 'org-fold)
(require 'ob-core)
(require 'org-src)
(require 'autorevert)
(require 'runbook-matrix)
(require 'runbook-library)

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
with the shell `runbook-run-shell' in `runbook-run-directory', with
`runbook-run-environment' added to the process environment.  The
directory is on the Emacs host, or a remote (TRAMP) directory; the
command then runs on that host.  It sets `runbook-run-send-function'
to a function that types a string into the terminal, passes every
chunk of raw output to `runbook-run-receive', and calls
`runbook-run-finish' once with the exit status when the command ends.
It may set `runbook-run-capture-function' to take each block's output
from its terminal as the terminal showed it."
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
  (plist-get (runbook--layout) :steps))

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
               (runbook-step-status-p (org-get-todo-state))
               (cl-find (point) (runbook-steps) :key (lambda (s) (plist-get s :pos))))
      (point))))

(defun runbook--entry-commands ()
  "Return positions of src blocks and calls in this entry, in authored order."
  (save-excursion
    (org-back-to-heading t)
    (let ((end (save-excursion (outline-next-heading) (point)))
          (case-fold-search t)
          blocks)
      (forward-line 1)
      (while (re-search-forward "^[ \t]*#\\+\\(?:begin_src[ \t]\\|call:\\)" end t)
        (let ((element (save-excursion (beginning-of-line) (org-element-at-point))))
          (when (memq (org-element-type element) '(src-block babel-call))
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


;;; Properties and scopes

(defun runbook--drawer-properties ()
  "Return the properties of the heading at point as written.
They are a list of (NAME VALUE).  Unlike `org-entry-properties', the
names keep their case."
  (save-excursion
    (org-back-to-heading t)
    (when-let* ((drawer (org-get-property-block)))
      (goto-char (car drawer))
      (let (properties)
        (while (re-search-forward "^[ \t]*:\\([^: \t\n]+\\):\\(?:[ \t]+\\(.*?\\)\\)?[ \t]*$"
                                  (cdr drawer) t)
          (push (list (match-string-no-properties 1) (or (match-string-no-properties 2) ""))
                properties))
        (nreverse properties)))))

(defconst runbook--file-property-regexp
  "^[ \t]*#\\+PROPERTY:[ \t]+\\([^ \t\n]+\\)\\(?:[ \t]+\\(.*?\\)\\)?[ \t]*$"
  "A #+PROPERTY: line: the property's name and value.")

(defun runbook--file-properties ()
  "Return the #+PROPERTY: lines of the buffer as written, as (NAME VALUE).
They are read from the text each time: Org's own copy is only updated
when the mode starts, not when the file is reverted."
  (org-with-wide-buffer
   (goto-char (point-min))
   (let ((case-fold-search t)
         properties)
     (while (re-search-forward runbook--file-property-regexp nil t)
       (when (eq (org-element-type (save-match-data (org-element-at-point))) 'keyword)
         (push (list (match-string-no-properties 1) (or (match-string-no-properties 2) ""))
               properties)))
     (nreverse properties))))

(defun runbook--scopes (pos)
  "Return the scopes seen from the heading at POS, nearest first.
They are that heading, its ancestors and last the file.  Each is a
plist: :pos, the heading's position (nil for the file), :title, :key,
which names the scope among the values kept on the Emacs host, and
:properties, as `runbook--drawer-properties' returns them."
  (org-with-wide-buffer
   (goto-char pos)
   (org-back-to-heading t)
   (let (scopes)
     (while (progn
              (push (list :pos (point)
                          :title (substring-no-properties (org-get-heading t t t t))
                          :key (or (org-entry-get nil "ID")
                                   (string-join (org-get-outline-path t) "/"))
                          :properties (runbook--drawer-properties))
                    scopes)
              (org-up-heading-safe)))
     (push (list :pos nil :title nil :key "" :properties (runbook--file-properties)) scopes)
     (nreverse scopes))))

(defun runbook--scope-property (scope name)
  "Return the value of the property NAME in SCOPE, or nil.
Property names compare without case, as in Org."
  (cadr (cl-find name (plist-get scope :properties)
                 :key #'car :test #'string-equal-ignore-case :from-end t)))

(defun runbook--inherited-property (pos name)
  "Return (VALUE . SCOPE) of the property NAME nearest the heading at POS.
Return nil when there is none.  The heading's own property wins over an
ancestor's, which wins over the file's #+PROPERTY:.  A blank value counts
as unset."
  (cl-loop for scope in (runbook--scopes pos)
           for value = (runbook--scope-property scope name)
           when (and value (not (string-blank-p value)))
           return (cons (string-trim value) scope)))

(defun runbook--describe-property (name value scope)
  "Describe the property NAME set to VALUE in SCOPE, as the preview shows it."
  (if-let* ((title (plist-get scope :title)))
      (format ":%s: %s on %S" name value title)
    (format "#+PROPERTY: %s %s" name value)))


;;; Where

(defun runbook-default-where (file)
  "Return where a step of the runbook FILE runs when it names no place.
A plist with :host, :directory and :source.  Such steps run on the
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

(defun runbook-where-directory (value base)
  "Return the directory that the :where VALUE names, or signal a `user-error'.
HOST:DIR is DIR on HOST over ssh, /ssh:HOST:DIR (HOST: alone is the
home directory there); a TRAMP file name is used as is; any other value
is a directory on the Emacs host, relative to BASE.  Nothing is
expanded in VALUE, so it holds no variables."
  (let ((case-fold-search nil))
    (cond ((string-search "$" value)
           (user-error ":where %s: no variables in :where; it is used as written" value))
          ((file-remote-p value) value)
          ((string-match "\\`\\([^/~:][^/:]*\\):\\(.*\\)\\'" value)
           (concat "/ssh:" (match-string 1 value) ":" (match-string 2 value)))
          (t (file-name-as-directory (expand-file-name value base))))))

(defun runbook--resolve-where (heading header)
  "Return (WHERE . PROBLEM) for a block of the step at HEADING.
HEADER is the block's :where header argument, or nil.  It wins over a
:WHERE: property of the step or an ancestor, or #+PROPERTY: WHERE.
WHERE is a plist as `runbook-default-where' returns, with :remote set
for a remote directory, and :given and :value, the place as written,
when it was not the default."
  (let* ((default (runbook-default-where buffer-file-name))
         (header (and header (string-trim (format "%s" header))))
         (property (unless (and header (not (string-empty-p header)))
                     (runbook--inherited-property heading "WHERE")))
         (value (or (car property) (and header (not (string-empty-p header)) header)))
         (source (cond (property (runbook--describe-property "WHERE" (car property) (cdr property)))
                       (value (format ":where %s on the block" value)))))
    (if (null value)
        (cons default nil)
      (condition-case err
          (let ((directory (runbook-where-directory value (plist-get default :directory))))
            (cons (if (file-remote-p directory)
                      (list :host (file-remote-p directory 'host) :directory directory
                            :value value :source source :remote t :given t)
                    (list :host (system-name) :directory directory
                          :value value :source source :given t))
                  nil))
        (user-error (cons default (error-message-string err)))))))


;;; Variables

(defconst runbook-mask "••••"
  "What a sensitive value shows as, wherever it would be seen.")

(defconst runbook--generated-variables '("sl_tmp" "sl_row")
  "Variables the runner sets itself; a runbook cannot declare them.")

(defvar runbook-on-emacs-host t
  "Non-nil when this Emacs is the Emacs host, which runs the steps.
Only the Emacs host has the sensitive values it keeps and the directory
of sl_tmp, both under its $XDG_RUNTIME_DIR.  The batch command
\(runbook-cli.el) binds this to nil: resolution then reads no kept values,
marks such variables :host-only instead of resolving them, without a
problem, and leaves out the hash of a block that gets one.")

(defun runbook--lowercase-name-p (name)
  "Return non-nil if NAME is a lowercase shell variable name."
  (let ((case-fold-search nil))
    (string-match-p "\\`[a-z_][a-z0-9_]*\\'" name)))

(defun runbook--describe-slot (declaration)
  "Describe where DECLARATION is, such as :VAR-dev: on \"Keys\"."
  (if-let* ((title (plist-get (plist-get declaration :scope) :title)))
      (format ":%s: on %S" (plist-get declaration :property) title)
    (format "#+PROPERTY: %s" (plist-get declaration :property))))

(defun runbook--parse-declaration (property value scope)
  "Return the variable that the property PROPERTY with VALUE declares in SCOPE.
PROPERTY declares one when it is VAR-x or VAR-x+sensitive; otherwise
return nil.  The result is a plist :name :sensitive :value :property
:scope, with :problem when the declaration is refused."
  (let ((case-fold-search nil))
    (when (string-match "\\`[Vv][Aa][Rr]-\\([^+]*\\)\\(?:\\+\\(.*\\)\\)?\\'" property)
      (let* ((name (match-string 1 property))
             (suffix (match-string 2 property))
             (declaration (list :name name :sensitive (equal suffix "sensitive")
                                :value (string-trim value) :property property :scope scope))
             (slot (runbook--describe-slot declaration)))
        (append declaration
                (list :problem
                      (cond ((and suffix (not (equal suffix "sensitive")))
                             (format "%s: only +sensitive may follow a variable's name" slot))
                            ((not (runbook--lowercase-name-p name))
                             (format "%s: runbook variables are lowercase shell names" slot))
                            ((member name runbook--generated-variables)
                             (format "%s: %s is set by the runner, not declared" slot name)))))))))

(defun runbook--declarations (pos)
  "Return the variables the heading at POS sees, as (DECLARATIONS . PROBLEMS).
DECLARATIONS is an alist from each name to its nearest declaration: one
on the heading wins over one on an ancestor, which wins over the file's.
Nothing passes between siblings.  PROBLEMS are the refused declarations
in sight."
  (let (declarations problems)
    (dolist (scope (runbook--scopes pos))
      (let (names)
        (pcase-dolist (`(,property ,value) (plist-get scope :properties))
          (when-let* ((declaration (runbook--parse-declaration property value scope)))
            (let ((name (plist-get declaration :name)))
              (cond ((plist-get declaration :problem)
                     (push (plist-get declaration :problem) problems))
                    ((member name names)
                     (push (format "%s: %s is declared twice there"
                                   (runbook--describe-slot declaration) name)
                           problems))
                    (t
                     (push name names)
                     (unless (assoc name declarations)
                       (push (cons name declaration) declarations)))))))))
    (cons (nreverse declarations) (nreverse problems))))

(defun runbook--slot-set-by (declaration)
  "Return the id of the step that filled the slot DECLARATION, or nil."
  (runbook--scope-property (plist-get declaration :scope)
                           (concat "SET_BY-" (plist-get declaration :name))))

(defun runbook-runtime-directory (file)
  "Return the directory on the Emacs host that keeps run-time state of FILE.
FILE is the runbook's file name.  The directory is
$XDG_RUNTIME_DIR/runbook/<hash of FILE>/: private to the user and gone
after a reboot.  It holds `vars', the sensitive values, and `tmp/', the
directory of sl_tmp.  Return nil when XDG_RUNTIME_DIR is not set."
  (let ((runtime (getenv "XDG_RUNTIME_DIR")))
    (when (and file runtime (not (string-empty-p runtime)))
      (file-name-as-directory
       (expand-file-name (substring (secure-hash 'sha1 file) 0 16)
                         (expand-file-name "runbook" runtime))))))

(defun runbook--store-file (file)
  "Return the file that keeps the sensitive values of the runbook FILE, or nil."
  (when-let* ((directory (runbook-runtime-directory file)))
    (expand-file-name "vars" directory)))

(defun runbook--read-store (file)
  "Return the sensitive values kept for the runbook FILE, or nil.
A plist: :salt, a random string, and :values, an alist from (KEY . NAME),
a scope's key and a variable's name, to the value."
  (when-let* ((store (runbook--store-file file))
              ((file-readable-p store)))
    (with-temp-buffer
      (insert-file-contents store)
      (ignore-errors (read (current-buffer))))))

(defun runbook--store-value (store declaration)
  "Return the value STORE keeps for the slot DECLARATION, or nil."
  (cdr (assoc (cons (plist-get (plist-get declaration :scope) :key) (plist-get declaration :name))
              (plist-get store :values))))

(defun runbook--random-string ()
  "Return a random hex string, for a salt."
  (secure-hash 'sha256 (format "%s %s %s %s" (random) (random) (current-time) (emacs-pid))))

(defun runbook--write-store-value (file declaration value)
  "Keep VALUE of the slot DECLARATION for the runbook FILE; nil forgets it.
The file is readable by the user only."
  (let ((store-file (or (runbook--store-file file)
                        (user-error "XDG_RUNTIME_DIR is not set; a sensitive value has nowhere to go")))
        (key (cons (plist-get (plist-get declaration :scope) :key) (plist-get declaration :name))))
    (with-file-modes #o700
      (make-directory (file-name-directory store-file) t))
    (let* ((store (runbook--read-store file))
           (values (assoc-delete-all key (copy-alist (plist-get store :values)))))
      (when value
        (push (cons key value) values))
      (with-file-modes #o600
        (let ((coding-system-for-write 'utf-8-unix)
              (print-length nil)
              (print-level nil))
          (with-temp-file store-file
            (prin1 (list :salt (or (plist-get store :salt) (runbook--random-string))
                         :values values)
                   (current-buffer)))))
      (set-file-modes store-file #o600))))

(defun runbook--declaration-value (declaration store)
  "Return (VALUE . PROBLEM) of the variable DECLARATION.
STORE holds the sensitive values kept on the Emacs host.  An empty slot,
or a sensitive one whose value is no longer kept, has no value and a
PROBLEM saying so.  Away from the Emacs host (`runbook-on-emacs-host'
nil) a kept value has no value and no problem: only that host knows."
  (let ((name (plist-get declaration :name))
        (value (plist-get declaration :value)))
    (cond ((string-empty-p value)
           (cons nil (format (concat "%s is unresolved: %s is empty; shell assignments do not fill runbook slots. "
                                     "Use :extract in an earlier block or :INPUT in an earlier step, "
                                     "or remove the declaration if this is only a shell local.")
                             name (runbook--describe-slot declaration))))
          ((and (plist-get declaration :sensitive) (equal value runbook-mask))
           (let ((kept (runbook--store-value store declaration)))
             (cond
              (kept (cons kept nil))
              ((not runbook-on-emacs-host) (cons nil nil))
              (t
               (cons nil (format "%s is unresolved: its value is no longer kept on the Emacs host%s"
                                 name
                                 (if-let* ((by (runbook--slot-set-by declaration)))
                                     (format "; run %s again" by)
                                   "")))))))
          (t (cons value nil)))))

(defun runbook--command-variables (command)
  "Return the names of the lowercase variables COMMAND refers to, in order.
Those are $name, ${name...} and ${#name}, wherever they are, also in
single quotes."
  (let ((case-fold-search nil)
        (start 0)
        names)
    (while (string-match "\\$\\(?:{#?\\)?\\([A-Za-z_][A-Za-z0-9_]*\\)" command start)
      (let ((name (match-string 1 command)))
        (when (runbook--lowercase-name-p name)
          (cl-pushnew name names :test #'equal)))
      (setq start (match-end 0)))
    (nreverse names)))

(defun runbook--tmp-directory (file)
  "Return the directory of sl_tmp for the runbook FILE, or nil."
  (when-let* ((directory (runbook-runtime-directory file)))
    (expand-file-name "tmp/" directory)))

(defun runbook--resolve-variables (names declarations store where &optional row)
  "Resolve the variables NAMES a block refers to.
DECLARATIONS are those the block's step sees, STORE the kept sensitive
values and WHERE where the block runs.  Names that are neither declared
nor generated are the block's own shell variables and are left out.
Return a list of plists :name :value :sensitive :source :stored :set-by,
:empty-slot-name for an empty declaration, :problem when the variable is
unresolved, and :host-only when only the Emacs host has its value (see
`runbook-on-emacs-host')."
  (let (variables)
    (dolist (name names)
      (let ((declaration (cdr (assoc name declarations))))
        (cond
         ((equal name "sl_tmp")
          (let ((directory (and runbook-on-emacs-host
                                (runbook--tmp-directory (and buffer-file-name (runbook--file-key))))))
            (when (and directory (runbook--slug-p row))
              (setq directory (expand-file-name (concat row "/") directory)))
            (push (list :name name :value directory :tmp-directory directory
                        :host-only (not runbook-on-emacs-host)
                        :source "generated: a directory on the Emacs host"
                        :problem (cond ((plist-get where :remote)
                                        (format "sl_tmp is on the Emacs host; not available on %s"
                                                (plist-get where :host)))
                                       ((not runbook-on-emacs-host) nil)
                                       ((null directory) "sl_tmp is unresolved: XDG_RUNTIME_DIR is not set")))
                  variables)))
         ((equal name "sl_row")
          (push (list :name name :value row :source "generated: row :ID:"
                      :problem (unless row "sl_row is unresolved: the step is not in a matrix row"))
                variables))
         (declaration
          (pcase-let* ((`(,value . ,problem) (runbook--declaration-value declaration store))
                       (by (runbook--slot-set-by declaration))
                       (stored (and (plist-get declaration :sensitive)
                                    (equal (plist-get declaration :value) runbook-mask))))
            (push (list :name name
                        :value value
                        :sensitive (plist-get declaration :sensitive)
                        :stored stored
                        :host-only (and stored (not runbook-on-emacs-host))
                        :set-by by
                        :empty-slot-name (when (string-empty-p (plist-get declaration :value)) name)
                        :source (concat (runbook--describe-slot declaration)
                                        (if (and by value) (format ", set by %s" by) ""))
                        :problem problem)
                  variables))))))
    (nreverse variables)))

(defun runbook--hash-variables (variables store)
  "Return VARIABLES as the (NAME . TEXT) pairs `runbook-block-hash' covers.
A sensitive value kept on the Emacs host is hashed with STORE's salt, so
the block hash in the file tells nothing about it."
  (mapcar (lambda (variable)
            (let ((value (plist-get variable :value)))
              (cons (plist-get variable :name)
                    (cond ((null value) "\0unresolved")
                          ((plist-get variable :stored)
                           (secure-hash 'sha256 (concat (or (plist-get store :salt) "") "\0" value)))
                          ((plist-get variable :sensitive) (secure-hash 'sha256 value))
                          (t value)))))
          variables))

(defun runbook-parse-extract (value)
  "Parse the :extract header argument VALUE into a list of (NAME . REGEXP).
VALUE holds a Lisp list (NAME \"regexp\") for each variable the block's
output fills, such as (dev \"^\\\\(/dev/hidraw[0-9]+\\\\)\").  Signal
`user-error' on a malformed VALUE."
  (let ((value (cond ((null value) nil)
                     ((stringp value) value)
                     (t (prin1-to-string value))))
        (pos 0)
        targets)
    (while (and value (string-match-p "[^ \t\n]" value pos))
      (pcase-let ((`(,form . ,next)
                   (condition-case nil
                       (read-from-string value pos)
                     (error (user-error ":extract: cannot read %s" (string-trim (substring value pos)))))))
        (setq pos next)
        (pcase form
          (`(,(and name (pred symbolp)) ,(and regexp (pred stringp)))
           (let ((name (symbol-name name)))
             (unless (runbook--lowercase-name-p name)
               (user-error ":extract %s: runbook variables are lowercase shell names" name))
             (when (member name runbook--generated-variables)
               (user-error ":extract %s: it is set by the runner" name))
             (when (assoc name targets)
               (user-error ":extract %s: named twice" name))
             (condition-case err
                 (string-match-p regexp "")
               (invalid-regexp (user-error ":extract %s: regexp %S is invalid: %s" name regexp (cadr err))))
             (push (cons name regexp) targets)))
          (_ (user-error ":extract needs (name \"regexp\") lists, not %S" form)))))
    (nreverse targets)))

(defun runbook-extract-matches (regexp text)
  "Return the distinct non-empty values REGEXP extracts from TEXT, in order.
Each is what its group 1 matched when that took part in the match, else
the whole match.  Letter case counts."
  (let ((case-fold-search nil)
        (start 0)
        values)
    (while (and (<= start (length text)) (string-match regexp text start))
      (let ((value (or (match-string 1 text) (match-string 0 text))))
        (unless (string-empty-p value)
          (cl-pushnew value values :test #'equal)))
      (setq start (max (1+ (match-beginning 0)) (match-end 0))))
    (nreverse values)))

(defun runbook--resolve-targets (targets declarations sensitive)
  "Find the slot of each :extract target in TARGETS, (NAME . REGEXP) pairs.
DECLARATIONS are those the step sees; SENSITIVE is non-nil for a
sensitive block, whose values may only go to sensitive slots.  Return
\(RESOLVED . PROBLEMS); each resolved target is a plist :name :regexp
:sensitive :slot."
  (let (resolved problems)
    (pcase-dolist (`(,name . ,regexp) targets)
      (let ((declaration (cdr (assoc name declarations))))
        (cond ((null declaration)
               (push (format "extract %s: no :VAR-%s: slot on the step, its ancestors or the file; declare it empty where the steps using it see it"
                             name name)
                     problems))
              ((and sensitive (not (plist-get declaration :sensitive)))
               (push (format "extract %s: the block is sensitive, so its slot must be :VAR-%s+sensitive:, not %s"
                             name name (runbook--describe-slot declaration))
                     problems))
              (t
               (push (list :name name :regexp regexp
                           :sensitive (plist-get declaration :sensitive)
                           :slot (runbook--describe-slot declaration))
                     resolved)))))
    (cons (nreverse resolved) (nreverse problems))))

(defun runbook--step-runner (heading)
  "Return the runner the step at HEADING names, \"ghostel\" by default.
That is its :RUNNER: property, or one inherited from an ancestor or
the file."
  (or (car (runbook--inherited-property heading "RUNNER")) "ghostel"))

(defconst runbook--runners '("ghostel" "manual")
  "Runners a step can name.")

(defun runbook--step-review (heading)
  "Return who reviews a passing run of the step at HEADING, or nil.
That is its :REVIEW: property, or one inherited from an ancestor (a
phase, a matrix phase or row) or the file.  With \"agent\" a run that
passes leaves the step AGNT, not DONE, until the agent settles it."
  (car (runbook--inherited-property heading "REVIEW")))

(defconst runbook--reviewers '("agent")
  "Who a :REVIEW: property can name.")


;;; Blocks and steps

(defun runbook--block-variables (command declarations store where row call)
  "Bind each formal parameter once, before collecting other shell variables."
  (let ((defaults (plist-get call :defaults)) bindings)
    (dolist (default defaults)
      (let* ((name (car default))
             (explicit (assoc name (plist-get call :explicit)))
             (slot (cdr (assoc name declarations)))
             (binding (cond (explicit (cdr explicit)) (slot (list :reference name)) (t (cdr default))))
             (origin (cond (explicit "call argument") (slot nil) (t "library default")))
             (ref (plist-get binding :reference))
             (var (if ref
                      (or (car (runbook--resolve-variables (list ref) declarations store where row))
                          (list :problem (format "%s is unresolved: no runbook variable %s" name ref)
                                :source ref))
                    (list :value (plist-get binding :literal)))))
        (setf (plist-get var :name) name
              (plist-get var :sensitive) (or (plist-get slot :sensitive) (plist-get var :sensitive))
              (plist-get var :source) (string-join (delq nil (list origin (plist-get var :source))) " ← "))
        (push var bindings)))
    (append (nreverse bindings)
            (runbook--resolve-variables
             (cl-remove-if (lambda (name) (assoc name defaults)) (runbook--command-variables command))
             declarations store where row))))

(defun runbook--resolve-block (pos &optional declarations row)
  "Resolve the step's source block or library call at POS, never evaluating it."
  (condition-case err
      (runbook--resolve-command pos declarations row)
    (error (cons (list :command "" :runner "ghostel"
                       :where (runbook-default-where buffer-file-name))
                 (list (error-message-string err))))))

(defun runbook--resolve-command (pos declarations row)
  (save-excursion
    (goto-char pos)
    (let* ((element (org-element-at-point))
           (call (and (eq (org-element-type element) 'babel-call) (runbook--call-spec element)))
           (source (or (plist-get call :source) element))
           (params (if call (plist-get call :params) (runbook--source-params source)))
           (lang (org-element-property :language source))
           (body (org-babel--normalize-body source))
           (errexit (assq :errexit params))
           (heading (save-excursion (org-back-to-heading t) (point)))
           (declarations (car (or declarations (runbook--declarations heading))))
           (sensitive (if call (plist-get call :sensitive) (runbook--flag-true-p (cdr (assq :sensitive params)))))
           (store (and runbook-on-emacs-host buffer-file-name (runbook--read-store (runbook--file-key))))
           problems shell command expect targets)
      (if (assoc lang runbook--shells)
          (setq shell (cdr (assoc lang runbook--shells)))
        (push (format "language %s is not a shell (one of %s)" lang
                      (mapconcat #'car runbook--shells ", "))
              problems))
      (setq command
            (condition-case err
                (runbook--expand-body body nil (equal (cdr (assq :noweb-prefix params)) "no"))
              (error
               (push (format "noweb: %s" (error-message-string err)) problems)
               body)))
      (setq expect
            (condition-case err
                (runbook-parse-expect (cdr (assq :expect params)))
              (user-error (push (error-message-string err) problems) nil)))
      (pcase-let ((`(,resolved . ,target-problems)
                   (runbook--resolve-targets
                    (condition-case err
                        (runbook-parse-extract (cdr (assq :extract params)))
                      (user-error (push (error-message-string err) problems) nil))
                    declarations sensitive)))
        (setq targets resolved
              problems (append (reverse target-problems) problems)))
      (let ((runner (if-let* ((header (cdr (assq :runner params))))
                        (format "%s" header)
                      (runbook--step-runner heading))))
        (unless (member runner runbook--runners)
          (push (format "runner %s is not supported (one of %s)" runner
                        (string-join runbook--runners ", "))
                problems))
        (when (and (not call) (assq :var params))
          (push ":var is not supported; declare :VAR-name: properties" problems))
        (when (assq :dir params)
          (push ":dir is not supported; use :where" problems))
        (pcase-let* ((`(,where . ,where-problem) (runbook--resolve-where heading (cdr (assq :where params))))
                     (variables (runbook--block-variables command declarations store where row call))
                     (errexit-line (and (or (null errexit) (runbook--flag-true-p (cdr errexit)))
                                        (runbook-errexit-preamble shell))))
          (when where-problem
            (push where-problem problems))
          (let* ((hashable (and (null problems)
                                (not (cl-some (lambda (variable)
                                                (or (plist-get variable :host-only)
                                                    (plist-get variable :problem)))
                                              variables))))
                 (bindings (and hashable (runbook--hash-variables variables store))))
            (cons (list :lang lang
                        :shell shell
                        :command command
                        :noweb (runbook--noweb-names body)
                        :library (plist-get call :name)
                        :setting-sources (plist-get call :sources)
                        :expect expect
                        :extract targets
                        :sensitive sensitive
                        :errexit errexit-line
                        :runner runner
                        :where where
                        :variables variables
                        :hash (and hashable (runbook-block-hash lang errexit-line command bindings expect))
                        :legacy-hash (and hashable (runbook--legacy-block-hash lang errexit-line command bindings)))
                  (nreverse problems))))))))

(defun runbook-block-hash (lang errexit command &optional variables expect)
  "Return the fingerprint of a block's command and parsed EXPECT checks.
It covers LANG, the ERREXIT line, the expanded COMMAND and the VARIABLES
it gets, (NAME . TEXT) pairs as `runbook--hash-variables' makes them.
The 16-digit fingerprint cannot match an older, 8-digit command hash,
which did not cover :expect (not even the absence of an expectation)."
  (let ((print-length nil)
        (print-level nil)
        (print-circle nil)
        (print-escape-newlines t)
        (print-escape-control-characters t)
        (print-escape-multibyte nil)
        (print-escape-nonascii nil))
    (substring (secure-hash 'sha1 (prin1-to-string (list lang errexit command variables expect))) 0 16)))

(defun runbook--legacy-block-hash (lang errexit command variables)
  "Return the old command hash, usable only to identify unverified evidence."
  (substring (secure-hash 'sha1 (string-join
                                 (append (list (or lang "") (or errexit "") (or command ""))
                                         (mapcar (pcase-lambda (`(,name . ,text)) (concat name "=" text))
                                                 variables))
                                 "\0"))
             0 8))

(defun runbook--stored-block-states ()
  "Return the :BLOCKS: of the step at point as (HASH . STATE) pairs, in order."
  (when-let* ((value (org-entry-get nil "BLOCKS")))
    (delq nil (mapcar (lambda (entry)
                        (when (string-match "\\`\\([0-9a-f]+\\)=\\([A-Z]+\\)\\'" entry)
                          (cons (match-string 1 entry) (match-string 2 entry))))
                      (split-string value)))))

(defun runbook--block-state (block stored)
  "Classify resolved BLOCK against STORED states of the step at point.
UNKNOWN means historical evidence cannot verify this block; TODO means
it has no matching evidence.  A heading keyword is not block evidence."
  (let ((hash (plist-get block :hash)))
    (cond
     ((cl-some (lambda (variable) (plist-get variable :host-only)) (plist-get block :variables)) "UNKNOWN")
     ((null hash) "TODO")
     ((cdr (assoc hash stored)))
     ((member (cdr (assoc (plist-get block :legacy-hash) stored)) '("DONE" "FAIL")) "UNKNOWN")
     ((and (not (org-entry-get nil "BLOCKS"))
           (member (org-get-todo-state) '("DONE" "FAIL" "AGNT"))) "UNKNOWN")
     (t "TODO"))))

(defun runbook--current-blocks ()
  "Return the resolved commands of the step at point, in order."
  (let* ((heading (save-excursion (org-back-to-heading t) (point)))
         (declarations (runbook--declarations heading))
         (row (runbook--step-row (runbook--layout) heading)))
    (mapcar (lambda (position)
              (car (runbook--resolve-block position declarations (plist-get row :id))))
            (runbook--entry-commands))))

(defun runbook--current-block-hashes ()
  "Return the fingerprint of each command of the step at point, in order."
  (mapcar (lambda (block) (plist-get block :hash)) (runbook--current-blocks)))

(defun runbook-step-block-states ()
  "Return the state of each current command of the step at point, in order."
  (let ((stored (runbook--stored-block-states)))
    (mapcar (lambda (block) (runbook--block-state block stored)) (runbook--current-blocks))))

(defun runbook--input-spec (value)
  "Parse the :INPUT: property VALUE, name or name+sensitive.
Return (NAME . SENSITIVE), or nil when VALUE is malformed."
  (let ((case-fold-search nil))
    (when (string-match "\\`[ \t]*\\([^+ \t]+\\)\\(\\+sensitive\\)?[ \t]*\\'" value)
      (let ((name (match-string 1 value)))
        (and (runbook--lowercase-name-p name)
             (cons name (and (match-beginning 2) t)))))))

(defun runbook--resolve-input (value declarations)
  "Resolve an input step whose :INPUT: is VALUE.
DECLARATIONS are those the step sees.  Return (INPUT . PROBLEMS), INPUT
being a plist :name :sensitive :slot."
  (let ((spec (runbook--input-spec value)))
    (if (null spec)
        (cons nil (list (format ":INPUT: %s: write a lowercase variable name, or name+sensitive" value)))
      (let* ((name (car spec))
             (sensitive (cdr spec))
             (declaration (cdr (assoc name declarations))))
        (cond ((null declaration)
               (cons nil (list (format "input %s: no :VAR-%s: slot on the step, its ancestors or the file; declare it empty where the steps using it see it"
                                       name name))))
              ((and sensitive (not (plist-get declaration :sensitive)))
               (cons nil (list (format "input %s: a sensitive value needs a :VAR-%s+sensitive: slot, not %s"
                                       name name (runbook--describe-slot declaration)))))
              ((and (not sensitive) (plist-get declaration :sensitive))
               (cons nil (list (format "input %s: its slot %s is sensitive; write :INPUT: %s+sensitive"
                                       name (runbook--describe-slot declaration) name))))
              (t (cons (list :name name :sensitive sensitive
                             :slot (runbook--describe-slot declaration))
                       nil)))))))

(defun runbook--block-changed-p (index hash stored hashes)
  "Return non-nil if the block at INDEX with HASH changed since the step last ran.
STORED is the step's :BLOCKS: in order, HASHES those of its blocks now.
It did when the block that was at INDEX has a hash no block has now: its
command, a variable it gets, or its :expect changed."
  (when-let* ((before (car (nth (1- index) stored))))
    (and (not (equal before hash))
         (not (member before hashes)))))

(defun runbook--step-row (layout pos)
  (when-let* ((step (cl-find pos (plist-get layout :steps) :key (lambda (s) (plist-get s :pos))))
              (row (plist-get step :row)))
    (cl-find row (plist-get layout :rows) :key (lambda (r) (plist-get r :pos)))))

(defun runbook-resolve-step-at (pos &optional block out-of-order)
  "Return what running the step whose heading is at POS would do.
With BLOCK, a 1-based index, only that src block of the step runs;
without it, all of them in order, stopping at the first that fails.
Earlier unfinished steps block the run, except those in other rows of
this matrix.  OUT-OF-ORDER bypasses ordering but not validation.
The result is a plist:

  :id :title :status  the step and its recorded heading keyword
  :row                enclosing matrix row ID, if any
  :kind               `blocks', a step that runs its src blocks;
                      `input', a step that asks for a value (:INPUT:);
                      `checklist', a manual step without blocks, done
                      by ticking its checkboxes
  :input              for an input step, a plist :name :sensitive :slot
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
    :extract            the variables its output fills, each a plist
                        :name :regexp :sensitive :slot
    :sensitive          non-nil when no output may be stored
    :errexit            the line run before the command, or nil
                        when the block says `:errexit no'
    :runner :where      its runner and where it runs
    :library            name of the called block, if any
    :setting-sources    origins of a library call's settings
    :variables          the runbook variables it gets; each a plist
                        :name :value :sensitive :source :stored
                        :set-by, :empty-slot-name for an empty declaration,
                        :problem when it is unresolved, and :host-only
                        when only the Emacs host has it
    :hash               `runbook-block-hash' of the command and :expect;
                        nil when unresolved, including a :host-only
                        variable away from the Emacs host
    :state              DONE or FAIL for matching evidence, TODO when
                        not run or changed, UNKNOWN when older evidence
                        or host-only bindings cannot be verified
    :changed            non-nil when it changed since the last run
  :variables          those of the blocks that run, each name once
  :per-block-bindings non-nil for multiple commands including a call;
                      read :variables per block for the effective binding
  :where              plist (:host :directory :source), with :remote
                      for a remote directory, and :given and :value,
                      the place as written, when it is not the default
  :runner             the runner's name, \"ghostel\" or \"manual\"
  :review             who reviews a run that passes, \"agent\" (the
                      step then becomes AGNT, not DONE), or nil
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
          (layout (runbook--layout))
          (row (runbook--step-row layout heading-pos))
          (positions (runbook--entry-commands))
          (declared (runbook--declarations heading-pos))
          (input-value (org-entry-get nil "INPUT"))
          (step-runner (runbook--step-runner heading-pos))
          (kind (cond (input-value 'input)
                      ((and (null positions) (equal step-runner "manual")) 'checklist)
                      (t 'blocks)))
          (resolved (mapcar (lambda (position) (runbook--resolve-block position declared (plist-get row :id)))
                            positions))
          (hashes (mapcar (lambda (entry) (plist-get (car entry) :hash)) resolved))
          (stored (runbook--stored-block-states))
          (count (length positions))
          (step-where (car (runbook--resolve-where heading-pos nil)))
          (review (runbook--step-review heading-pos))
          problems blocks blocked-by input)
     (unless (and id (not (string-blank-p id)))
       (push "the step has no :ID: property" problems))
     (unless (cl-find pos (plist-get layout :steps) :key (lambda (s) (plist-get s :pos)))
       (push "not a runnable step" problems))
     (dolist (r (plist-get layout :rows))
       (when (or (eq row r) (and (< (plist-get r :pos) pos)
                                 (not (equal (plist-get r :phase) (plist-get row :phase)))))
         (dolist (issue (runbook--row-problems layout r)) (push issue problems))))
     (unless buffer-file-name
       (push "the runbook is not saved to a file" problems))
     (when (and review (not (member review runbook--reviewers)))
       (push (format ":REVIEW: %s: only %s reviews a step" review (string-join runbook--reviewers ", "))
             problems))
     (dolist (problem (cdr declared))
       (push problem problems))
     (pcase kind
       ('input
        (when positions
          (push "an input step has no src block" problems))
        (pcase-let ((`(,spec . ,input-problems) (runbook--resolve-input input-value (car declared))))
          (setq input spec)
          (dolist (problem input-problems)
            (push problem problems))))
       ('checklist nil)
       (_
        (let ((runners (delete-dups (mapcar (lambda (entry) (plist-get (car entry) :runner)) resolved)))
              (places (delete-dups (mapcar (lambda (entry) (plist-get (plist-get (car entry) :where) :directory))
                                           resolved))))
          (when (cdr runners)
            (push (format "the blocks mix runners (%s); a step runs with one" (string-join runners ", "))
                  problems))
          (when (cdr places)
            (push (format "the blocks name different places (%s); a step runs in one" (string-join places ", "))
                  problems)))
        (cond
         ((null positions) (push "the step has no src block" problems))
         ((and block (not (<= 1 block count)))
          (push (format "the step has no block %d" block) problems))
         (t
          (cl-loop
           for (plist . block-problems) in resolved
           for index from 1
           when (or (null block) (= index block))
           do (let* ((hash (plist-get plist :hash))
                     (state (runbook--block-state plist stored)))
                (push (append (list :index index) plist
                              (list :state state
                                    :changed (and hash (equal state "TODO")
                                                  (runbook--block-changed-p index hash stored hashes))))
                      blocks)
                (dolist (problem block-problems)
                  (push (if (> count 1) (format "block %d: %s" index problem) problem)
                        problems))))))))
     (setq blocks (nreverse blocks))
     (let ((variables (runbook--run-variables blocks)))
       (dolist (entry blocks)
         (dolist (variable (plist-get entry :variables))
           (when-let* ((problem (plist-get variable :problem)))
             (push problem problems))))
       (dolist (step (plist-get layout :steps))
         (when (and (< (plist-get step :pos) heading-pos)
                    (not (and row (equal (plist-get step :phase) (plist-get row :phase))
                              (not (equal (plist-get step :row) (plist-get row :pos))))))
           (let ((status (plist-get step :status))
                 (name (or (plist-get step :id) (plist-get step :title))))
             (unless (member status runbook--finished-statuses)
               (push (format "%s (%s)" name status) blocked-by)
               (unless out-of-order
                 (push (format "blocked by step %s (%s): %s" name status
                               (cond ((equal status "AGNT")
                                      "it waits on the agent; C-u C-c C-c runs out of order")
                                     ((member status runbook--failed-statuses)
                                      "fix and re-run it, or mark it CNCL")
                                     (t "run it first, mark it CNCL, or C-u C-c C-c to run out of order")))
                       problems))))))
       (goto-char heading-pos)
       (list :id id :row (plist-get row :id)
             :title (substring-no-properties (org-get-heading t t t t))
             :status (org-get-todo-state)
             :kind kind
             :input input
             :attempt (1+ (runbook--attempts))
             :scope (or block 'all)
             :block-count count
             :blocks blocks
             :variables variables
             :per-block-bindings (and (cdr blocks) (cl-some (lambda (b) (plist-get b :library)) blocks) t)
             :where (if blocks (plist-get (car blocks) :where) step-where)
             :runner (if blocks (plist-get (car blocks) :runner) step-runner)
             :review review
             :by-hand (runbook-step-hand-note)
             :blocked-by (nreverse blocked-by)
             :out-of-order (and out-of-order blocked-by t)
             :problems (nreverse problems))))))

(defun runbook--run-variables (blocks)
  "Return the variables BLOCKS get, each name once, in order."
  (let (variables)
    (dolist (block blocks)
      (dolist (variable (plist-get block :variables))
        (unless (cl-find (plist-get variable :name) variables
                         :key (lambda (seen) (plist-get seen :name)) :test #'equal)
          (push variable variables))))
    (nreverse variables)))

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
what a terminal leaves visible.  It is the fallback where no terminal
buffer holds the output: pasted output, and that of a runner that sets
no `runbook-run-capture-function'."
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
      (when runbook-mode (runbook--refresh-grids))
      (if (eq conflict 'conflict)
          (display-warning 'runbook
                           (format "%s changed on disk and has unsaved changes; step %s was updated in the buffer only"
                                   (buffer-name) id))
        (runbook--save)))))

(defun runbook--note-hand-change ()
  "Record that the human set the status of the step at point.
On `org-after-todo-state-change-hook'; the runner's own changes don't
count, and neither do edits to the file outside Emacs."
  (when (and (not runbook--runner-writing) (runbook--step-heading-at-point))
    (org-entry-put nil "SET_BY" "hand")
    (org-entry-put nil "SET_AT" (format-time-string (org-time-stamp-format t t)))
    (runbook--refresh-summaries)
    (runbook--remove-tmp-when-finished)
    (runbook--refresh-grids)))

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


;;; Slots

(defun runbook--drawer-property-line (property)
  "Move to the line of PROPERTY in the drawer of the heading at point.
The name compares with case.  Return non-nil when found."
  (org-back-to-heading t)
  (when-let* ((drawer (org-get-property-block)))
    (goto-char (car drawer))
    (let ((case-fold-search nil))
      (when (re-search-forward (concat "^[ \t]*:" (regexp-quote property) ":") (cdr drawer) t)
        (beginning-of-line)
        t))))

(defun runbook--file-property-line (property)
  "Move to the last #+PROPERTY: line of PROPERTY; return non-nil when found.
The name compares with case."
  (goto-char (point-max))
  (let ((case-fold-search nil)
        found)
    (while (and (not found)
                (re-search-backward (concat "^[ \t]*#\\+[Pp][Rr][Oo][Pp][Ee][Rr][Tt][Yy]:[ \t]+"
                                            (regexp-quote property) "\\(?:[ \t]\\|$\\)")
                                    nil t))
      (setq found (eq (org-element-type (save-match-data (org-element-at-point))) 'keyword)))
    found))

(defun runbook--set-scope-property (scope property value)
  "Set PROPERTY in SCOPE to VALUE; nil removes the property.
In the file, that is a #+PROPERTY: line; a new one goes after the last
of them."
  (if-let* ((heading (plist-get scope :pos)))
      (save-excursion
        (goto-char heading)
        (cond ((and value (runbook--drawer-property-line property))
               (looking-at "^\\([ \t]*:[^:\n]+:\\).*$")
               (replace-match (concat (match-string 1) (if (string-empty-p value) "" (concat " " value)))
                              t t))
              (value (org-entry-put heading property value))
              (t (org-entry-delete heading property))))
    (save-excursion
      (cond ((runbook--file-property-line property)
             (if value
                 (progn (looking-at ".*$")
                        (replace-match (string-trim-right (format "#+PROPERTY: %s %s" property value))
                                       t t))
               (delete-region (line-beginning-position) (min (point-max) (1+ (line-end-position))))))
            (value
             (goto-char (point-max))
             (if (let ((case-fold-search t))
                   (re-search-backward "^[ \t]*#\\+PROPERTY:" nil t))
                 (forward-line 1)
               (goto-char (point-min)))
             (insert (string-trim-right (format "#+PROPERTY: %s %s" property value)) "\n"))))))

(defun runbook--fill-slot (step name value set-by)
  "Put VALUE into the slot of the variable NAME that the step at STEP sees.
SET-BY is the id of the step that produced it.  A nil VALUE empties the
slot.  A sensitive value is kept on the Emacs host; the file shows
`runbook-mask'."
  (let* ((step (copy-marker step))
         (declaration (or (cdr (assoc name (car (runbook--declarations step))))
                          (user-error "No :VAR-%s: slot for the step to fill" name)))
         (scope (plist-get declaration :scope))
         (sensitive (plist-get declaration :sensitive)))
    (when (and value (not sensitive) (string-search "\n" value))
      (user-error "The value of %s spans lines; a slot holds one line" name))
    (when sensitive
      (runbook--write-store-value (runbook--file-key) declaration value))
    (runbook--set-scope-property scope (plist-get declaration :property)
                                 (cond ((null value) "")
                                       (sensitive runbook-mask)
                                       (t value)))
    ;; The declaration's scope may have moved with the change above.
    (let ((scope (plist-get (cdr (assoc name (car (runbook--declarations step)))) :scope)))
      (runbook--set-scope-property scope (concat "SET_BY-" name) (and value set-by)))))

(defun runbook--sensitive-values (variables)
  "Return every sensitive value known for the runbook in the current buffer.
Those are the sensitive ones among VARIABLES, the values kept on the
Emacs host for the runbook, and values written into :VAR-x+sensitive:
declarations."
  (let ((values (delq nil (mapcar (lambda (variable)
                                    (and (plist-get variable :sensitive) (plist-get variable :value)))
                                  variables))))
    (when buffer-file-name
      (dolist (entry (plist-get (runbook--read-store (runbook--file-key)) :values))
        (push (cdr entry) values)))
    (org-with-wide-buffer
     (goto-char (point-min))
     (let ((case-fold-search t))
       (while (re-search-forward
               "^[ \t]*\\(?:#\\+PROPERTY:[ \t]+\\|:\\)VAR-[^:+ \t\n]+\\+sensitive:?[ \t]+\\(.*?\\)[ \t]*$"
               nil t)
         (let ((value (match-string-no-properties 1)))
           (unless (member value (list "" runbook-mask))
             (push value values))))))
    (delete-dups values)))

(defun runbook-mask-output (text values)
  "Return TEXT with each of VALUES of 4 or more characters shown as `runbook-mask'."
  (dolist (value (sort (cl-remove-if (lambda (value) (< (length value) 4)) values)
                       (lambda (a b) (> (length a) (length b))))
                 text)
    (setq text (string-replace value runbook-mask text))))


;;; Runs

(cl-defstruct (runbook-block-run (:constructor runbook-block-run--create) (:copier nil))
  "One src block within a run: what it runs and how it ended.
CHUNKS is its raw output, kept when the runner does not capture it;
OUTPUT is the text its terminal showed, when the runner captures it.
EXTRACTED holds what each of its :extract targets found, (TARGET . VALUES)."
  index hash lang shell command expect extract sensitive errexit variables
  chunks output exit failures extracted)

(cl-defstruct (runbook-run (:constructor runbook-run--create) (:copier nil))
  "One attempt at running a step, or one block of it.
MASKS are the sensitive values that results and logs must not show.
CAPTURE-FUNCTION, when the runner sets it, takes each block's output from
the terminal as it shows it.  When `runbook-run-receive' sees a block's
start or end marker, it is called with `start' or `end' and TAIL, the
number of characters at the end of the chunk received that follow the
marker: the terminal must first show everything before them.  At `end'
it returns the text the terminal shows since the block's start; it is
also called with `end' and 0 when the command ended within a block."
  file buffer id log-id attempt scope block-count blocks directory runner variables per-block-bindings masks
  command shell environment nonce pending current send-function capture-function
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

(defun runbook--assignment (variable &optional shown)
  "Return the shell assignment of VARIABLE, a plist :name :value :sensitive.
With SHOWN, a sensitive value is `runbook-mask', for display."
  (concat (plist-get variable :name) "="
          (if (and shown (plist-get variable :sensitive))
              runbook-mask
            (shell-quote-argument (plist-get variable :value) t))))

(defun runbook--preamble (variables &optional shown)
  "Return the assignments of VARIABLES, one per line, each ending in a newline.
With SHOWN, sensitive values are masked."
  (mapconcat (lambda (variable) (concat (runbook--assignment variable shown) "\n"))
             variables ""))

(defun runbook--driver-script (run &optional remote)
  "Return the bash script that runs the blocks of RUN in order.
Each block runs in its own shell, between a start and an end marker,
after the assignments of its variables; the terminal shows them with
sensitive values masked.  The real assignments reach the block's shell
in its environment, not on its command line.  Between blocks the script
waits for `runbook-run-receive' to type go-NONCE or stop-NONCE, so a
block whose :expect fails stops the run as a failing command does.
The script first removes itself: from the environment, or, when REMOTE,
from the file it was run from."
  (let* ((nonce (runbook-run-nonce run))
         (count (runbook-run-block-count run))
         (blocks (runbook-run-blocks run))
         (last-block (car (last blocks))))
    (concat
     (if remote "rm -f -- \"$0\"\n" "unset RUNBOOK_DRIVER\n")
     (mapconcat
      (lambda (block)
        (let* ((index (runbook-block-run-index block))
               (errexit (runbook-block-run-errexit block))
               (variables (runbook-block-run-variables block))
               (title (if (> count 1)
                          (format "%s, block %d of %d" (runbook-run-id run) index count)
                        (runbook-run-id run))))
          (concat
           (format "printf '\\n\\033[1m==> %%s\\033[0m\\n' %s\n" (shell-quote-argument title))
           (format "printf '%%s\\n\\n' %s\n"
                   (shell-quote-argument
                    (replace-regexp-in-string
                     "^" "    " (concat (runbook--preamble variables t)
                                        (runbook-block-run-command block)))))
           (format "printf '\\033]7737;runbook:%s:start:%d\\a'\n" nonce index)
           (if variables
               (concat "RUNBOOK_VARS=" (shell-quote-argument (runbook--preamble variables)) " ")
             "")
           (format "%s -c %s\n"
                   (shell-quote-argument (runbook-block-run-shell block))
                   (shell-quote-argument
                    (concat (if variables "eval \"$RUNBOOK_VARS\"; unset RUNBOOK_VARS\n" "")
                            (if errexit (concat errexit "\n") "")
                            (runbook-block-run-command block))))
           "runbook_rc=$?\n"
           (format "printf '\\033]7737;runbook:%s:end:%d:%%d\\a' \"$runbook_rc\"\n" nonce index)
           (if (eq block last-block)
               "exit \"$runbook_rc\"\n"
             (concat "IFS= read -r -s runbook_reply\n"
                     (format "case \"$runbook_reply\" in *go-%s) ;; *) exit $(( runbook_rc ? runbook_rc : 1 )) ;; esac\n"
                             nonce))))))
      blocks ""))))

(defun runbook--write-remote-driver (directory script)
  "Write SCRIPT to a new file on the host of the remote DIRECTORY; return its name.
Only the user can read the file; the script removes it when it starts."
  (let* ((default-directory directory)
         (file (make-nearby-temp-file "runbook-driver-")))
    (set-file-modes file #o600)
    (let ((coding-system-for-write 'utf-8-unix))
      (write-region script nil file nil 'silent))
    file))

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

(defun runbook--run-directory (where)
  "Return the directory a run at WHERE starts in, as an absolute name.
A remote one is checked over its connection."
  (let ((directory (plist-get where :directory)))
    (if (not (file-remote-p directory))
        directory
      (let ((directory (file-name-as-directory (expand-file-name directory))))
        (unless (file-directory-p directory)
          (user-error "No directory %s" directory))
        directory))))

(defun runbook--start (buffer resolution)
  "Start the run that RESOLUTION describes in BUFFER; return the run."
  (with-current-buffer buffer
    (let* ((id (plist-get resolution :id))
           (file (runbook--file-key))
           (manual (equal (plist-get resolution :runner) "manual")))
      (when-let* ((problems (plist-get resolution :problems)))
        (user-error "Step %s cannot run: %s" id (string-join problems "; ")))
      (unless (eq (plist-get resolution :kind) 'blocks)
        (user-error "Step %s runs no blocks" id))
      (runbook--refuse-while-running)
      (when (and (runbook--file-changed-p) (buffer-modified-p))
        (user-error "%s changed on disk and has unsaved changes; save or revert it first"
                    (buffer-name)))
      (let* ((directory (runbook--run-directory (plist-get resolution :where)))
             (remote (file-remote-p directory))
             (default-shell (let ((default-directory directory))
                              (with-connection-local-variables shell-file-name)))
             (blocks (mapcar (lambda (block)
                               (runbook-block-run--create
                                :index (plist-get block :index)
                                :hash (plist-get block :hash)
                                :lang (plist-get block :lang)
                                :shell (or (plist-get block :shell) default-shell)
                                :command (plist-get block :command)
                                :expect (plist-get block :expect)
                                :extract (plist-get block :extract)
                                :sensitive (plist-get block :sensitive)
                                :errexit (plist-get block :errexit)
                                :variables (plist-get block :variables)))
                             (plist-get resolution :blocks)))
             (variables (plist-get resolution :variables))
             (run (runbook-run--create
                   :file file
                   :buffer buffer
                   :id id
                   :log-id (if-let* ((row (plist-get resolution :row))) (concat id "@" row) id)
                   :attempt (plist-get resolution :attempt)
                   :scope (plist-get resolution :scope)
                   :block-count (plist-get resolution :block-count)
                   :blocks blocks
                   :directory directory
                   :runner (plist-get resolution :runner)
                   :variables variables
                   :per-block-bindings (plist-get resolution :per-block-bindings)
                   :masks (runbook--sensitive-values
                           (cl-loop for block in blocks append (runbook-block-run-variables block)))
                   :shell "bash"
                   :command "eval \"$RUNBOOK_DRIVER\""
                   :nonce (runbook--nonce)
                   :started (current-time)))
             driver)
        (unless manual
          (let ((default-directory directory))
            (dolist (shell (cons "bash" (mapcar #'runbook-block-run-shell blocks)))
              (unless (executable-find shell remote)
                (user-error "No %s on %s" shell (if remote (file-remote-p directory 'host) "this host"))))))
        (dolist (block blocks)
          (dolist (variable (runbook-block-run-variables block))
            (when-let* ((tmp (plist-get variable :tmp-directory)))
              (with-file-modes #o700 (make-directory tmp t)))))
        (cond
         (manual)
         (remote
          (setq driver (runbook--write-remote-driver directory (runbook--driver-script run t)))
          (setf (runbook-run-shell run) "sh"
                (runbook-run-command run) (concat "exec bash " (shell-quote-argument (file-local-name driver) t))))
         (t
          (setf (runbook-run-environment run)
                (list (concat "RUNBOOK_DRIVER=" (runbook--driver-script run))))))
        (unless (equal runbook--open-step id)
          (runbook--leave-step runbook--open-step))
        (setq runbook--open-step id)
        (runbook--write-step
         buffer id
         (lambda ()
           (runbook--set-status "NEXT")
           (org-entry-put nil "ATTEMPTS" (number-to-string (runbook-run-attempt run)))
           (dolist (property '("EXIT" "VERDICT" "SET_BY" "SET_AT" "REVIEWED_BY" "REVIEWED_AT"))
             (org-entry-delete nil property))
           ;; A step the agent added late is new until it first runs.
           (when (member "new" (org-get-tags nil t))
             (org-toggle-tag "new" 'off))))
        (push run runbook--live-runs)
        (condition-case err
            (funcall (if manual #'runbook-manual-run runbook-run-function) run)
          (error
           (when driver
             (ignore-errors (delete-file driver)))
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
         (capture (runbook-run-capture-function run))
         (prefix (concat (regexp-quote runbook--marker-prefix) (runbook-run-nonce run))))
    (if (null current)
        ;; Between blocks: only the driver's own lines, shown but not kept.
        (if (string-match (concat prefix ":start:\\([0-9]+\\)\a") pending)
            (let ((index (string-to-number (match-string 1 pending)))
                  (rest (substring pending (match-end 0))))
              (setf (runbook-run-pending run) rest
                    (runbook-run-current run)
                    (cl-find index (runbook-run-blocks run) :key #'runbook-block-run-index))
              (when capture
                (funcall capture 'start (length rest)))
              t)
          (setf (runbook-run-pending run)
                (substring pending (runbook--marker-tail-start pending)))
          nil)
      (if (string-match (concat prefix ":end:[0-9]+:\\([0-9]+\\)\a") pending)
          (let ((exit (string-to-number (match-string 1 pending)))
                (rest (substring pending (match-end 0))))
            (if capture
                (setf (runbook-block-run-output current) (funcall capture 'end (length rest)))
              (push (substring pending 0 (match-beginning 0)) (runbook-block-run-chunks current)))
            (setf (runbook-run-pending run) rest
                  (runbook-run-current run) nil)
            (runbook--end-block run current exit)
            t)
        (let ((keep (runbook--marker-tail-start pending)))
          (unless capture
            (push (substring pending 0 keep) (runbook-block-run-chunks current)))
          (setf (runbook-run-pending run) (substring pending keep))
          nil)))))

(defun runbook--block-raw-output (block)
  "Return all output of BLOCK as decoded text."
  (decode-coding-string (apply #'concat (reverse (runbook-block-run-chunks block))) 'utf-8))

(defun runbook--block-text (block)
  "Return the output of BLOCK as plain text.
That is the text its terminal showed when the runner captured it, else
its raw output without terminal escapes."
  (or (runbook-block-run-output block)
      (runbook-clean-output (runbook--block-raw-output block))))

(defun runbook--judge-block (block exit &optional output)
  "Record that BLOCK ended with EXIT; judge its :expect and run its :extract.
Both look at OUTPUT, by default the block's own output as plain text.
Values are extracted only when the block passed otherwise; a target
that found nothing, or several values for a sensitive slot, which
can't be listed in the file, fails the block."
  (let ((text (or output (runbook--block-text block))))
    (setf (runbook-block-run-exit block) exit
          (runbook-block-run-failures block)
          (runbook-judge-expect (runbook-block-run-expect block) text)
          (runbook-block-run-extracted block) nil)
    (when (and (eql exit 0) (null (runbook-block-run-failures block)))
      (dolist (target (runbook-block-run-extract block))
        (let* ((name (plist-get target :name))
               (values (runbook-extract-matches (plist-get target :regexp) text))
               (failure (cond ((null values) (format "extract: no match for %s" name))
                              ((and (cdr values) (plist-get target :sensitive))
                               (format "extract: several matches for %s" name))
                              ((and (not (plist-get target :sensitive))
                                    (cl-some (lambda (value) (string-search "\n" value)) values))
                               (format "extract: the match for %s spans lines" name)))))
          (push (cons target values) (runbook-block-run-extracted block))
          (when failure
            (setf (runbook-block-run-failures block)
                  (append (runbook-block-run-failures block) (list failure)))))))
    (setf (runbook-block-run-extracted block) (nreverse (runbook-block-run-extracted block)))))

(defun runbook--block-passed-p (block)
  "Return non-nil if BLOCK ended with exit 0 and its :expect and :extract held."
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
        ((and states (cl-every (lambda (state) (equal state "DONE")) states)) "DONE")
        ((member "DONE" states) "NEXT")
        (t "TODO")))

(defun runbook--verdict (run error-message)
  "Return the :VERDICT: of RUN, or nil when none of its blocks was judged.
A block is judged when it has :expect or :extract, or failed for a
reason other than its exit status."
  (let* ((multiple (> (runbook-run-block-count run) 1))
         (judged (cl-remove-if-not (lambda (block) (and (runbook-block-run-exit block)
                                                         (or (runbook-block-run-expect block)
                                                             (runbook-block-run-extract block)
                                                             (runbook-block-run-failures block))))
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

(defun runbook--manual-p (run)
  "Return non-nil if RUN is by hand, with the manual runner."
  (equal (runbook-run-runner run) "manual"))

(defun runbook--write-states (run passed verdict)
  "Write the block states, status and VERDICT of RUN into the step at point.
PASSED says whether the run as a whole passed.  Return the status."
  (let* ((current (runbook--current-blocks))
         (stored (runbook--stored-block-states)))
    ;; A block the run did not reach reads as TODO, not an earlier state.
    (dolist (block (runbook-run-blocks run))
      (when-let* ((hash (runbook-block-run-hash block)))
        (setf (alist-get hash stored nil nil #'equal)
              (cond ((null (runbook-block-run-exit block)) "TODO")
                    ((runbook--block-passed-p block) "DONE")
                    (t "FAIL")))))
    (let* ((states (mapcar (lambda (block) (runbook--block-state block stored)) current))
           (status (runbook--step-status passed states))
           entries)
      ;; At a review point a passing step waits on the agent, which
      ;; blocks the steps after it like FAIL does.
      (when (and (equal status "DONE") (equal (runbook--step-review (point)) "agent"))
        (setq status "AGNT"))
      (runbook--set-status status)
      ;; Only states of blocks still in the step are written back.  Also
      ;; for one block, so a block added later starts as TODO next to it.
      (cl-loop for block in current for state in states
               when (plist-get block :hash)
               do (push (format "%s=%s" (plist-get block :hash) state) entries))
      (if entries
          (org-entry-put nil "BLOCKS" (string-join (delete-dups (nreverse entries)) " "))
        (org-entry-delete nil "BLOCKS"))
      ;; Diagnostics can span lines, but an Org drawer property cannot.
      (if verdict
          (org-entry-put nil "VERDICT"
                         (string-replace "\r" "\\r" (string-replace "\n" "\\n" verdict)))
        (org-entry-delete nil "VERDICT"))
      status)))

(defun runbook--extract-choices (run)
  "Return what RUN's extraction leaves for the human to choose or type.
A list of plists :kind :block :target :values: `pick' when a block found
several values for a slot, which then are listed under it, and `ask'
when it found none, or several for a sensitive slot."
  (let (choices)
    (dolist (block (runbook-run-blocks run))
      (pcase-dolist (`(,target . ,values) (runbook-block-run-extracted block))
        (let ((failed (member (format "extract: no match for %s" (plist-get target :name))
                              (runbook-block-run-failures block))))
          (cond ((or failed
                     (and (cdr values) (plist-get target :sensitive)))
                 (push (list :kind 'ask :block block :target target :values values) choices))
                ((and (cdr values) (runbook--block-passed-p block))
                 (push (list :kind 'pick :block block :target target :values values) choices))))))
    (nreverse choices)))

(defun runbook--fill-extracted (run step)
  "Fill the slots from what the blocks of RUN extracted.
STEP is the position of the step's heading.  A single value goes into
its slot, also when another target of its block found nothing; otherwise
the slot is emptied, as it waits for a choice or a typed value."
  (setq step (copy-marker step))
  (dolist (block (runbook-run-blocks run))
    (pcase-dolist (`(,target . ,values) (runbook-block-run-extracted block))
      (let ((value (and (null (cdr values)) (car values))))
        (runbook--fill-slot step (plist-get target :name)
                            (and value
                                 (or (plist-get target :sensitive) (not (string-search "\n" value)))
                                 value)
                            (runbook-run-id run))))))

(defun runbook--finish (run exit error-message)
  "Finish RUN whose command ended with EXIT.
ERROR-MESSAGE is set when the runner failed to start."
  (unless (runbook-run-finished run)
    (setf (runbook-run-finished run) (current-time))
    (setq runbook--live-runs (delq run runbook--live-runs))
    ;; A block without an end marker ended with the whole command.
    (when-let* ((current (runbook-run-current run)))
      (if-let* ((capture (runbook-run-capture-function run)))
          (setf (runbook-block-run-output current) (funcall capture 'end 0))
        (push (runbook-run-pending run) (runbook-block-run-chunks current)))
      (setf (runbook-run-pending run) nil
            (runbook-run-current run) nil)
      (runbook--judge-block current (if (eql exit 0) 1 (or exit 1))))
    (let* ((blocks (runbook-run-blocks run))
           (ran (cl-remove-if-not #'runbook-block-run-exit blocks))
           (passed (and ran (not error-message)
                        (= (length ran) (length blocks))
                        (cl-every #'runbook--block-passed-p ran)))
           (file (runbook-run-file run))
           (id (runbook-run-id run))
           (buffer (if (buffer-live-p (runbook-run-buffer run))
                       (runbook-run-buffer run)
                     (find-file-noselect file)))
           (log (runbook-log-file file (runbook-run-log-id run)))
           (log-written (and ran (not (cl-every #'runbook-block-run-sensitive ran))))
           (verdict (runbook--verdict run error-message))
           (last-exit (and (not (runbook--manual-p run))
                           (if ran (runbook-block-run-exit (car (last ran))) exit)))
           (choices (and (not error-message) (runbook--extract-choices run)))
           status)
      (when log-written
        (runbook--write-log run exit))
      (condition-case err
          (runbook--write-step
           buffer id
           (lambda ()
             (setq status (runbook--write-states run passed verdict))
             (if last-exit
                 (org-entry-put nil "EXIT" (number-to-string last-exit))
               (org-entry-delete nil "EXIT"))
             (unless error-message
               (runbook--remove-choice-lists
                (mapcar (lambda (entry) (plist-get (car entry) :name))
                        (mapcan (lambda (block) (copy-sequence (runbook-block-run-extracted block)))
                                ran)))
               ;; Blocks are found by hash: an edited block gets no
               ;; results from a run of its old text.  From the last
               ;; block up, so earlier positions stay valid.
               (let ((hashes (runbook--current-block-hashes))
                     (positions (runbook--entry-commands))
                     targets)
                 (dolist (block blocks)
                   (when-let* ((index (runbook--block-position-index
                                       hashes (runbook-block-run-hash block)
                                       (runbook-block-run-index block))))
                     (push (cons (nth index positions) block) targets)))
                 (pcase-dolist (`(,position . ,block) (sort targets (lambda (a b) (> (car a) (car b)))))
                   (goto-char position)
                   (if (runbook-block-run-exit block)
                       (progn
                         (org-babel-insert-result
                          (runbook--block-results run block log-written log file)
                          '("replace") (org-babel-get-src-block-info 'light))
                         (dolist (choice choices)
                           (when (and (eq (plist-get choice :block) block)
                                      (eq (plist-get choice :kind) 'pick))
                             (runbook--insert-choice-list position
                                                          (plist-get (plist-get choice :target) :name)
                                                          (plist-get choice :values)))))
                     (org-babel-remove-result))))
               (runbook--fill-extracted run (runbook-find-step id)))))
        (user-error
         (display-warning 'runbook (format "Step %s finished, but the runbook was not updated: %s"
                                           id (error-message-string err)))))
      (setf (runbook-run-step-status run) (or status (if passed "DONE" "FAIL"))
            (runbook-run-verdict run) verdict
            (runbook-run-exit run) last-exit)
      (with-current-buffer buffer
        (when runbook-mode
          (runbook--refresh-summaries)
          (runbook--remove-tmp-when-finished)))
      (message "Runbook step %s: %s%s" id (runbook-run-step-status run)
               (if verdict (format " (%s)" verdict) ""))
      (when choices
        (run-at-time 0 nil #'runbook--offer-choices run choices))
      (if passed "DONE" "FAIL"))))

(defun runbook--block-position-index (hashes hash index)
  "Return the 0-based place in HASHES of the block with HASH, or nil.
Of several identical blocks, the one at the 1-based INDEX the run had
is preferred."
  (when hash
    (if (equal (nth (1- index) hashes) hash)
        (1- index)
      (cl-position hash hashes :test #'equal))))

(defun runbook--block-output (run block)
  "Return the output of BLOCK of RUN as results and logs keep it.
That is its plain text with sensitive values masked."
  (runbook-mask-output (runbook--block-text block) (runbook-run-masks run)))

(defun runbook--block-results (run block log-written log file)
  "Return the #+RESULTS text of BLOCK of RUN.
LOG is the run's log next to the runbook FILE; LOG-WRITTEN says if it exists."
  (if (runbook-block-run-sensitive block)
      "output not stored (sensitive block)"
    (runbook-trim-output (runbook--block-output run block)
                         runbook-results-lines
                         (and log-written
                              (file-relative-name log (file-name-directory file))))))

(defun runbook--log-preamble (variables)
  (if variables
      (concat "# variables:\n"
              (replace-regexp-in-string "^" "#   " (string-trim-right (runbook--preamble variables t)))
              "\n")
    ""))

(defun runbook--log-location (directory)
  "Describe the execution DIRECTORY without logging TRAMP user or hop details."
  (if (file-remote-p directory)
      (format "TRAMP (%s) %s:%s" (file-remote-p directory 'method)
              (file-remote-p directory 'host) (file-local-name directory))
    (concat "local " directory)))

(defun runbook--write-log (run exit)
  "Write the output of RUN, whose command ended with EXIT, to the step's log.
The log distinguishes the Emacs host from the execution location.  It
keeps the variables and the output with sensitive values masked, as
in the results.  The previous log is kept under its attempt number."
  (let* ((file (runbook-run-file run))
         (id (runbook-run-log-id run))
         (count (runbook-run-block-count run))
         (manual (runbook--manual-p run))
         (log (runbook-log-file file id)))
    (make-directory (file-name-directory log) t)
    (when (file-exists-p log)
      (let ((previous (or (runbook--log-attempt log) (1- (runbook-run-attempt run)))))
        (rename-file log (runbook-log-file file id previous) t)))
    (let ((coding-system-for-write 'utf-8-unix))
      (with-temp-file log
        (insert (format "# runbook step %s, attempt %d\n" id (runbook-run-attempt run))
                (format "# started %s\n" (format-time-string "%F %T %z" (runbook-run-started run)))
                (format "# Emacs host: %s\n"
                        (runbook-mask-output (system-name) (runbook-run-masks run)))
                (format "# %s location: %s\n" (if manual "configured" "execution")
                        (runbook-mask-output (runbook--log-location (runbook-run-directory run))
                                             (runbook-run-masks run)))
                (if manual
                    "# run by hand (manual runner); output as pasted\n"
                  (format "# exit %s\n" exit)))
        (unless (runbook-run-per-block-bindings run)
          (insert (runbook--log-preamble (runbook-run-variables run))))
        (dolist (block (runbook-run-blocks run))
          (let ((index (runbook-block-run-index block)))
            (insert (format "\n# ==== block %d of %d: " index count))
            (if (null (runbook-block-run-exit block))
                (insert "not run\n")
              (insert (format "%s%s\n"
                              (if manual
                                  (if (runbook--block-passed-p block) "done" "failed")
                                (format "exit %d" (runbook-block-run-exit block)))
                              (cond ((runbook-block-run-failures block)
                                     (concat ", fail: "
                                             (string-join (runbook-block-run-failures block) "; ")))
                                    ((or (runbook-block-run-expect block) (runbook-block-run-extract block))
                                     ", pass")
                                    (t "")))
                      (format "# shell: %s%s\n" (runbook-block-run-shell block)
                              (if-let* ((errexit (runbook-block-run-errexit block)))
                                  (concat ", " errexit)
                                ""))
                      (if (runbook-run-per-block-bindings run)
                          (runbook--log-preamble (runbook-block-run-variables block))
                        "")
                      "# command:\n"
                      (replace-regexp-in-string "^" "#   " (runbook-block-run-command block))
                      "\n# output:\n"
                      (if (runbook-block-run-sensitive block)
                          "[output not stored: sensitive block]\n"
                        (runbook--block-output run block))))))))))

(defun runbook--log-attempt (log)
  "Return the attempt number recorded in the first line of LOG, or nil."
  (with-temp-buffer
    (insert-file-contents log nil 0 200)
    (goto-char (point-min))
    (when (looking-at "# runbook step .*, attempt \\([0-9]+\\)$")
      (string-to-number (match-string 1)))))


;;; Extract choices

(defconst runbook--choice-list-regexp
  "^[ \t]*#\\+attr_runbook:[ \t]+:extract[ \t]+\\([^ \t\n]+\\)[ \t]*$"
  "The line that marks a list of the values :extract found for a variable.")

(defun runbook--remove-choice-lists (names)
  "Remove the lists of found values of the variables NAMES from the entry at point."
  (save-excursion
    (org-back-to-heading t)
    (let ((end (save-excursion (outline-next-heading) (point-marker)))
          (case-fold-search t))
      (while (re-search-forward runbook--choice-list-regexp end t)
        (when (member (match-string 1) names)
          (let ((element (save-excursion (beginning-of-line) (org-element-at-point))))
            (when (eq (org-element-type element) 'plain-list)
              (delete-region (line-beginning-position) (org-element-property :end element)))))))))

(defun runbook--insert-choice-list (position name values)
  "Insert the list of VALUES found for the variable NAME.
It goes after the results of the block at POSITION.  Its items are
checkboxes; ticking one picks it."
  (save-excursion
    (goto-char position)
    (goto-char (or (and (org-babel-where-is-src-block-result)
                        (save-excursion (goto-char (org-babel-where-is-src-block-result))
                                        (org-babel-result-end)))
                   (org-element-end (org-element-at-point))))
    (unless (bolp) (insert "\n"))
    (insert (format "#+attr_runbook: :extract %s\n" name)
            (mapconcat (lambda (value) (concat "- [ ] " value "\n")) values ""))))

(defun runbook--choice-at-point ()
  "Return (NAME VALUE TICKED) when point is on an item of a list of found values.
NAME is the variable, VALUE the item's value, TICKED non-nil when it is
the one picked."
  (when-let* ((item (org-element-lineage (org-element-at-point) '(item) t))
              (list (org-element-lineage item '(plain-list)))
              (attributes (org-element-property :attr_runbook list))
              (name (cl-some (lambda (attribute)
                               (and (string-match "\\`[ \t]*:extract[ \t]+\\([^ \t]+\\)[ \t]*\\'" attribute)
                                    (match-string 1 attribute)))
                             attributes)))
    (save-excursion
      (goto-char (org-element-begin item))
      (when (looking-at "[ \t]*[-+*][ \t]+\\[\\([ X-]\\)\\][ \t]+\\(.*\\)$")
        (list name (match-string-no-properties 2) (equal (match-string 1) "X"))))))

(defun runbook--tick-choice (name value)
  "In the list of values found for NAME in the entry at point, tick VALUE only.
A nil VALUE unticks them all.  Return non-nil if the list has VALUE."
  (save-excursion
    (org-back-to-heading t)
    (let ((end (save-excursion (outline-next-heading) (point)))
          (case-fold-search t)
          found)
      (while (re-search-forward runbook--choice-list-regexp end t)
        (when (equal (match-string 1) name)
          (let ((list-end (org-element-property
                           :end (save-excursion (beginning-of-line) (org-element-at-point)))))
            (forward-line 1)
            (while (re-search-forward "^[ \t]*[-+*][ \t]+\\[\\([ X-]\\)\\][ \t]+\\(.*\\)$" list-end t)
              (let ((this (equal (match-string-no-properties 2) value)))
                (setq found (or found this))
                (replace-match (if this "X" " ") t t nil 1))))))
      found)))

(defun runbook--pick-choice (buffer id name value)
  "Pick VALUE for the variable NAME in the list under step ID of BUFFER.
It is ticked, the others unticked, and VALUE fills the slot; a nil
VALUE unticks all and empties the slot."
  (runbook--write-step
   buffer id
   (lambda ()
     (unless (or (runbook--tick-choice name value) (null value))
       (user-error "%s is not among the values found for %s" value name))
     (runbook--fill-slot (point) name value id)))
  (with-current-buffer buffer
    (runbook--refresh-summaries)))

(defun runbook--offer-choices (run choices)
  "Ask the human about the CHOICES the extraction of RUN left open.
For several values found, pick one of them; for none, type one.  A
value typed fills the slot and counts the block as passed; cancelling
leaves things as the run wrote them."
  (let ((buffer (runbook-run-buffer run))
        (id (runbook-run-id run)))
    (dolist (choice choices)
      (when (buffer-live-p buffer)
        (let* ((target (plist-get choice :target))
               (name (plist-get target :name))
               (sensitive (plist-get target :sensitive))
               (values (plist-get choice :values))
               (value (condition-case nil
                          (cond (values
                                 (completing-read (format "Step %s found several values for %s; pick one: "
                                                          id name)
                                                  values nil t))
                                (sensitive
                                 (read-passwd (format "Step %s found no %s; type it (empty: leave the step failed): "
                                                      id name)))
                                (t
                                 (read-string (format "Step %s found no %s; type it (empty: leave the step failed): "
                                                      id name))))
                        (quit nil))))
          (when (and value (not (string-empty-p value)))
            (if (eq (plist-get choice :kind) 'pick)
                (runbook--pick-choice buffer id name value)
              (runbook--extract-typed run (plist-get choice :block) target value))
            (when sensitive
              (clear-string value))))))))

(defun runbook--extract-typed (run block target value)
  "VALUE was typed for TARGET, which BLOCK of RUN failed to extract.
It fills the slot; once nothing else failed, the block counts as passed
and the step's status and verdict are written again."
  (let ((name (plist-get target :name)))
    (setf (runbook-block-run-failures block)
          (cl-remove-if (lambda (failure)
                          (member failure (list (format "extract: no match for %s" name)
                                                (format "extract: several matches for %s" name))))
                        (runbook-block-run-failures block)))
    (runbook--write-step
     (runbook-run-buffer run) (runbook-run-id run)
     (lambda ()
       (runbook--fill-slot (point) name value (runbook-run-id run))
       (goto-char (runbook-find-step (runbook-run-id run)))
       (let ((ran (cl-remove-if-not #'runbook-block-run-exit (runbook-run-blocks run))))
         (setf (runbook-run-verdict run) (runbook--verdict run nil)
               (runbook-run-step-status run)
               (runbook--write-states run (cl-every #'runbook--block-passed-p ran)
                                      (runbook-run-verdict run))))))
    (with-current-buffer (runbook-run-buffer run)
      (runbook--refresh-summaries)
      (runbook--remove-tmp-when-finished))
    (message "Runbook step %s: %s" (runbook-run-id run) (runbook-run-step-status run))))


;;; Manual runs

(defconst runbook-result-buffer-name "*runbook result*"
  "The buffer that takes the output of a step run by hand.")

(defvar-local runbook-result--run nil
  "The manual run whose output this buffer takes.")

(defvar-keymap runbook-result-mode-map
  "C-c C-c" #'runbook-result-done
  "C-c C-k" #'runbook-result-failed)

(define-derived-mode runbook-result-mode text-mode "Runbook-Result"
  "Takes the output of a step run by hand, pasted in.
\\<runbook-result-mode-map>
\\[runbook-result-done] finishes the step as done, judging :expect and
:extract on the text; \\[runbook-result-failed] finishes it as failed."
  (setq-local header-line-format
              "Paste the output (optional)   C-c C-c: done   C-c C-k: failed")
  (add-hook 'kill-buffer-hook #'runbook--result-killed nil t))

(defun runbook-manual-commands (run)
  "Return what the human runs for RUN.
Those are its variables' assignments, then its commands."
  (let ((separate (runbook-run-per-block-bindings run)))
    (concat (unless separate (runbook--preamble (runbook-run-variables run)))
            (mapconcat (lambda (block)
                         (concat (when separate (runbook--preamble (runbook-block-run-variables block)))
                                 (string-trim-right (runbook-block-run-command block)) "\n"))
                       (runbook-run-blocks run) ""))))

(defun runbook-manual-run (run)
  "Start RUN by hand: copy its commands, and open a buffer for their output.
The commands, after the assignments of their variables with the real
values, go to the kill ring.  `runbook-result-buffer-name' takes the
place of the preview."
  (kill-new (runbook-manual-commands run))
  (let ((buffer (get-buffer-create runbook-result-buffer-name)))
    (with-current-buffer buffer
      (let ((inhibit-read-only t))
        (erase-buffer))
      (runbook-result-mode)
      (setq runbook-result--run run))
    (if-let* ((window (get-buffer-window runbook-buffer-name 'visible)))
        (set-window-buffer window buffer)
      (display-buffer buffer runbook-display-action))
    (setf (runbook-run-terminal run) buffer)
    (message "Step %s: the commands are in the kill ring; run them, paste their output, then C-c C-c (done) or C-c C-k (failed)"
             (runbook-run-id run))
    buffer))

(defun runbook-manual-finish (run text done)
  "Finish the manual RUN with TEXT, the pasted output.
DONE is non-nil when the human finished it as done: then every block
passes unless its :expect or :extract fails on TEXT.  Otherwise every
block failed."
  (let ((last-block (car (last (runbook-run-blocks run)))))
    ;; The pasted output belongs to the run as a whole: it is kept once,
    ;; with the last block, and every block is judged against it.
    (setf (runbook-block-run-chunks last-block) (list (encode-coding-string text 'utf-8)))
    (dolist (block (runbook-run-blocks run))
      (if done
          (runbook--judge-block block 0 text)
        (setf (runbook-block-run-exit block) 1
              (runbook-block-run-failures block) (list "marked failed by hand")))))
  (runbook--finish run nil nil))

(defun runbook--result-finish (done)
  "Finish the manual run of the current result buffer.
DONE is as for `runbook-manual-finish'."
  (let ((run runbook-result--run)
        (text (buffer-substring-no-properties (point-min) (point-max))))
    (unless (and run (not (runbook-run-finished run)))
      (user-error "No step waits for this output"))
    (when (and done (string-blank-p text)
               (cl-some (lambda (block) (or (runbook-block-run-expect block) (runbook-block-run-extract block)))
                        (runbook-run-blocks run)))
      (user-error "Paste the output first: the step's :expect or :extract judges it"))
    (runbook-manual-finish run (if (string-blank-p text) "" text) done)
    (let ((source (runbook-run-buffer run))
          (window (get-buffer-window (current-buffer) t)))
      (if window (quit-window t window) (kill-buffer (current-buffer)))
      (when-let* ((window (and (buffer-live-p source) (get-buffer-window source 'visible))))
        (runbook--select-window window)))))

(defun runbook-result-done ()
  "Finish the step run by hand as done.
Its :expect and :extract judge the pasted output."
  (interactive)
  (runbook--result-finish t))

(defun runbook-result-failed ()
  "Finish the step run by hand as failed."
  (interactive)
  (runbook--result-finish nil))

(defun runbook--result-killed ()
  "A result buffer killed before its run finished fails the run."
  (when-let* ((run runbook-result--run))
    (unless (runbook-run-finished run)
      (runbook-manual-finish run "" nil))))


;;; Input steps and checklists

(defun runbook--run-input (buffer resolution)
  "Ask for the value of the input step that RESOLUTION describes in BUFFER.
The value fills the slot and the step is DONE; cancelling, or an empty
value, leaves everything as it was."
  (let* ((id (plist-get resolution :id))
         (input (plist-get resolution :input))
         (name (plist-get input :name))
         (prompt (format "%s (%s): " name (plist-get resolution :title)))
         (value (if (plist-get input :sensitive) (read-passwd prompt) (read-string prompt))))
    (if (string-empty-p value)
        (message "No value given; step %s is unchanged" id)
      (runbook--write-step
       buffer id
       (lambda ()
         (runbook--fill-slot (point) name value id)
         (goto-char (runbook-find-step id))
         (runbook--set-status "DONE")
         (dolist (property '("SET_BY" "SET_AT"))
           (org-entry-delete nil property))))
      (when (plist-get input :sensitive)
        (clear-string value))
      (with-current-buffer buffer
        (runbook--refresh-summaries)
        (runbook--remove-tmp-when-finished))
      (message "Runbook step %s: DONE (%s filled)" id name))))

(defun runbook--checklist-status ()
  "Return the status the checkboxes of the entry at point give it.
Return nil when it has none.  DONE when all are ticked, NEXT when some
are, TODO otherwise."
  (save-excursion
    (org-back-to-heading t)
    (let ((end (save-excursion (outline-next-heading) (point)))
          (ticked 0) (total 0))
      (while (re-search-forward "^[ \t]*\\(?:[-+*]\\|[0-9]+[.)]\\)[ \t]+\\[\\([ X-]\\)\\]" end t)
        (cl-incf total)
        (when (equal (match-string 1) "X")
          (cl-incf ticked)))
      (cond ((zerop total) nil)
            ((= ticked total) "DONE")
            ((> ticked 0) "NEXT")
            (t "TODO")))))

(defun runbook--toggle-checklist-item (buffer id)
  "Toggle the checkbox at point in the checklist step ID of BUFFER.
The step becomes DONE once every checkbox is ticked."
  (org-toggle-checkbox)
  (runbook--write-step
   buffer id
   (lambda ()
     (when-let* ((status (runbook--checklist-status)))
       (unless (equal status (org-get-todo-state))
         (runbook--set-status status)))))
  (runbook--refresh-summaries)
  (runbook--remove-tmp-when-finished))


;;; sl_tmp

(defun runbook--remove-tmp-when-finished ()
  "Remove the directory of sl_tmp once every step is done or skipped."
  (when-let* ((steps (runbook-steps))
              ((cl-every (lambda (step) (member (plist-get step :status) runbook--finished-statuses))
                         steps))
              (directory (and buffer-file-name (runbook--tmp-directory (runbook--file-key))))
              ((file-directory-p directory)))
    (delete-directory directory t)))

(defun runbook-clean-tmp ()
  "Remove the directory of sl_tmp of the current runbook, with all it holds."
  (interactive)
  (let ((directory (and buffer-file-name (runbook--tmp-directory (runbook--file-key)))))
    (if (and directory (file-directory-p directory))
        (progn (delete-directory directory t)
               (message "Removed %s" directory))
      (message "No sl_tmp directory for this runbook"))))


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
A status set by hand comes first.  Exit and verdict describe the last
run; the block count describes the current commands."
  (let* ((exit (org-entry-get nil "EXIT"))
         (verdict (org-entry-get nil "VERDICT"))
         (attempts (runbook--attempts))
         (hand (runbook-step-hand-note))
         (blocks (and (or exit verdict (org-entry-get nil "BLOCKS")
                          (member (org-get-todo-state) '("DONE" "FAIL" "AGNT")))
                      (runbook-step-block-states)))
         (unknown (cl-count "UNKNOWN" blocks :test #'equal))
         (progress (and (or (cdr blocks) (> unknown 0) (member "TODO" blocks))
                        (format "blocks %d/%d done%s"
                                (cl-count "DONE" blocks :test #'equal)
                                (length blocks)
                                (if (> unknown 0) (format ", %d unverified" unknown) "")))))
    (when (or exit verdict hand progress)
      (string-join (delq nil (list hand
                                   (and exit (concat "exit " exit))
                                   (and verdict (concat "expect " verdict))
                                   progress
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
    (when (memq (org-element-type element) '(src-block babel-call))
      (let ((position (org-element-post-affiliated element)))
        (save-excursion
          (goto-char heading-pos)
          (when-let* ((index (cl-position position (runbook--entry-commands))))
            (1+ index)))))))

(defun runbook-preview (&optional out-of-order)
  "Preview a run of the step at point; RET in the preview runs it.
On a src block only that block runs; elsewhere in the step all its
blocks run in order.  Earlier steps not yet done or skipped block the
run; with a prefix argument, OUT-OF-ORDER, it runs ahead of them.
An input step asks for its value at once; the preview only shows why
it cannot."
  (interactive "P")
  (runbook--refuse-while-running)
  (let* ((pos (or (runbook--step-heading-at-point)
                  (user-error "Not in a runbook step (a heading with %s)"
                              (string-join runbook--statuses "/"))))
         (resolution (runbook-resolve-step-at pos (runbook--block-index-at-point pos)
                                              (and out-of-order t))))
    (pcase (plist-get resolution :kind)
      ('checklist
       (user-error "Step %s is done by ticking its checkboxes" (plist-get resolution :id)))
      ((and 'input (guard (null (plist-get resolution :problems))))
       (runbook--run-input (current-buffer) resolution))
      (_ (runbook--show-preview (current-buffer) resolution)))))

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
            (concat (cond ((plist-get resolution :problems) "This cannot run.  ")
                          ((equal (plist-get resolution :runner) "manual") "RET: copy the commands   ")
                          (t "RET: run   "))
                    "e: jump to source   TAB: details   q: cancel"))
      ;; Not where an earlier run's terminal was, maybe on another host.
      (setq default-directory (buffer-local-value 'default-directory source))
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
     (if-let* ((block (ignore-errors (runbook--named-source name)))
               (pos (org-element-post-affiliated block)))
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
The defaults are errexit on and not sensitive.  A block changed since
the step last ran says so too."
  (let ((flags (delq nil (list (and (null (plist-get block :errexit)) "errexit off")
                               (and (plist-get block :sensitive) "sensitive")
                               (and (plist-get block :changed) "changed since last run")))))
    (and flags (string-join flags " · "))))

(defun runbook-describe-variable (variable)
  "Return VARIABLE as the preview shows it: its value and where it comes from.
Such as dev = /dev/hidraw3 ← :VAR-dev: on \"Keys\", set by find-key; a
sensitive value shows as `runbook-mask'."
  (format "%s = %s ← %s"
          (plist-get variable :name)
          (if (plist-get variable :sensitive) runbook-mask (plist-get variable :value))
          (plist-get variable :source)))

(defun runbook--describe-where (where)
  "Return the line saying where a step runs, from WHERE."
  (concat "on "
          (if (plist-get where :remote)
              (plist-get where :directory)
            (format "%s:%s" (plist-get where :host) (plist-get where :directory)))
          (if (plist-get where :given) (concat " ← " (plist-get where :source)) "")))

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
    (when (equal (plist-get resolution :review) "agent")
      (insert "review point: once it passes it is AGNT until the agent reviews it\n"))
    (insert (runbook--describe-where where) "\n")
    (unless (plist-get resolution :per-block-bindings)
      (dolist (variable (plist-get resolution :variables))
        (unless (plist-get variable :problem)
          (insert (runbook-describe-variable variable) "\n"))))
    (when-let* ((input (plist-get resolution :input)))
      (insert (format "asks for %s%s → %s\n" (plist-get input :name)
                      (if (plist-get input :sensitive) " (sensitive)" "")
                      (plist-get input :slot))))
    (when (plist-get resolution :out-of-order)
      (insert (propertize (format "⚠ OUT OF ORDER: runs before unfinished %s"
                                  (string-join (plist-get resolution :blocked-by) ", "))
                          'face '(warning bold))
              "\n"))
    (dolist (problem (plist-get resolution :problems))
      (insert (propertize (concat "✗ " problem) 'face 'error) "\n"))
    (runbook--insert-details
     (list (cons "directory" (plist-get where :source))
           (cons "runner" (if (equal (plist-get resolution :runner) "manual")
                              (format "manual: RET copies the commands, after their variables, to the kill ring; you run them and paste the output into %s; %s"
                                      runbook-result-buffer-name (runbook--describe-scope resolution))
                            (format "%s, one fresh interactive terminal; %s"
                                    (plist-get resolution :runner)
                                    (runbook--describe-scope resolution))))))
    (dolist (block blocks)
      (let ((start (point))
            (lang (plist-get block :lang)))
        (insert "\n")
        (when (> count 1)
          (insert (propertize (format "block %d" (plist-get block :index)) 'face 'bold) "\n"))
        (when (plist-get resolution :per-block-bindings)
          (dolist (variable (plist-get block :variables))
            (unless (plist-get variable :problem) (insert (runbook-describe-variable variable) "\n"))))
        (when-let* ((library (plist-get block :library)))
          (insert "    calls " (propertize library 'runbook-noweb library 'mouse-face 'highlight
                                           'help-echo "e or RET: jump to this library block") "\n")
          (runbook--insert-details (list (cons "settings" (string-join (plist-get block :setting-sources) "; ")))))
        (let ((command-start (point)))
          (insert (runbook--fontify (and (assoc lang runbook--shells) lang) (or (plist-get block :command) "")) "\n")
          (indent-rigidly command-start (point) 4)
          (add-face-text-property command-start (point) 'org-block t)
          ;; A wrapped command line goes on under its own text.
          (put-text-property command-start (point) 'wrap-prefix "      "))
        (when-let* ((flags (runbook--block-flags block)))
          (insert (propertize (concat "    ⚠ " flags) 'face 'warning) "\n"))
        (dolist (target (plist-get block :extract))
          (insert (format "    → %s into %s\n" (plist-get target :name) (plist-get target :slot))))
        (runbook--insert-details
         (delq nil
               (list (cons "expect" (if-let* ((expect (plist-get block :expect)))
                                        (runbook-describe-expect expect)
                                      "(none)"))
                     (when-let* ((targets (plist-get block :extract)))
                       (cons "extract" (mapconcat (lambda (target)
                                                    (format "%s %S" (plist-get target :name)
                                                            (plist-get target :regexp)))
                                                  targets "; ")))
                     (cons "latest" (cond ((equal (plist-get block :state) "UNKNOWN") "UNKNOWN (unverified)")
                                          ((plist-get block :hash)
                                           (format "%s (block %s)" (plist-get block :state) (plist-get block :hash)))
                                          (t (plist-get block :state))))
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
        (goto-char (org-element-post-affiliated (runbook--named-source noweb)))
      (goto-char (runbook-find-step id))
      (when-let* ((block (and index (nth (1- index) (runbook--entry-commands)))))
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
  "Handle \\`C-c C-c' in a step.
On a src block or a step heading, preview a run.  On a value that
:extract found, pick it (or drop it when it is picked).  On a checkbox
of a manual step without blocks, toggle it and update the step.  Return
nil elsewhere, so Org handles the key."
  (let ((step (runbook--step-heading-at-point)))
    (cond
     ((memq (org-element-type (org-element-context)) '(inline-babel-call inline-src-block))
      (user-error "Inline Babel is not a runbook step"))
     ((or (memq (org-element-type (org-element-context)) '(src-block babel-call))
          (and (org-at-heading-p) step))
      (runbook-preview current-prefix-arg)
      t)
     ((not step) nil)
     ((runbook--choice-at-point)
      (pcase-let ((`(,name ,value ,ticked) (runbook--choice-at-point)))
        (runbook--pick-choice (current-buffer) (org-entry-get step "ID") name (unless ticked value)))
      t)
     ((and (org-at-item-checkbox-p)
           (eq (plist-get (runbook-resolve-step-at step) :kind) 'checklist))
      (runbook--toggle-checklist-item (current-buffer) (org-entry-get step "ID"))
      t))))

(defun runbook--refresh-loaded-grids ()
  ;; A stale generated view isn't a local user edit.  In particular it must
  ;; not prevent auto-revert from picking up the next atomic edit on disk.
  (let ((modified (buffer-modified-p)))
    (runbook--refresh-grids)
    (restore-buffer-modified-p modified)))

(defun runbook--after-revert ()
  "Show the step summaries again after the file was reloaded.
Folding and point are left as they are."
  (runbook--refresh-loaded-grids)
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
step while its preview shows, runs it in a terminal on the Emacs host,
or on the host its :where names; for a step with the manual runner it
copies the commands instead.  \\`C-c C-c' on an input step asks for
its value; on a checkbox of a manual step without blocks, or of the
list of values :extract found, it ticks it.  At the start of a step
heading the speed keys \\`n' and \\`p' move between unfinished steps.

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
        (setq-local org-babel-no-eval-on-ctrl-c-ctrl-c t)
        (setq-local org-use-speed-commands t)
        (setq-local org-speed-commands
                    (append '(("n" . runbook-next-unfinished)
                              ("p" . runbook-previous-unfinished))
                            org-speed-commands))
        (setq-local auto-revert-remote-files t)
        (unless auto-revert-mode
          (setq runbook--enabled-auto-revert t)
          (auto-revert-mode 1))
        (add-hook 'org-ctrl-c-ctrl-c-hook #'runbook--ctrl-c-ctrl-c -90 t)
        (add-hook 'post-command-hook #'runbook--refresh-grids nil t)
        (add-hook 'before-save-hook #'runbook--refresh-grids nil t)
        (runbook--refresh-loaded-grids)
        (add-hook 'after-revert-hook #'runbook--after-revert nil t)
        (add-hook 'org-after-todo-state-change-hook #'runbook--note-hand-change nil t)
        (runbook-pace))
    (remove-hook 'post-command-hook #'runbook--refresh-grids t)
    (remove-hook 'before-save-hook #'runbook--refresh-grids t)
    (remove-hook 'org-ctrl-c-ctrl-c-hook #'runbook--ctrl-c-ctrl-c t)
    (remove-hook 'after-revert-hook #'runbook--after-revert t)
    (remove-hook 'org-after-todo-state-change-hook #'runbook--note-hand-change t)
    (when runbook--enabled-auto-revert
      (setq runbook--enabled-auto-revert nil)
      (auto-revert-mode -1))
    (remove-overlays (point-min) (point-max) 'runbook-summary t)
    (dolist (var '(org-todo-keyword-faces org-tag-faces org-babel-default-header-args
                   org-babel-no-eval-on-ctrl-c-ctrl-c org-use-speed-commands org-speed-commands auto-revert-remote-files))
      (kill-local-variable var))
    (org-set-regexps-and-options)
    (org-set-font-lock-defaults)
    (font-lock-refresh-defaults)))

(provide 'runbook)
;;; runbook.el ends here
