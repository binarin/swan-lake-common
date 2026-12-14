;;; runbook-cli.el --- The runbook command: state, preview, check and review -*- lexical-binding: t; -*-

;;; Commentary:

;; The `runbook' command, for an agent on any host, run as
;; `emacs --batch -Q -l runbook-cli -f runbook-cli-batch -- ARGS':
;;
;;   runbook status FILE [--json]
;;   runbook preview FILE [ID[@ROW]]
;;   runbook check FILE
;;   runbook review FILE ID[@ROW] --accept | --reject REASON
;;
;; It reads the runbook with the same resolution the preview uses, away
;; from the Emacs host (`runbook-on-emacs-host' is nil): the sensitive
;; values that host keeps and its sl_tmp are reported as kept or
;; generated there, never read, and never as problems.  Where a step
;; without a remote :WHERE: runs is the Emacs host's business too, so
;; its directory is not resolved here.  Logs (FILE.d/) sit next to the
;; runbook and are read as they are.  `review' is the only write: it
;; settles a review point waiting on the agent (AGNT) and replaces the
;; file through a temporary file and a rename, so an Emacs visiting it
;; reverts to the whole new text.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'org)
(require 'rx)
(require 'runbook)
(require 'runbook-matrix)

(define-error 'runbook-cli-usage "Usage")
(define-error 'runbook-cli-check-failed "Check failed")

(defconst runbook-cli-usage "\
usage: runbook status FILE [--json]
       runbook preview FILE [ID[@ROW]]
       runbook check FILE
       runbook review FILE ID[@ROW] --accept | --reject REASON

status   each step's keyword, attempts, exit, verdict and blockers, and the
         steps next (unfinished, unblocked, not FAIL or AGNT);
         --json adds results, logs, variables and problems
preview  what running the step (default: the first one next) would do, as JSON
check    read-only authoring diagnostics (warnings do not fail the check)
review   settle a review point (:REVIEW: agent) waiting on the agent (AGNT):
         --accept makes it DONE, --reject REASON makes it FAIL and adds
         REASON under it

A matrix cell is ID@ROW, ROW being its row's :ID:.

Exit status: 0 done, 1 refused (nothing written), 2 usage error."
  "The usage text of the runbook command.")

(defconst runbook-cli-result-tail-lines 10
  "How many lines of a step's latest results `status --json' reports.")

(defconst runbook-cli--default-where-source
  "default: on the Emacs host, the runbook's directory, or the home directory when it visits the runbook over TRAMP"
  "Where a step that names no place runs, as seen away from the Emacs host.")


;;; Reading a runbook

(defun runbook-cli--visit (file)
  "Return a new buffer visiting the runbook FILE, in Org with its keywords.
No mode hooks or file-local variables run, so `runbook-mode' stays off."
  (let ((file (expand-file-name file)))
    (unless (file-readable-p file)
      (error "No readable runbook %s" file))
    (when (file-directory-p file)
      (error "%s is a directory, not a runbook" file))
    (let ((buffer (generate-new-buffer (file-name-nondirectory file))))
      (with-current-buffer buffer
        (insert-file-contents file t)
        (let ((org-todo-keywords (list (cons 'sequence runbook-todo-keywords))))
          (delay-mode-hooks (org-mode))))
      buffer)))

(defmacro runbook-cli--with-runbook (file &rest body)
  "Run BODY in a buffer visiting the runbook FILE, then kill the buffer."
  (declare (indent 1) (debug t))
  (let ((buffer (make-symbol "buffer")))
    `(let ((,buffer (runbook-cli--visit ,file)))
       (unwind-protect
           (with-current-buffer ,buffer ,@body)
         (kill-buffer ,buffer)))))


;;; Entry point

(defun runbook-cli-batch ()
  "Run the runbook command on `command-line-args-left', then exit Emacs."
  (let ((args command-line-args-left))
    (setq command-line-args-left nil)
    (when (equal (car args) "--")
      (setq args (cdr args)))
    (kill-emacs
     (condition-case err
         (progn (princ (runbook-cli-run args)) 0)
       (runbook-cli-check-failed
        (princ (cadr err))
        1)
       (runbook-cli-usage
        (message "runbook: %s\n%s" (cadr err) runbook-cli-usage)
        2)
       (error
        (message "runbook: %s" (error-message-string err))
        1)))))

(defun runbook-cli-run (args)
  "Run the runbook command on ARGS, a list of strings; return its output.
Signal `runbook-cli-usage' for a malformed command line, and an error
when the command is refused.  A failed check signals
`runbook-cli-check-failed' with its sanitized report."
  (let ((runbook-on-emacs-host nil))
    (pcase args
      ((or '("--help") '("-h") '("help")) (concat runbook-cli-usage "\n"))
      (`("status" ,file) (runbook-cli--with-runbook file (runbook-cli-status-text)))
      ((or `("status" ,file "--json") `("status" "--json" ,file))
       (runbook-cli--with-runbook file (runbook-cli--json (runbook-cli-status))))
      (`("preview" ,file . ,(and rest (guard (<= (length rest) 1))))
       (runbook-cli--with-runbook file (runbook-cli--json (runbook-cli-preview (car rest)))))
      (`("check" ,file) (runbook-cli-check file))
      (`("review" ,file ,target "--accept") (runbook-cli-review file target 'accept))
      (`("review" ,file ,target "--reject" ,reason) (runbook-cli-review file target 'reject reason))
      (`("review" . ,_) (signal 'runbook-cli-usage '("review takes FILE ID[@ROW] and --accept or --reject REASON")))
      (`(,(and command (or "status" "preview" "check")) . ,_)
       (signal 'runbook-cli-usage (list (format "wrong arguments for %s" command))))
      ('() (signal 'runbook-cli-usage '("no command")))
      (`(,command . ,_) (signal 'runbook-cli-usage (list (format "unknown command %s" command)))))))

(defun runbook-cli--json (object)
  "Return OBJECT as one line of JSON text."
  (concat (decode-coding-string (json-serialize object) 'utf-8) "\n"))


;;; Naming steps

(defun runbook-cli--find-target (target)
  "Return the heading position of the step TARGET names, ID or ID@ROW.
ROW, when given, must be the matrix row the step is in."
  (let* ((parts (if (string-match "\\`\\(.*\\)@\\([^@]*\\)\\'" target)
                    (list (match-string 1 target) (match-string 2 target))
                  (list target nil)))
         (id (car parts))
         (row (cadr parts))
         (pos (runbook-find-step id))
         (step-row (plist-get (runbook--step-row (runbook--layout) pos) :id)))
    (when (and row (not (equal row step-row)))
      (error "Step %s is %s, not in row %s" id
             (if step-row (format "in row %s" step-row) "not in a matrix row")
             row))
    pos))

(defun runbook-cli--target (step)
  "Return how the runbook command names STEP, a plist of `runbook--layout'.
That is its id, with @ROW for a cell of a matrix row."
  (let ((id (or (plist-get step :id) (plist-get step :title))))
    (if-let* ((row (plist-get step :row-id)))
        (concat id "@" row)
      id)))


;;; JSON values

(defun runbook-cli--or-null (value)
  "Return VALUE, or the JSON null when it is nil."
  (or value :null))

(defun runbook-cli--bool (value)
  "Return VALUE as a JSON boolean."
  (if value t :false))

(defun runbook-cli--strings (list)
  "Return LIST, of strings, as a JSON array."
  (vconcat list))

(defun runbook-cli--number (text)
  "Return TEXT as a number when it is an integer, else TEXT or null."
  (cond ((null text) :null)
        ((string-match-p "\\`-?[0-9]+\\'" text) (string-to-number text))
        (t text)))

(defun runbook-cli--variable-json (variable)
  "Return VARIABLE, a variable plist of a resolution, as a JSON object.
A sensitive value is masked; one only the Emacs host has is not
resolvable here."
  (let* ((sensitive (plist-get variable :sensitive))
         (host-only (plist-get variable :host-only))
         (value (plist-get variable :value)))
    `((name . ,(plist-get variable :name))
      (value . ,(cond (sensitive (if (or value (plist-get variable :stored)) runbook-mask :null))
                      (t (runbook-cli--or-null value))))
      (sensitive . ,(runbook-cli--bool sensitive))
      (masked . ,(runbook-cli--bool (and sensitive (or value (plist-get variable :stored)))))
      (resolvable_here . ,(runbook-cli--bool (not host-only)))
      ,@(when (equal (plist-get variable :name) "sl_tmp")
          '((generated . "emacs-host")))
      (source . ,(runbook-cli--or-null (plist-get variable :source)))
      (set_by . ,(runbook-cli--or-null (plist-get variable :set-by)))
      (problem . ,(runbook-cli--or-null (plist-get variable :problem))))))

(defun runbook-cli--where-json (where)
  "Return WHERE, a where plist of a resolution, as a JSON object.
A remote place is the same from every host.  The Emacs host's own
directories are resolved only there: a local :WHERE: is reported as
written, and the default as a rule."
  (if (plist-get where :remote)
      `((host . ,(plist-get where :host))
        (directory . ,(plist-get where :directory))
        (remote . t)
        (given . t)
        (written . ,(runbook-cli--or-null (plist-get where :value)))
        (source . ,(plist-get where :source))
        (resolvable_here . t))
    `((host . "emacs-host")
      (directory . :null)
      (remote . :false)
      (given . ,(runbook-cli--bool (plist-get where :given)))
      (written . ,(runbook-cli--or-null (plist-get where :value)))
      (source . ,(if (plist-get where :given)
                     (plist-get where :source)
                   runbook-cli--default-where-source))
      (resolvable_here . :false))))

(defun runbook-cli--block-flags (block)
  "Return what BLOCK of a resolution does differently from the defaults."
  (delq nil (list (and (null (plist-get block :errexit)) "errexit off")
                  (and (plist-get block :sensitive) "sensitive")
                  (and (plist-get block :changed) "changed since last run"))))

(defun runbook-cli--block-json (block)
  "Return BLOCK, a block plist of a resolution, as a JSON object."
  `((index . ,(plist-get block :index))
    (lang . ,(runbook-cli--or-null (plist-get block :lang)))
    (shell . ,(runbook-cli--or-null (plist-get block :shell)))
    (command . ,(or (plist-get block :command) ""))
    (noweb . ,(runbook-cli--strings (plist-get block :noweb)))
    (library . ,(runbook-cli--or-null (plist-get block :library)))
    (setting_sources . ,(runbook-cli--strings (plist-get block :setting-sources)))
    (expect . ,(if-let* ((expect (plist-get block :expect)))
                   (runbook-describe-expect expect)
                 :null))
    (extract . ,(vconcat (mapcar (lambda (target)
                                   `((name . ,(plist-get target :name))
                                     (regexp . ,(plist-get target :regexp))
                                     (sensitive . ,(runbook-cli--bool (plist-get target :sensitive)))
                                     (slot . ,(plist-get target :slot))))
                                 (plist-get block :extract))))
    (sensitive . ,(runbook-cli--bool (plist-get block :sensitive)))
    (errexit . ,(runbook-cli--or-null (plist-get block :errexit)))
    (runner . ,(runbook-cli--or-null (plist-get block :runner)))
    (where . ,(runbook-cli--where-json (plist-get block :where)))
    (variables . ,(vconcat (mapcar #'runbook-cli--variable-json (plist-get block :variables))))
    (hash . ,(runbook-cli--or-null (plist-get block :hash)))
    (state . ,(runbook-cli--or-null (plist-get block :state)))
    (changed . ,(runbook-cli--bool (plist-get block :changed)))
    (flags . ,(runbook-cli--strings (runbook-cli--block-flags block)))))

(defun runbook-cli--resolution-json (resolution)
  "Return RESOLUTION of `runbook-resolve-step-at' as a JSON object."
  (let ((input (plist-get resolution :input))
        (scope (plist-get resolution :scope)))
    `((id . ,(runbook-cli--or-null (plist-get resolution :id)))
      (row . ,(runbook-cli--or-null (plist-get resolution :row)))
      (title . ,(plist-get resolution :title))
      (status . ,(runbook-cli--or-null (plist-get resolution :status)))
      (kind . ,(symbol-name (plist-get resolution :kind)))
      (input . ,(if input
                    `((name . ,(plist-get input :name))
                      (sensitive . ,(runbook-cli--bool (plist-get input :sensitive)))
                      (slot . ,(plist-get input :slot)))
                  :null))
      (attempt . ,(plist-get resolution :attempt))
      (scope . ,(if (integerp scope) scope "all"))
      (block_count . ,(plist-get resolution :block-count))
      (review . ,(runbook-cli--or-null (plist-get resolution :review)))
      (where . ,(runbook-cli--where-json (plist-get resolution :where)))
      (runner . ,(plist-get resolution :runner))
      (by_hand . ,(runbook-cli--or-null (plist-get resolution :by-hand)))
      (variables . ,(vconcat (mapcar #'runbook-cli--variable-json (plist-get resolution :variables))))
      (per_block_bindings . ,(runbook-cli--bool (plist-get resolution :per-block-bindings)))
      (blocks . ,(vconcat (mapcar #'runbook-cli--block-json (plist-get resolution :blocks))))
      (blocked_by . ,(runbook-cli--strings (plist-get resolution :blocked-by)))
      (out_of_order . ,(runbook-cli--bool (plist-get resolution :out-of-order)))
      (problems . ,(runbook-cli--strings (plist-get resolution :problems))))))


;;; Steps

(defun runbook-cli--phase-title (pos)
  "Return the title of the nearest heading above POS that is not a step."
  (org-with-wide-buffer
   (goto-char pos)
   (cl-loop while (org-up-heading-safe)
            unless (runbook-step-status-p (org-get-todo-state))
            return (substring-no-properties (org-get-heading t t t t)))))

(defun runbook-cli--result-tail (pos)
  "Return the last lines of the results of the step at POS, or nil.
They are those of its last block that has results."
  (org-with-wide-buffer
   (goto-char pos)
   (cl-loop for position in (reverse (runbook--entry-commands))
            for text = (progn
                         (goto-char position)
                         (when-let* ((result (org-babel-where-is-src-block-result)))
                           (goto-char result)
                           (let ((element (org-element-at-point)))
                             (or (org-element-property :value element)
                                 (buffer-substring-no-properties
                                  (line-beginning-position 2)
                                  (org-element-end element))))))
            when text
            return (runbook-trim-output
                    (replace-regexp-in-string "^: ?" "" (string-trim-right text))
                    runbook-cli-result-tail-lines))))

(defun runbook-cli--logs (log-id)
  "Return (LATEST . PREVIOUS), the logs of the step LOG-ID that exist.
LATEST is the latest attempt's log or nil, PREVIOUS those of earlier
attempts, oldest first."
  (let* ((latest (runbook-log-file buffer-file-name log-id))
         (directory (file-name-directory latest))
         (previous (and (file-directory-p directory)
                        (directory-files directory t
                                         (concat "\\`" (regexp-quote log-id) "\\.[0-9]+\\.log\\'")))))
    (cons (and (file-exists-p latest) latest)
          (sort previous
                (lambda (a b)
                  (< (string-to-number (car (last (split-string a "\\.") 2)))
                     (string-to-number (car (last (split-string b "\\.") 2)))))))))

(defun runbook-cli--steps (&optional layout)
  "Return each step of the current buffer with what the command reports.
A list of plists: those of `runbook--layout', with :row-id, the matrix
row's ID, and :resolution, what `runbook-resolve-step-at' says.
Use LAYOUT when supplied."
  (let ((layout (or layout (runbook--layout))))
    (mapcar (lambda (step)
              (let ((row (runbook--step-row layout (plist-get step :pos))))
                (append (list :row-id (plist-get row :id)
                              :row-title (plist-get row :title)
                              :resolution (runbook-resolve-step-at (plist-get step :pos)))
                        step)))
            (plist-get layout :steps))))

(defun runbook-cli--finished-p (step)
  "Return non-nil if STEP is done or skipped."
  (member (plist-get step :status) runbook--finished-statuses))

(defun runbook-cli--next (steps)
  "Return those of STEPS that are next: unfinished, unblocked, not FAIL or AGNT.
A FAIL step waits on a fix, an AGNT one on the agent."
  (cl-remove-if (lambda (step)
                  (or (runbook-cli--finished-p step)
                      (member (plist-get step :status) runbook--failed-statuses)
                      (plist-get (plist-get step :resolution) :blocked-by)))
                steps))

(defun runbook-cli--file-problems (layout)
  "Return the problems of the whole runbook: its rows and declarations.
LAYOUT is what `runbook--layout' returns."
  (let (problems)
    (dolist (row (plist-get layout :rows))
      (dolist (problem (runbook--row-problems layout row))
        (push problem problems)))
    (dolist (scope (runbook-cli--declaring-scopes))
      (pcase-dolist (`(,property ,value) (plist-get scope :properties))
        (when-let* ((declaration (runbook--parse-declaration property value scope))
                    (problem (plist-get declaration :problem)))
          (push problem problems))))
    (dolist (step (plist-get layout :steps))
      (unless (plist-get step :id)
        (push (format "step %S has no :ID:" (plist-get step :title)) problems)))
    (delete-dups (nreverse problems))))

(defun runbook-cli--step-problems (step file-problems)
  "Return the problems of STEP's resolution but FILE-PROBLEMS and blockers."
  (cl-remove-if (lambda (problem)
                  (or (member problem file-problems)
                      (string-prefix-p "blocked by step " problem)))
                (plist-get (plist-get step :resolution) :problems)))


;;; status

(defun runbook-cli--declaring-scopes ()
  "Return the file and every heading as scopes, in document order.
Each is a plist as in `runbook--scopes'."
  (org-with-wide-buffer
   (goto-char (point-min))
   (let ((scopes (list (list :pos nil :title nil :key "" :properties (runbook--file-properties)))))
     (while (re-search-forward org-outline-regexp-bol nil t)
       (push (list :pos (line-beginning-position)
                   :title (substring-no-properties (org-get-heading t t t t))
                   :properties (runbook--drawer-properties))
             scopes)
       (end-of-line))
     (nreverse scopes))))

(defun runbook-cli--declaration-json (declaration)
  "Return DECLARATION, a variable declaration, as a JSON object."
  (let* ((value (plist-get declaration :value))
         (empty (string-empty-p value))
         (sensitive (plist-get declaration :sensitive)))
    `((name . ,(plist-get declaration :name))
      (value . ,(cond (empty :null) (sensitive runbook-mask) (t value)))
      (sensitive . ,(runbook-cli--bool sensitive))
      (masked . ,(runbook-cli--bool (and sensitive (not empty))))
      (resolvable_here . ,(runbook-cli--bool (not (and sensitive (equal value runbook-mask)))))
      (empty . ,(runbook-cli--bool empty))
      (source . ,(runbook--describe-slot declaration))
      (set_by . ,(runbook-cli--or-null (runbook--slot-set-by declaration))))))

(defun runbook-cli--variables ()
  "Return every variable declared in the runbook, as JSON objects."
  (cl-loop for scope in (runbook-cli--declaring-scopes)
           append (cl-loop for (property value) in (plist-get scope :properties)
                           for declaration = (runbook--parse-declaration property value scope)
                           when (and declaration (not (plist-get declaration :problem)))
                           collect (runbook-cli--declaration-json declaration))))

(defun runbook-cli--step-json (step file-problems)
  "Return STEP, as `runbook-cli--steps' gives it, as a JSON object.
FILE-PROBLEMS are left out of its own problems."
  (let* ((resolution (plist-get step :resolution))
         (pos (plist-get step :pos))
         (logs (runbook-cli--logs (runbook-cli--target step))))
    `((id . ,(runbook-cli--or-null (plist-get step :id)))
      (target . ,(runbook-cli--target step))
      (title . ,(plist-get step :title))
      (phase . ,(runbook-cli--or-null (if-let* ((matrix (plist-get step :phase)))
                                            (runbook-cli--heading-title matrix)
                                          (runbook-cli--phase-title pos))))
      (row . ,(runbook-cli--or-null (plist-get step :row-id)))
      (status . ,(plist-get step :status))
      (kind . ,(symbol-name (plist-get resolution :kind)))
      (attempts . ,(plist-get step :attempts))
      (exit . ,(runbook-cli--number (org-entry-get pos "EXIT")))
      (verdict . ,(runbook-cli--or-null (org-entry-get pos "VERDICT")))
      (by_hand . ,(runbook-cli--or-null (plist-get resolution :by-hand)))
      (review . ,(runbook-cli--or-null (plist-get resolution :review)))
      (reviewed_by . ,(runbook-cli--or-null (org-entry-get pos "REVIEWED_BY")))
      (sensitive . ,(runbook-cli--bool (cl-some (lambda (block) (plist-get block :sensitive))
                                                (plist-get resolution :blocks))))
      (where . ,(runbook-cli--where-json (plist-get resolution :where)))
      (blocked_by . ,(runbook-cli--strings (plist-get resolution :blocked-by)))
      (problems . ,(runbook-cli--strings (runbook-cli--step-problems step file-problems)))
      (result_tail . ,(runbook-cli--or-null (runbook-cli--result-tail pos)))
      (log . ,(runbook-cli--or-null (car logs)))
      (logs_previous . ,(runbook-cli--strings (cdr logs))))))

(defun runbook-cli--row-vars (row-pos)
  "Return the variables the matrix row at ROW-POS declares, as a JSON object."
  (cl-loop for (property value) in (org-with-wide-buffer
                                    (goto-char row-pos)
                                    (runbook--drawer-properties))
           for declaration = (runbook--parse-declaration property value (list :pos row-pos))
           when (and declaration (not (plist-get declaration :problem)))
           collect (cons (intern (plist-get declaration :name))
                         (let ((value (plist-get declaration :value)))
                           (cond ((string-empty-p value) :null)
                                 ((plist-get declaration :sensitive) runbook-mask)
                                 (t value))))))

(defun runbook-cli--entries (steps)
  "Group STEPS into entries: single steps, and matrix phases with their rows.
Each entry is (step STEP) or (matrix PHASE-POS ROWS), ROWS being
\(ROW . CELLS) in order, ROW a row plist of `runbook--layout'."
  (let ((layout (runbook--layout))
        entries seen)
    (dolist (step steps)
      (let ((phase (plist-get step :phase)))
        (cond ((null phase) (push (list 'step step) entries))
              ((memq phase seen))
              (t
               (push phase seen)
               (push (list 'matrix phase
                           (mapcar (lambda (row)
                                     (cons row (cl-remove-if-not
                                                (lambda (cell) (equal (plist-get cell :row) (plist-get row :pos)))
                                                steps)))
                                   (cl-remove-if-not (lambda (row) (equal (plist-get row :phase) phase))
                                                     (plist-get layout :rows))))
                     entries)))))
    (nreverse entries)))

(defun runbook-cli--heading-title (pos)
  "Return the title of the heading at POS."
  (org-with-wide-buffer
   (goto-char pos)
   (substring-no-properties (org-get-heading t t t t))))

(defun runbook-cli--counts (steps)
  "Return how many of STEPS have each keyword, as a JSON object."
  (append (mapcar (lambda (status)
                    (cons (intern status)
                          (cl-count status steps :key (lambda (step) (plist-get step :status)) :test #'equal)))
                  runbook--statuses)
          `((finished . ,(cl-count-if #'runbook-cli--finished-p steps))
            (total . ,(length steps)))))

(defun runbook-cli-status ()
  "Return the state of the runbook in the current buffer as a JSON object."
  (let* ((steps (runbook-cli--steps))
         (file-problems (runbook-cli--file-problems (runbook--layout))))
    `((file . ,buffer-file-name)
      (counts . ,(runbook-cli--counts steps))
      (next . ,(runbook-cli--strings (mapcar #'runbook-cli--target (runbook-cli--next steps))))
      (steps
       . ,(vconcat
           (mapcar
            (lambda (entry)
              (pcase entry
                (`(step ,step) (runbook-cli--step-json step file-problems))
                (`(matrix ,phase ,rows)
                 `((matrix . t)
                   (id . ,(runbook-cli--or-null (org-entry-get phase "ID")))
                   (phase . ,(runbook-cli--heading-title phase))
                   (rows
                    . ,(vconcat
                        (mapcar (pcase-lambda (`(,row . ,cells))
                                  `((row . ,(runbook-cli--or-null (plist-get row :id)))
                                    (title . ,(plist-get row :title))
                                    (vars . ,(runbook-cli--row-vars (plist-get row :pos)))
                                    (steps . ,(vconcat (mapcar (lambda (cell)
                                                                 (runbook-cli--step-json cell file-problems))
                                                               cells)))))
                                rows)))))))
            (runbook-cli--entries steps))))
      (variables . ,(vconcat (runbook-cli--variables)))
      (problems . ,(runbook-cli--strings file-problems)))))

(defun runbook-cli--step-line (step)
  "Return one line describing STEP.
That is its keyword and name, then its attempts, exit, verdict and
blockers."
  (let* ((pos (plist-get step :pos))
         (resolution (plist-get step :resolution))
         (exit (org-entry-get pos "EXIT"))
         (verdict (org-entry-get pos "VERDICT"))
         (blockers (plist-get resolution :blocked-by))
         (details
          (delq nil
                (list (and (> (plist-get step :attempts) 0)
                           (format "attempts %d" (plist-get step :attempts)))
                      (and exit (concat "exit " exit))
                      (and verdict (concat "verdict " verdict))
                      (plist-get resolution :by-hand)
                      (and (plist-get resolution :review)
                           (concat "review " (plist-get resolution :review)))
                      (and blockers
                           (format "blocked by %s%s" (car blockers)
                                   (if (cdr blockers) (format " (+%d more)" (length (cdr blockers))) "")))))))
    (format "  %-4s %s%s" (plist-get step :status) (runbook-cli--target step)
            (if details (concat "  " (string-join details ", ")) ""))))

(defun runbook-cli--grid-lines (rows)
  "Return the status grid of a matrix phase's ROWS, as lines."
  (let* ((columns (let (titles)
                    (pcase-dolist (`(,_ . ,cells) rows)
                      (dolist (cell cells)
                        (cl-pushnew (plist-get cell :title) titles :test #'equal)))
                    (nreverse titles)))
         (labels (mapcar (pcase-lambda (`(,row . ,_)) (or (plist-get row :id) (plist-get row :title))) rows))
         (first-width (apply #'max 3 (mapcar #'string-width labels)))
         (widths (mapcar (lambda (title) (max 4 (string-width title))) columns))
         (pad (lambda (text width) (concat text (make-string (- width (string-width text)) ?\s)))))
    (cons (string-trim-right
           (concat "  " (funcall pad "row" first-width)
                   (mapconcat (lambda (pair) (concat "  " (funcall pad (car pair) (cdr pair))))
                              (cl-mapcar #'cons columns widths) "")))
          (cl-mapcar (lambda (label entry)
                       (string-trim-right
                        (concat "  " (funcall pad label first-width)
                                (mapconcat
                                 (lambda (pair)
                                   (let ((cell (cl-find (car pair) (cdr entry)
                                                        :key (lambda (cell) (plist-get cell :title))
                                                        :test #'equal)))
                                     (concat "  " (funcall pad (if cell (plist-get cell :status) "-") (cdr pair)))))
                                 (cl-mapcar #'cons columns widths) ""))))
                     labels rows))))

(defun runbook-cli-status-text ()
  "Return the state of the runbook in the current buffer as text."
  (let* ((steps (runbook-cli--steps))
         (next (runbook-cli--next steps))
         (file-problems (runbook-cli--file-problems (runbook--layout)))
         (phase 'none)
         lines)
    (push (format "%s: %d/%d done%s" buffer-file-name
                  (cl-count-if #'runbook-cli--finished-p steps) (length steps)
                  (if next
                      (concat ", next: " (mapconcat #'runbook-cli--target next ", "))
                    ""))
          lines)
    (dolist (entry (runbook-cli--entries steps))
      (pcase entry
        (`(step ,step)
         (let ((title (runbook-cli--phase-title (plist-get step :pos))))
           (unless (equal title phase)
             (setq phase title)
             (when title (push title lines))))
         (push (runbook-cli--step-line step) lines))
        (`(matrix ,pos ,rows)
         (setq phase 'none)
         (push (concat (runbook-cli--heading-title pos) " (matrix)") lines)
         (dolist (line (runbook-cli--grid-lines rows))
           (push line lines))
         ;; The cells that need attention, one line each.
         (pcase-dolist (`(,_ . ,cells) rows)
           (dolist (cell cells)
             (when (or (member (plist-get cell :status) '("NEXT" "FAIL" "AGNT"))
                       (plist-get (plist-get cell :resolution) :by-hand))
               (push (runbook-cli--step-line cell) lines)))))))
    (dolist (problem file-problems)
      (push (concat "! " problem) lines))
    (concat (string-join (nreverse lines) "\n") "\n")))


;;; preview

(defun runbook-cli-preview (&optional target)
  "Return what running the step TARGET would do, as a JSON object.
TARGET is ID or ID@ROW; without it, the first step that is next."
  (let ((pos (if target
                 (runbook-cli--find-target target)
               (let ((steps (runbook-cli--steps)))
                 (plist-get (or (car (runbook-cli--next steps))
                                (if (cl-every #'runbook-cli--finished-p steps)
                                    (error "No step is next: every step is done or skipped")
                                  (error "No step is next: the unfinished ones are FAIL, AGNT or blocked; name one")))
                            :pos)))))
    (runbook-cli--resolution-json (runbook-resolve-step-at pos))))


;;; check

(defconst runbook-cli--check-rules
  '((displaced-step error "A step heading appears joined to prose before its ID drawer.")
    (invalid-row error "The matrix row or its cells have invalid IDs, duplicate titles or no steps.")
    (invalid-declaration error "A runbook variable declaration is invalid.")
    (missing-step-id error "The step needs an ID.")
    (duplicate-step-id error "The step ID is not unique.")
    (step-resolution error "Preview refuses the step; inspect its settings, blocks and bindings locally.")
    (placeholder error "Replace the unfinished author marker or placeholder.")
    (unsourced-variable error "Supply the lowercase shell variable before use or declare it in scope.")
    (empty-slot-shell-assignment warning "A shell assignment before a read does not fill an empty runbook slot. Remove the declaration for a shell local, or fill the slot with :extract in an earlier block or :INPUT in an earlier step.")
    (orphan-result warning "No surviving source block or call claims this Org results marker.")
    (long-command warning "The expanded block has more than five nonblank lines.")
    (multiple-commands warning "The expanded block has several top-level commands; consider separate blocks."))
  "Check diagnostics, as (RULE SEVERITY MESSAGE) with no authored text.")

(defconst runbook-cli--check-shell-expansion
  (rx "$" (or (group-n 1 (seq (any "a-zA-Z_") (* (any "a-zA-Z_0-9"))))
              (seq "{" (? "#") (group-n 2 (seq (any "a-zA-Z_") (* (any "a-zA-Z_0-9")))) "}")
              (any "0123456789?@*#$!-")))
  "Shell expansions recognized by the check, with variable names in groups 1 and 2.")

(defun runbook-cli--check-shell-word ()
  "Read a simple shell word at point as (RAW . REFERENCES), or throw `uncertain'.
Only unquoted and double-quoted simple expansions are references."
  (let ((start (point)) double-quoted refs done)
    (while (not done)
      (cond
       ((looking-at (rx "\""))
        (setq double-quoted (not double-quoted))
        (forward-char))
       ((looking-at runbook-cli--check-shell-expansion)
        (when-let* ((name (or (match-string-no-properties 1) (match-string-no-properties 2))))
          (push name refs))
        (goto-char (match-end 0)))
       ((looking-at (rx "\\" (not (any "\n\r"))))
        (goto-char (match-end 0)))
       (double-quoted
        (if (looking-at (rx (+ (not (any "\"\\$`\n\r")))))
            (goto-char (match-end 0))
          (throw 'uncertain nil)))
       ((looking-at (rx "'" (* (not (any "'\n\r"))) "'"))
        (goto-char (match-end 0)))
       ((looking-at (rx (+ (not (any " \t\r\n\"'\\$`#<>;|&(){}")))))
        (goto-char (match-end 0)))
       ((and (> (point) start) (eq (char-after) ?\#)) (forward-char))
       (t (setq done t))))
    (unless (> (point) start) (throw 'uncertain nil))
    (cons (buffer-substring-no-properties start (point)) (nreverse refs))))

(defun runbook-cli--check-assignment (word)
  "Return the variable assigned by a simple assignment WORD, or nil."
  (when (string-match (rx string-start (group (any "a-zA-Z_") (* (any "a-zA-Z_0-9"))) "=") word)
    (match-string 1 word)))

(defconst runbook-cli--check-shell-keywords
  '("if" "then" "elif" "else" "fi" "for" "while" "until" "do" "done" "case" "esac"
    "select" "function" "time" "coproc" "repeat" "foreach" "end" "always" "noglob" "nocorrect")
  "Command heads that can have shell grammar beyond simple commands.")

(defun runbook-cli--check-shell-command-head (words)
  "Return the simple command name after any assignments in WORDS.
Return nil for assignments only; throw `uncertain' for complex heads."
  (let ((head (car (cl-find-if-not (lambda (word) (runbook-cli--check-assignment (car word))) words))))
    (when (and head (or (not (string-match-p (rx string-start (+ (any "a-zA-Z0-9_./:+-")) string-end) head))
                        (member head runbook-cli--check-shell-keywords)))
      (throw 'uncertain nil))
    head))

(defconst runbook-cli--check-assignment-substitution
  (rx (group (any "a-zA-Z_") (* (any "a-zA-Z_0-9")) "="
             (group-n 2 (? "\"")) "$("
             (+ (any "a-zA-Z0-9_./:+-"))
             (* (+ (any " \t"))
                (or (+ (any "a-zA-Z0-9_./:+%=-"))
                    (seq "'" (* (not (any "'\n\r"))) "'")))
             (* (any " \t")) ")" (backref 2))
      (or (any " \t\n;|&") buffer-end))
  "An assignment word whose entire RHS is a simple `$(command args)'.")

(defun runbook-cli--check-simple-shell (command &optional allow-assignment-substitution)
  "Recognize a small subset of shell COMMAND, never executing it.
Return words grouped into commands, and flags for author markers, lists
or pipelines.  Skip unsupported syntax rather than guessing its meaning.
ALLOW-ASSIGNMENT-SUBSTITUTION treats a simple substitution on an
assignment's right hand side as opaque, only for the empty-slot rule."
  (with-temp-buffer
    (insert command)
    (goto-char (point-min))
    (let ((case-fold-search nil) words commands placeholder joined needs-command (sequences 0))
      (catch 'uncertain
        (while (not (eobp))
          (skip-chars-forward " \t")
          (cond
           ((eobp))
           ((looking-at "#")
            (when (looking-at "#[ \t]+←") (setq placeholder t))
            (end-of-line))
           ((looking-at (rx (or "&&" "||" "|" ";" "\n")))
            (let* ((separator (match-string-no-properties 0))
                   (join (member separator '("&&" "||" "|"))))
              (goto-char (match-end 0))
              (cond
               (words
                (push (nreverse words) commands)
                (setq words nil needs-command join joined (or joined join))
                (unless (equal separator "|") (cl-incf sequences)))
               ((or needs-command (not (equal separator "\n"))) (throw 'uncertain nil)))))
           ;; Bare angle holes are only recognized where the trailing `>'
           ;; cannot be a redirect to another shell word.
           ((looking-at (rx "<" (or "..." (seq (any "a-zA-Z") (* (any "a-zA-Z0-9_-")))) ">"
                            (group (or (seq (* (any " \t")) (or eol (any ";|&")))
                                       (seq (+ (any " \t")) "#")))))
            (push '("XXX") words)
            (setq placeholder t)
            (goto-char (match-beginning 1)))
           ((and allow-assignment-substitution (looking-at runbook-cli--check-assignment-substitution))
            (push (list (match-string-no-properties 1)) words)
            (goto-char (match-end 1)))
           (t
            (let ((word (runbook-cli--check-shell-word)))
              (when (equal (car word) "XXX") (setq placeholder t))
              (push word words)))))
        (cond (words (push (nreverse words) commands) (cl-incf sequences))
              (needs-command (throw 'uncertain nil)))
        (setq commands (nreverse commands))
        (mapc #'runbook-cli--check-shell-command-head commands)
        (list :commands commands :placeholder placeholder :joined joined :sequences sequences)))))

(defun runbook-cli--check-unsourced-p (commands bindings)
  "Whether straight-line COMMANDS use an unsourced lowercase variable.
BINDINGS lists the names preview supplies.  Stop tracking after a command
that may change the shell's variable environment in an unmodeled way."
  (let ((case-fold-search nil))
    (catch 'unsourced
      (dolist (words commands)
        (let ((head (runbook-cli--check-shell-command-head words)))
          (when (or (and head (runbook-cli--check-assignment (caar words)))
                    (member head '("." "source" "eval" "read" "readarray" "mapfile" "unset" "set"
                                   "export" "typeset" "declare" "local" "readonly" "getopts" "let"
                                   "trap" "alias" "unalias" "builtin" "command" "enable" "autoload"
                                   "hash" "emulate" "setopt" "unsetopt" "vared"))
                    ;; printf can set a variable with -v. Only reason
                    ;; about it when the format starts with literal data.
                    (and (equal head "printf")
                         (not (string-match-p (rx string-start (? (any "'\""))
                                                  (not (any "'\"$\\-")))
                                              (or (caadr words) "")))))
            (throw 'unsourced nil))
          (dolist (word words)
            (dolist (name (cdr word))
              (when (and (runbook--lowercase-name-p name) (not (member name bindings)))
                (throw 'unsourced t)))
            (unless head
              (push (runbook-cli--check-assignment (car word)) bindings))))))))

(defun runbook-cli--check-empty-slot-assignment-p (analysis empty-slots)
  "Whether ANALYSIS reads a name from EMPTY-SLOTS after a standalone assignment."
  (unless (plist-get analysis :joined)
    (let ((case-fold-search nil) assigned)
      (catch 'found
        (dolist (words (plist-get analysis :commands))
          (dolist (word words)
            (when (cl-intersection (cdr word) assigned :test #'equal)
              (throw 'found t)))
          (unless (runbook-cli--check-shell-command-head words)
            (dolist (word words)
              (let ((name (runbook-cli--check-assignment (car word))))
                (when (member name empty-slots)
                  (cl-pushnew name assigned :test #'equal))))))))))

(defun runbook-cli--check-block-rules (block)
  "Return lint rules triggered by a preview BLOCK."
  (when (assoc (plist-get block :lang) runbook--shells)
    (let* ((command (plist-get block :command))
           (analysis (runbook-cli--check-simple-shell command))
           (posix-shell (member (plist-get block :lang) '("sh" "bash")))
           (variables (plist-get block :variables))
           (empty-slots (and posix-shell
                             (cl-loop for var in variables
                                      for name = (plist-get var :name)
                                      when (equal name (plist-get var :empty-slot-name))
                                      collect name))))
      (delq nil
            (list (and (plist-get analysis :placeholder) 'placeholder)
                  (and posix-shell (not (plist-get analysis :joined))
                       (runbook-cli--check-unsourced-p (plist-get analysis :commands)
                                                      (mapcar (lambda (var) (plist-get var :name)) variables))
                       'unsourced-variable)
                  (and empty-slots
                       (runbook-cli--check-empty-slot-assignment-p
                        (or analysis (runbook-cli--check-simple-shell command t)) empty-slots)
                       'empty-slot-shell-assignment)
                  (and (> (cl-count-if-not #'string-blank-p (split-string command "\n")) 5) 'long-command)
                  (and (> (or (plist-get analysis :sequences) 0) 1) 'multiple-commands))))))

(defun runbook-cli--check-displaced-steps (tree)
  "Return positions in Org TREE with a fused heading before a displaced ID drawer.
A normal property drawer is parsed as `property-drawer', not `drawer'."
  (org-element-map tree 'drawer
    (lambda (drawer)
      (when (and (string-equal-ignore-case (org-element-property :drawer-name drawer) "PROPERTIES")
                 (eq (org-element-type (org-element-parent drawer)) 'section))
        (let ((case-fold-search t)
              (start (org-element-begin drawer)))
          (when (org-with-point-at (org-element-contents-begin drawer)
                  (re-search-forward "^[ \t]*:ID:[ \t]+[^ \t\n]" (org-element-contents-end drawer) t))
            (org-with-point-at start
              (forward-line -1)
              (let ((case-fold-search nil))
                (when (and (eq (org-element-type (org-element-at-point)) 'paragraph)
                           (looking-at (concat "[ \t]*[^* \t\n].*\\*+ +" (regexp-opt runbook--statuses t)
                                               " +[^ \t\n]")))
                  (point))))))))))

(defun runbook-cli--check-orphan-results (tree)
  "Return positions of results markers in Org TREE that no src or CALL claims.
Use Babel's positional association for anonymous results.  A surviving
name prevents warning on ambiguous duplicate markers.  Neither says
anything about the freshness of the results."
  (let ((names (make-hash-table :test #'equal))
        (positions (make-hash-table :test #'eql))
        (case-fold-search t)
        orphans)
    (org-element-map tree '(src-block babel-call)
      (lambda (block)
        (if-let* ((name (org-element-property :name block)))
            (puthash (downcase name) t names)
          (when-let* ((pos (org-with-point-at (org-element-post-affiliated block)
                            (org-babel-where-is-src-block-result))))
            (puthash pos t positions)))))
    (org-element-map tree org-element-all-elements
      (lambda (element)
        (let ((keyword (eq (org-element-type element) 'keyword)))
          (when (or keyword (org-element-property :results element))
            ;; Look only at the parsed keyword and affiliated headers,
            ;; never at the result element's body.
            (let* ((body (org-element-post-affiliated element))
                   (limit (if keyword (org-with-point-at body (line-end-position)) body)))
              (org-with-point-at (org-element-begin element)
                (while (re-search-forward org-babel-result-regexp limit t)
                  (let ((pos (match-beginning 0))
                        (name (string-trim-right (buffer-substring-no-properties (point) (line-end-position)))))
                    (unless (or (gethash pos positions) (gethash (downcase name) names))
                      (push pos orphans))))))))))
    (nreverse orphans)))

(defun runbook-cli--check-diagnostics ()
  "Return (POSITION . RULE) diagnostics for the current runbook."
  (let* ((layout (runbook--layout))
         (steps (runbook-cli--steps layout))
         (tree (org-element-parse-buffer))
         (diagnostics (append (mapcar (lambda (pos) (cons pos 'displaced-step))
                                      (runbook-cli--check-displaced-steps tree))
                              (mapcar (lambda (pos) (cons pos 'orphan-result))
                                      (runbook-cli--check-orphan-results tree))))
         file-problems)
    (dolist (row (plist-get layout :rows))
      (when-let* ((problems (runbook--row-problems layout row)))
        (push (cons (plist-get row :pos) 'invalid-row) diagnostics)
        (setq file-problems (append problems file-problems))))
    (dolist (scope (runbook-cli--declaring-scopes))
      (pcase-dolist (`(,property ,value) (plist-get scope :properties))
        (when-let* ((decl (runbook--parse-declaration property value scope)))
          (if-let* ((problem (plist-get decl :problem)))
              (progn
                (push (cons (or (plist-get scope :pos) (point-min)) 'invalid-declaration) diagnostics)
                (push problem file-problems))
            ;; Preview cannot run with an empty slot yet, but authoring
            ;; can: later input or extraction may fill the declaration.
            (when (string-empty-p (plist-get decl :value))
              (push (cdr (runbook--declaration-value decl nil)) file-problems))))))
    (dolist (step steps)
      (let ((pos (plist-get step :pos))
            (id (plist-get step :id))
            (resolution (plist-get step :resolution)))
        (cond ((or (null id) (string-blank-p id)) (push (cons pos 'missing-step-id) diagnostics))
              ((> (cl-count id steps :key (lambda (s) (plist-get s :id)) :test #'equal) 1)
               (push (cons pos 'duplicate-step-id) diagnostics)))
        (when (runbook-cli--step-problems step (cons "the step has no :ID: property" file-problems))
          (push (cons pos 'step-resolution) diagnostics))
        (cl-loop for block in (plist-get resolution :blocks)
                 for block-pos in (org-with-point-at pos (runbook--entry-commands))
                 do (dolist (rule (runbook-cli--check-block-rules block))
                      (push (cons block-pos rule) diagnostics)))))
    (cl-stable-sort (delete-dups (nreverse diagnostics)) #'< :key #'car)))

(defun runbook-cli-check (file)
  "Check FILE without running steps, reading their logs or changing the file."
  (pcase-let* ((`(,report . ,failed)
                (condition-case nil
                    (let ((runbook-on-emacs-host nil) (inhibit-message t) (message-log-max nil))
                      (runbook-cli--with-runbook file
                        (let (lines failed)
                          (pcase-dolist (`(,pos . ,rule) (runbook-cli--check-diagnostics))
                            (pcase-let ((`(,_ ,severity ,text) (assq rule runbook-cli--check-rules)))
                              (when (eq severity 'error) (setq failed t))
                              (push (format "%d: %s %s: %s\n" (line-number-at-pos pos) severity rule text) lines)))
                          (cons (if lines (apply #'concat (nreverse lines)) "No authoring issues found.\n") failed))))
                  (error '("1: error check-unavailable: Could not read or check the runbook.\n" . t)))))
    (if failed (signal 'runbook-cli-check-failed (list report)) report)))


;;; review

(defun runbook-cli--file-bytes (file)
  "Return the contents of FILE as bytes."
  (with-temp-buffer
    (set-buffer-multibyte nil)
    (insert-file-contents-literally file)
    (buffer-string)))

(defun runbook-cli--write-atomically (file before)
  "Replace FILE with the current buffer, through a temporary file and a rename.
The temporary file is in FILE's directory and gets FILE's mode.  Refuse,
leaving FILE as it is, when it no longer holds BEFORE, the bytes it held
when it was read: something else wrote it meanwhile."
  (let* ((file (file-truename file))
         (temporary (make-temp-file (expand-file-name (concat "." (file-name-nondirectory file) ".")
                                                      (file-name-directory file))
                                    nil ".tmp")))
    (unwind-protect
        (progn
          (let ((coding-system-for-write buffer-file-coding-system))
            (write-region nil nil temporary nil 'silent))
          (set-file-modes temporary (file-modes file))
          (unless (equal (runbook-cli--file-bytes file) before)
            (error "%s changed while it was being reviewed; nothing was written, review it again" file))
          (rename-file temporary file t))
      (when (file-exists-p temporary)
        (delete-file temporary)))))

(defun runbook-cli--insert-review-note (text)
  "Insert TEXT as a line at the start of the body of the heading at point."
  (save-excursion
    (org-end-of-meta-data)
    (unless (bolp) (insert "\n"))
    (insert text "\n")))

(defun runbook-cli-review (file target verdict &optional reason)
  "Settle the step TARGET of the runbook FILE, which waits on the agent.
VERDICT is `accept', which makes it DONE, or `reject', which makes it
FAIL and adds REASON as a line under the step.  Either records
:REVIEWED_BY: agent and :REVIEWED_AT:.  Refuse a step that is not AGNT,
and one that is not a review point (no :REVIEW: agent), such as a
placeholder stub.  Return a line saying what was done."
  (when (eq verdict 'reject)
    (setq reason (and reason (string-trim (replace-regexp-in-string "[ \t\n\r]+" " " reason))))
    (when (or (null reason) (string-empty-p reason))
      (signal 'runbook-cli-usage '("--reject needs a reason"))))
  (let ((before (runbook-cli--file-bytes (expand-file-name file))))
    (runbook-cli--with-runbook file
      (let* ((pos (runbook-cli--find-target target))
             (status (org-entry-get pos "TODO"))
             (new-status (if (eq verdict 'accept) "DONE" "FAIL"))
             (now (format-time-string (org-time-stamp-format t t))))
        (unless (equal status "AGNT")
          (error "Step %s is %s, not AGNT: only a step waiting on the agent is reviewed" target status))
        (unless (equal (runbook--step-review pos) "agent")
          (error "Step %s has no :REVIEW: agent: it is not a review point, so it is not reviewed" target))
        (org-with-wide-buffer
         (goto-char pos)
         (runbook--set-status new-status)
         (org-entry-put nil "REVIEWED_BY" "agent")
         (org-entry-put nil "REVIEWED_AT" now)
         (when (eq verdict 'reject)
           (runbook-cli--insert-review-note (format "Rejected in review by the agent %s: %s" now reason))))
        (runbook--refresh-grids)
        (runbook-cli--write-atomically buffer-file-name before)
        (format "%s: %s -> %s\n" target status new-status)))))

(provide 'runbook-cli)
;;; runbook-cli.el ends here
