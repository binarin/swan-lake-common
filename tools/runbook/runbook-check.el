;;; runbook-check.el --- runbook check: mechanical authoring checks -*- lexical-binding: t; -*-

;;; Commentary:

;; `runbook check FILE [--json]' (runbook-cli.el) reads a runbook as the
;; command's other subcommands do and reports what is mechanically wrong
;; with how it is written, before the owner runs it.  Each finding is an
;; error or a warning with a code:
;;
;; Errors, which make the command exit 1 and can never be silenced:
;;   problem              what `runbook status' and `preview' report:
;;                        steps, blocks, matrix rows and declarations
;;                        (blockers and empty slots are state, not
;;                        findings)
;;   undeclared-variable  a lowercase $x that is no runbook variable in
;;                        scope, not sl_*, and not assigned earlier in the
;;                        block: the shell would get it unset
;;   placeholder          <word> (outside quotes), XXX, TODO, FIXME,
;;                        CHANGEME, "# ←" or a lone "..." argument in a
;;                        command, or one of them in a :VAR-x: or :WHERE:
;;                        value; any but <word> in an :expect value
;;   duplicate-id         a step outside a matrix row with the :ID: of an
;;                        earlier one
;;   displaced-step       a step heading run into the text before it, so
;;                        Org sees no heading there
;;   bad-nocheck          a :nocheck naming no warning a block can silence
;;
;; Warnings, which a block silences with `:nocheck CODE[,CODE]':
;;   quoted-variable      an undeclared lowercase $x in single quotes or a
;;                        quoted heredoc: expanded by another shell, if any
;;   placeholder-quoted   a <word> in quotes in a command, or in an :expect
;;                        value: a placeholder, or literal text
;;   empty-slot-assignment
;;                        a block assigns an empty runbook slot in the
;;                        shell and reads it after: that fills no slot
;;   long-block           a block of more than 5 lines
;;   manual-commands      several top-level commands in a block of a
;;                        :RUNNER: manual step, which is copied without
;;                        errexit
;;   no-expect            a step whose last block has no :expect: input
;;                        and manual steps, those of a Preconditions
;;                        phase, which change nothing, and a last block
;;                        that :extract judges are excepted
;; and which no block can silence:
;;   agnt-stub            an AGNT step without blocks, a phase
;;                        checkpoint: the phase is not written yet
;;   long-phase           a phase of more than 7 steps (a matrix phase
;;                        counts its columns)
;;   first-phase          a first phase that is not Preconditions (by its
;;                        title's first word, or a :preconditions: tag)
;;   orphan-result        a #+RESULTS: marker no src block or #+CALL claims
;;
;; Library blocks are checked through the steps that call them or pull
;; them in, so a library parameter counts as declared there.  The shell
;; scanner (`runbook-check-scan-shell') is a heuristic: it knows quotes,
;; escapes, $(...), `...`, ${...}, $((...)), heredocs, comments and
;; compound commands, which is all the checks need.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'org)
(require 'org-element)
(require 'runbook)
(require 'runbook-matrix)
(require 'runbook-library)
(require 'runbook-cli)

(defconst runbook-check-block-warnings
  '("quoted-variable" "placeholder-quoted" "empty-slot-assignment" "long-block" "manual-commands" "no-expect")
  "The warnings a block can silence with :nocheck.")

(defconst runbook-check-max-block-lines 5
  "How many non-blank lines a block may have.")

(defconst runbook-check-max-phase-steps 7
  "How many steps a phase may have.")


;;; Scanning shell text

(defvar runbook-check--events nil
  "What the scan found, newest first: (KIND NAME POS LITERAL).
KIND is `assign' or `ref', POS a buffer position of the scanned text,
LITERAL nil when the shell running the block expands it, else
`single' or `heredoc', what keeps it from that shell.")

(defvar runbook-check--literal nil
  "Non-nil while scanning text the block's shell does not expand.
Then `single' (single quotes, $'...') or `heredoc' (a quoted heredoc).")

(defvar runbook-check--words nil
  "The words the block's shell sees, newest first, as (TEXT . POS).")

(defvar runbook-check--heredocs nil
  "The heredoc bodies found, as (BEG . END).")

(defvar runbook-check--quoted nil
  "The quoted text found, as (BEG . END): in single or double quotes,
not in a $(...) or `...` inside double quotes.")

(defvar runbook-check--standalone-assignments nil
  "The block's shell's own assignments that are a whole command, newest first.
Each is (NAME . POS), POS as in `runbook-check--events'.  Not those in
a subshell, a pipeline or a $(...), which do not reach later commands.")

(defvar runbook-check--pending-heredocs nil
  "Heredocs whose body starts after the next newline, newest first.
Each is (DELIMITER STRIP-TABS QUOTED).")

(defvar runbook-check--commands 0
  "How many top-level commands the scan found.")

(defconst runbook-check--reserved-words
  '("!" "{" "}" "if" "then" "elif" "else" "fi" "do" "done" "while" "until" "esac" "time")
  "Words that may precede a simple command's own words.")

(defun runbook-check--name-p (text)
  "Return non-nil if TEXT is a shell variable name."
  (let ((case-fold-search nil))
    (string-match-p "\\`[A-Za-z_][A-Za-z0-9_]*\\'" text)))

(defun runbook-check--event (kind name pos)
  "Record a KIND event of the variable NAME at POS."
  (push (list kind name pos runbook-check--literal) runbook-check--events))

(defun runbook-check--skip-escape ()
  "Move past a backslash and the character it escapes."
  (forward-char (min 2 (- (point-max) (point)))))

(defun runbook-check-scan-shell (command)
  "Scan the shell text COMMAND without running anything.
Return a plist:
  :events    (KIND NAME POS LITERAL), in order; see `runbook-check--events'
             (POS counts from 1)
  :words     (TEXT . POS) of the words the shell sees, in order
  :heredocs  (BEG . END) of the heredoc bodies
  :quoted    (BEG . END) of the quoted text
  :standalone-assignments
             (NAME . POS) of the assignments that are a whole command,
             at the top level, in order; see
             `runbook-check--standalone-assignments'
  :commands  how many top-level commands it holds"
  (with-temp-buffer
    (insert command)
    (goto-char (point-min))
    (let ((runbook-check--events nil)
          (runbook-check--literal nil)
          (runbook-check--words nil)
          (runbook-check--heredocs nil)
          (runbook-check--quoted nil)
          (runbook-check--standalone-assignments nil)
          (runbook-check--pending-heredocs nil)
          (runbook-check--commands 0))
      (runbook-check--scan-list nil t)
      (list :events (sort (nreverse runbook-check--events) (lambda (a b) (< (nth 2 a) (nth 2 b))))
            :words (nreverse runbook-check--words)
            :heredocs (nreverse runbook-check--heredocs)
            :quoted (nreverse runbook-check--quoted)
            :standalone-assignments (nreverse runbook-check--standalone-assignments)
            :commands runbook-check--commands))))

(defun runbook-check--scan-list (closer top)
  "Scan commands from point to the end, or past CLOSER, the char `)'.
TOP non-nil counts the top-level commands in `runbook-check--commands'."
  (let (words stack in-element continued redirect piped)
    (cl-flet* ((finish (&optional pipe)
                 ;; PIPE: a | follows, so the command is in a pipeline,
                 ;; as is one after a |.
                 (when words
                   (runbook-check--command-words
                    (nreverse words)
                    (and top (not runbook-check--literal) (not piped) (not pipe) (not (memq '\( stack))))
                   (setq words nil piped pipe))
                 (setq redirect nil))
               (separate ()
                 (finish)
                 (unless stack (setq in-element nil)))
               (start ()
                 (setq continued nil)
                 (when (and top (null stack) (not in-element))
                   (setq in-element t)
                   (cl-incf runbook-check--commands)))
               (command-start-p ()
                 (cl-every (lambda (word) (member (car word) runbook-check--reserved-words)) words)))
      (catch 'done
        (while t
          (skip-chars-forward " \t")
          (cond
           ((eobp) (finish) (throw 'done nil))
           ((looking-at "\\\\\n") (forward-char 2))
           ((eq (char-after) ?\n)
            (forward-char)
            (finish)
            (runbook-check--read-heredocs)
            (unless continued (separate)))
           ((eq (char-after) ?#) (skip-chars-forward "^\n"))
           ((looking-at ";;&?\\|;&\\|;") (goto-char (match-end 0)) (separate))
           ((looking-at "&&\\|||\\||&\\||")
            (let ((pipe (member (match-string 0) '("|&" "|"))))
              (goto-char (match-end 0))
              (finish pipe))
            (setq continued t))
           ((looking-at "[<>](")
            (start)
            (push (runbook-check--read-word) words))
           ((looking-at "[0-9]*<<\\(-?\\)\\([^<]\\|\\'\\)")
            (goto-char (match-end 1))
            (runbook-check--heredoc-operator (equal (match-string 1) "-")))
           ((looking-at "[0-9]*\\(?:<<<\\|<>\\|<&\\|>&\\|>>\\|>|\\|<\\|>\\)\\|&>>?")
            (goto-char (match-end 0))
            (setq redirect t))
           ((eq (char-after) ?&) (forward-char) (separate))
           ((looking-at "((")
            (when (or (command-start-p) (equal (caar words) "for"))
              (start))
            (runbook-check--arithmetic))
           ((looking-at "([ \t]*)")
            ;; name(): a function definition, whose body is a command.
            (goto-char (match-end 0))
            (finish))
           ((eq (char-after) ?\()
            (forward-char)
            (when (command-start-p)
              (start)
              (push '\( stack)))
           ((eq (char-after) ?\))
            (forward-char)
            (cond ((eq (car stack) '\() (finish) (pop stack))
                  ((memq 'case stack) (finish))
                  ((eq closer ?\)) (finish) (throw 'done nil))))
           (t
            (let* ((at-start (command-start-p))
                   (word (runbook-check--read-word))
                   (text (car word)))
              (cond
               ((string-empty-p text) (forward-char))
               (redirect (setq redirect nil))
               (t
                (cond ((and at-start (member text '("fi" "done" "esac" "}")))
                       (pop stack))
                      (t
                       (start)
                       (when (and at-start (member text '("if" "case" "for" "while" "until" "select" "{")))
                         (push (if (equal text "case") 'case 'compound) stack))))
                (push word words)))))))))))

(defun runbook-check--command-words (words standalone)
  "Record the assignments of the simple command of WORDS, (TEXT . POS) in order.
STANDALONE non-nil: assignments that are the whole command reach the
block's later commands, see `runbook-check--standalone-assignments'."
  (while (and words (member (caar words) runbook-check--reserved-words))
    (pop words))
  (cl-flet ((assign (name pos) (runbook-check--event 'assign name pos))
            (word-end (word) (+ (cdr word) (length (car word)))))
    (if (member (caar words) '("for" "select"))
        (when (and (cadr words) (runbook-check--name-p (car (cadr words))))
          (assign (car (cadr words)) (cdr (cadr words))))
      (let ((case-fold-search nil)
            assignments)
        (while (and words (string-match "\\`\\([A-Za-z_][A-Za-z0-9_]*\\)\\(?:\\[[^]=]*\\]\\)?\\+?=" (caar words)))
          (assign (match-string 1 (caar words)) (word-end (car words)))
          (push (cons (match-string 1 (caar words)) (word-end (car words))) assignments)
          (pop words))
        (when (and standalone (null words))
          (setq runbook-check--standalone-assignments
                (append assignments runbook-check--standalone-assignments)))
        (pcase (caar words)
          ("read" (runbook-check--read-names (cdr words) "dinNptu" "a" #'assign))
          ((or "mapfile" "readarray")
           (when-let* ((names (runbook-check--read-names (cdr words) "dnOsuCc" nil #'ignore)))
             (assign (car (car (last names))) (cdr (car (last names))))))
          ("printf"
           (when (and (equal (car (nth 1 words)) "-v") (nth 2 words)
                      (runbook-check--name-p (car (nth 2 words))))
             (assign (car (nth 2 words)) (cdr (nth 2 words)))))
          ((or "local" "export" "declare" "typeset" "readonly")
           (dolist (word (cdr words))
             (when (string-match "\\`\\([A-Za-z_][A-Za-z0-9_]*\\)\\(?:\\[[^]=]*\\]\\)?\\(?:\\+?=\\|\\'\\)" (car word))
               (assign (match-string 1 (car word)) (word-end word))))))))))

(defun runbook-check--read-names (args with-value array assign)
  "Return the name arguments among ARGS of a `read'-like command.
ARGS are (TEXT . POS).  Options whose letter is in WITH-VALUE take a
value; one whose letter is in ARRAY names an array, passed to ASSIGN
with its position, as are the names returned."
  (let (names options-done)
    (while args
      (let ((text (car (car args))))
        (cond
         ((and (not options-done) (equal text "--")) (setq options-done t))
         ((and (not options-done) (string-prefix-p "-" text) (> (length text) 1))
          (catch 'option
            (cl-loop for i from 1 below (length text)
                     for letter = (aref text i)
                     for rest = (substring text (1+ i))
                     do (cond
                         ((and array (seq-contains-p array letter))
                          (cond ((not (string-empty-p rest))
                                 (when (runbook-check--name-p rest)
                                   (funcall assign rest (cdr (car args)))))
                                ((cadr args)
                                 (pop args)
                                 (when (runbook-check--name-p (car (car args)))
                                   (funcall assign (car (car args)) (cdr (car args))))))
                          (throw 'option nil))
                         ((seq-contains-p with-value letter)
                          (when (string-empty-p rest) (pop args))
                          (throw 'option nil))))))
         ((runbook-check--name-p text)
          (push (car args) names)
          (funcall assign text (cdr (car args))))))
      (pop args))
    (nreverse names)))

(defun runbook-check--read-word ()
  "Read the shell word at point; return (TEXT . POS)."
  (let ((beg (point)))
    (while (and (not (eobp))
                (or (and (= (point) beg) (looking-at "[<>](")) ; process substitution
                    (and (eq (char-after) ?\() (eq (char-before) ?=)) ; an array value
                    (not (memq (char-after) '(?\s ?\t ?\n ?\; ?& ?| ?< ?> ?\( ?\))))))
      (pcase (char-after)
        (?\\ (runbook-check--skip-escape))
        (?\' (runbook-check--single-quoted))
        (?\" (runbook-check--double-quoted))
        (?$ (runbook-check--dollar))
        (?` (runbook-check--backquoted))
        ((or ?< ?>) (forward-char 2) (runbook-check--scan-list ?\) nil))
        (?\( (forward-char) (runbook-check--scan-list ?\) nil))
        (_ (forward-char))))
    (let ((word (cons (buffer-substring-no-properties beg (point)) beg)))
      (unless runbook-check--literal
        (push word runbook-check--words))
      word)))

(defun runbook-check--scan-literal (beg end kind)
  "Scan BEG..END, shell text the block's shell keeps as it is.
KIND is `single' or `heredoc'.  It is scanned as the shell code it
usually is, for whoever runs it: its own assignments count for it."
  (save-excursion
    (save-restriction
      (narrow-to-region beg end)
      (goto-char beg)
      (let ((runbook-check--literal kind)
            (runbook-check--pending-heredocs nil))
        (runbook-check--scan-list nil nil)))))

(defun runbook-check--single-quoted ()
  "Move past the single-quoted string at point, scanning it."
  (forward-char)
  (let ((beg (point))
        (end (if (search-forward "'" nil 'move) (1- (point)) (point))))
    (push (cons beg end) runbook-check--quoted)
    (runbook-check--scan-literal beg end 'single)))

(defun runbook-check--double-quoted ()
  "Move past the double-quoted string at point, scanning its expansions."
  (forward-char)
  (let ((beg (point)))
    (cl-flet ((substitution (scan)
                ;; A $(...) or `...` is shell text of its own, not quoted.
                (push (cons beg (point)) runbook-check--quoted)
                (funcall scan)
                (setq beg (point))))
      (while (and (not (eobp)) (not (eq (char-after) ?\")))
        (pcase (char-after)
          (?\\ (runbook-check--skip-escape))
          (?$ (if (looking-at "\\$(") (substitution #'runbook-check--dollar) (runbook-check--dollar)))
          (?` (substitution #'runbook-check--backquoted))
          (_ (forward-char)))))
    (push (cons beg (point)) runbook-check--quoted))
  (unless (eobp) (forward-char)))

(defun runbook-check--backquoted ()
  "Move past the `...` command substitution at point, scanning it."
  (forward-char)
  (let ((beg (point)))
    (while (and (not (eobp)) (not (eq (char-after) ?`)))
      (if (eq (char-after) ?\\) (runbook-check--skip-escape) (forward-char)))
    (let ((end (point)))
      (save-excursion
        (save-restriction
          (narrow-to-region beg end)
          (goto-char beg)
          (let ((runbook-check--pending-heredocs nil))
            (runbook-check--scan-list nil nil)))))
    (unless (eobp) (forward-char))))

(defun runbook-check--dollar ()
  "Move past the expansion at point, a `$', recording what it refers to."
  (let ((case-fold-search nil))
    (cond
     ((looking-at "\\$((") (forward-char) (runbook-check--arithmetic))
     ((looking-at "\\$(") (forward-char 2) (runbook-check--scan-list ?\) nil))
     ((looking-at "\\${[#!]?\\([A-Za-z_][A-Za-z0-9_]*\\)?")
      (when (match-beginning 1)
        (runbook-check--event 'ref (match-string-no-properties 1) (match-beginning 1)))
      (goto-char (match-end 0))
      (runbook-check--brace-rest))
     ((looking-at "\\$'")
      (forward-char 2)
      (let ((beg (point)))
        (while (and (not (eobp)) (not (eq (char-after) ?\')))
          (if (eq (char-after) ?\\) (runbook-check--skip-escape) (forward-char)))
        (push (cons beg (point)) runbook-check--quoted)
        (runbook-check--scan-literal beg (point) 'single)
        (unless (eobp) (forward-char))))
     ((looking-at "\\$\"") (forward-char) (runbook-check--double-quoted))
     ((looking-at "\\$\\([A-Za-z_][A-Za-z0-9_]*\\)")
      (runbook-check--event 'ref (match-string-no-properties 1) (match-beginning 1))
      (goto-char (match-end 0)))
     (t (forward-char)))))

(defun runbook-check--brace-rest ()
  "Move past the rest of a ${...} expansion, up to its closing brace."
  (while (and (not (eobp)) (not (eq (char-after) ?})))
    (pcase (char-after)
      (?\\ (runbook-check--skip-escape))
      (?\' (runbook-check--single-quoted))
      (?\" (runbook-check--double-quoted))
      (?$ (runbook-check--dollar))
      (?` (runbook-check--backquoted))
      (_ (forward-char))))
  (unless (eobp) (forward-char)))

(defun runbook-check--arithmetic ()
  "Move past the arithmetic ((...)) at point, recording its variables.
A name followed by =, op= (not ==), ++ or -- is assigned there."
  (forward-char 2)
  (let ((beg (point))
        (depth 0))
    (while (and (not (eobp)) (not (and (= depth 0) (looking-at "))"))))
      (pcase (char-after)
        (?\( (cl-incf depth) (forward-char))
        (?\) (cl-decf depth) (forward-char))
        (?\\ (runbook-check--skip-escape))
        (?\' (runbook-check--single-quoted))
        (?\" (runbook-check--double-quoted))
        (?$ (runbook-check--dollar))
        (?` (runbook-check--backquoted))
        (_ (forward-char))))
    (let ((end (point))
          (case-fold-search nil))
      (save-excursion
        (goto-char beg)
        (while (re-search-forward
                "\\(?:^\\|[^$A-Za-z0-9_]\\)\\([A-Za-z_][A-Za-z0-9_]*\\)[ \t]*\\(?:[-+*/%]?=[^=]\\|\\+\\+\\|--\\)"
                end t)
          (runbook-check--event 'assign (match-string-no-properties 1) (match-beginning 1))
          (goto-char (match-end 1)))))
    (unless (eobp) (forward-char (min 2 (- (point-max) (point)))))))

(defun runbook-check--heredoc-operator (strip)
  "Read the delimiter after a << operator at point and await its body.
STRIP is non-nil for <<-, which strips leading tabs."
  (skip-chars-forward " \t")
  (when (looking-at "\\(?:'[^'\n]*'\\|\"[^\"\n]*\"\\|\\\\.\\|[^][ \t\n;&|<>()'\"\\\\]\\)+")
    (let ((raw (match-string-no-properties 0)))
      (goto-char (match-end 0))
      (push (list (replace-regexp-in-string "['\"\\\\]" "" raw) strip
                  (string-match-p "['\"\\\\]" raw))
            runbook-check--pending-heredocs))))

(defun runbook-check--read-heredocs ()
  "Read the bodies of the pending heredocs, from point, a line start."
  (let ((pending (reverse runbook-check--pending-heredocs)))
    (setq runbook-check--pending-heredocs nil)
    (pcase-dolist (`(,delimiter ,strip ,quoted) pending)
      (let ((beg (point))
            end)
        (while (and (not end) (not (eobp)))
          (let ((line (buffer-substring-no-properties (point) (line-end-position))))
            (if (equal (if strip (string-trim-left line "\t+") line) delimiter)
                (setq end (point))
              (forward-line 1))))
        (setq end (or end (point-max)))
        (push (cons beg end) runbook-check--heredocs)
        (if quoted
            (runbook-check--scan-literal beg end 'heredoc)
          (runbook-check--heredoc-body beg end))
        (goto-char end)
        (forward-line 1)))))

(defun runbook-check--heredoc-body (beg end)
  "Scan the expansions of the unquoted heredoc body BEG..END."
  (save-excursion
    (save-restriction
      (narrow-to-region beg end)
      (goto-char beg)
      (let ((runbook-check--pending-heredocs nil))
        (while (not (eobp))
          (pcase (char-after)
            (?\\ (runbook-check--skip-escape))
            (?$ (runbook-check--dollar))
            (?` (runbook-check--backquoted))
            (_ (forward-char))))))))


;;; Placeholders

(defconst runbook-check--placeholder-word-regexp
  "\\(?:\\`\\|[^<\\\\]\\)\\(<[A-Za-z][A-Za-z0-9_.-]*>\\)"
  "A <word> placeholder, in group 1; not a << or <<< operator.")

(defconst runbook-check--placeholder-marker-regexp
  "\\(?:\\`\\|[^A-Za-z0-9_.]\\)\\(XXX\\|TODO\\|FIXME\\|CHANGEME\\)\\(?:\\'\\|[^A-Za-z0-9_]\\)"
  "A placeholder marker word, in group 1; not mktemp's .XXXXXX.")

(defun runbook-check--matches (regexp text &optional group)
  "Return the distinct matches of GROUP (default 0) of REGEXP in TEXT."
  (let ((case-fold-search nil)
        (start 0)
        matches)
    (while (string-match regexp text start)
      (cl-pushnew (match-string (or group 0) text) matches :test #'equal)
      (setq start (max (1+ (match-beginning 0)) (match-end (or group 0)))))
    (nreverse matches)))

(defun runbook-check--marker-placeholders (text)
  "Return the marker placeholders in TEXT: XXX, TODO, ..., and # ←."
  (append (runbook-check--matches runbook-check--placeholder-marker-regexp text 1)
          (runbook-check--matches "#[ \t]*←" text)))

(defun runbook-check-value-placeholders (value)
  "Return the placeholders in VALUE, a property or header argument value."
  (append (runbook-check--matches runbook-check--placeholder-word-regexp value 1)
          (runbook-check--marker-placeholders value)
          (and (cl-some (lambda (token) (equal (string-trim token "[\"']+" "[\"']+") "..."))
                        (split-string value "[ \t]+" t))
               '("..."))))

(defun runbook-check-command-placeholders (command scan)
  "Return the placeholders in COMMAND, whose `runbook-check-scan-shell' is SCAN.
Each is (TEXT . QUOTED), QUOTED non-nil for a <word> in quotes, which
may be literal text.  A <word> counts outside heredoc bodies, \"...\"
as a word of its own."
  (let ((outside (copy-sequence command))
        (case-fold-search nil)
        (start 0)
        words)
    (pcase-dolist (`(,beg . ,end) (plist-get scan :heredocs))
      (cl-loop for i from (1- beg) below (1- end)
               unless (eq (aref outside i) ?\n)
               do (aset outside i ?\s)))
    (while (string-match runbook-check--placeholder-word-regexp outside start)
      (let ((pos (1+ (match-beginning 1))))
        (cl-pushnew (cons (match-string 1 outside)
                          (and (cl-some (lambda (region) (and (<= (car region) pos) (< pos (cdr region))))
                                        (plist-get scan :quoted))
                               t))
                    words :test #'equal)
        (setq start (match-end 1))))
    (append (nreverse words)
            (mapcar #'list (runbook-check--marker-placeholders command))
            (and (assoc "..." (plist-get scan :words)) '(("..."))))))


;;; Findings

(defun runbook-check--finding (where level code message)
  "Return a finding: LEVEL `error' or `warning', CODE and MESSAGE.
WHERE is a plist :id :row :block :line."
  (list :id (plist-get where :id) :row (plist-get where :row) :block (plist-get where :block)
        :line (plist-get where :line) :level level :code code :message message))

(defun runbook-check--line (pos)
  "Return the line number of POS."
  (org-with-wide-buffer (line-number-at-pos pos t)))

(defun runbook-check--heading-where (pos steps)
  "Return where the heading at POS is, for a finding.
STEPS are those of `runbook-check-findings'."
  (let ((step (cl-find pos steps :key (lambda (step) (plist-get step :pos)))))
    (list :id (plist-get step :id) :row (plist-get step :row-id) :line (runbook-check--line pos))))

(defun runbook-check--file-property-line (name)
  "Return the line of the #+PROPERTY: line setting NAME, or 1."
  (org-with-wide-buffer
   (goto-char (point-min))
   (let ((case-fold-search t)
         line)
     (while (and (not line) (re-search-forward runbook--file-property-regexp nil t))
       (when (equal (match-string-no-properties 1) name)
         (setq line (line-number-at-pos (match-beginning 0) t))))
     (or line 1))))

(defun runbook-check--scope-findings (steps)
  "Return (FINDINGS . PROBLEMS) of the declaring scopes: files and headings.
FINDINGS are declaration problems and placeholders in :VAR-x: and
:WHERE: values; PROBLEMS the texts of the declaration problems, which
steps report too.  STEPS as `runbook-check-findings' has them."
  (let (findings problems)
    (dolist (scope (runbook-cli--declaring-scopes))
      (let ((pos (plist-get scope :pos))
            names)
        (pcase-dolist (`(,property ,value) (plist-get scope :properties))
          (let ((where (if pos
                           (runbook-check--heading-where pos steps)
                         (list :line (runbook-check--file-property-line property))))
                (declaration (runbook--parse-declaration property value scope)))
            (when declaration
              (let* ((name (plist-get declaration :name))
                     (problem (cond ((plist-get declaration :problem))
                                    ((member name names)
                                     (format "%s: %s is declared twice there"
                                             (runbook--describe-slot declaration) name)))))
                (push name names)
                (when problem
                  (push problem problems)
                  (push (runbook-check--finding where 'error "problem" problem) findings))))
            (when (or declaration (string-equal-ignore-case property "WHERE"))
              (dolist (placeholder (runbook-check-value-placeholders value))
                (push (runbook-check--finding
                       where 'error "placeholder"
                       (format "placeholder %s in %s; write the real value"
                               placeholder
                               (if declaration
                                   (runbook--describe-slot declaration)
                                 (runbook--describe-property property value scope))))
                      findings)))))))
    (cons (nreverse findings) problems)))

(defun runbook-check--block-info (position)
  "Return what the checks need of the src block or call at POSITION.
A plist :call (its `runbook--call-spec', nil when it is no valid call),
:params, :line and :body, the text of a src block as written."
  (save-excursion
    (goto-char position)
    (let* ((element (org-element-at-point))
           (src (eq (org-element-type element) 'src-block))
           (call (and (eq (org-element-type element) 'babel-call)
                      (ignore-errors (runbook--call-spec element)))))
      (list :call call
            :params (cond (call (plist-get call :params))
                          (src (runbook--source-params element)))
            :line (runbook-check--line position)
            :body (and src (org-element-property :value element))))))

(defun runbook-check--nocheck (params)
  "Return the codes the :nocheck header argument in PARAMS names."
  (when-let* ((value (cdr (assq :nocheck params))))
    (split-string (format "%s" value) "[ \t,]+" t)))

(defun runbook-check--variable-findings (scan declared where line-of)
  "Return the findings of the variables in SCAN, a `runbook-check-scan-shell'.
DECLARED are the runbook variables in scope, WHERE the block's place
for a finding and LINE-OF a function from a scan position to its line."
  (let (assigned literal-assigned reported findings)
    (pcase-dolist (`(,kind ,name ,pos ,literal) (plist-get scan :events))
      (cond
       ((eq kind 'assign)
        (if literal (push name literal-assigned) (push name assigned)))
       ((or (not (runbook--lowercase-name-p name))
            (equal name "_")
            (string-prefix-p "sl_" name)
            (member name declared)
            (member name assigned)
            (member name reported)
            (and literal (member name literal-assigned))))
       (t
        (push name reported)
        (push (runbook-check--finding
               (plist-put (copy-sequence where) :line (funcall line-of pos))
               (if literal 'warning 'error)
               (if literal "quoted-variable" "undeclared-variable")
               (if literal
                   (format "$%s in %s is left to whatever runs that text, a remote shell perhaps: it is no runbook variable, nor assigned in the block"
                           name (if (eq literal 'heredoc) "a quoted heredoc" "single quotes"))
                 (format "$%s is no runbook variable in scope, nor sl_*, nor assigned earlier in the block: the shell would get it unset"
                         name)))
              findings))))
    (nreverse findings)))

(defun runbook-check--slot-assignment-findings (scan variables where line-of)
  "Return a warning for each empty slot the block assigns, then reads.
SCAN is the block's `runbook-check-scan-shell', VARIABLES those of its
`runbook--resolve-block', WHERE and LINE-OF as for
`runbook-check--variable-findings'.  Only an assignment that is a whole
command counts, and a read by the block's shell after it."
  (let (findings)
    (dolist (variable variables)
      (when-let* ((name (plist-get variable :empty-slot-name))
                  (assignment (assoc name (plist-get scan :standalone-assignments)))
                  ((cl-some (lambda (event)
                              (pcase-let ((`(,kind ,event-name ,pos ,literal) event))
                                (and (eq kind 'ref) (equal event-name name) (not literal)
                                     (> pos (cdr assignment)))))
                            (plist-get scan :events))))
        (push (runbook-check--finding
               (plist-put (copy-sequence where) :line (funcall line-of (cdr assignment)))
               'warning "empty-slot-assignment"
               (format "%s= in the shell does not fill the empty slot %s, and the step is refused while it is empty: drop the declaration if %s is only the block's own, or fill the slot with :extract in an earlier block or :INPUT in an earlier step"
                       name (plist-get variable :source) name))
              findings)))
    (nreverse findings)))

(defun runbook-check--block-findings (block info step-where declared runner)
  "Return the findings of one block of a step, before :nocheck.
BLOCK is its plist of `runbook--resolve-block', INFO its
`runbook-check--block-info', STEP-WHERE its place for a finding,
DECLARED the names of the runbook variables in scope and RUNNER the
step's runner."
  (let* ((command (or (plist-get block :command) ""))
         (scan (runbook-check-scan-shell command))
         (call (plist-get info :call))
         (params (plist-get info :params))
         (block-line (plist-get info :line))
         ;; A src block without noweb is the command as written, line by line.
         (exact (and (plist-get info :body) (null (plist-get block :noweb))))
         (line-of (lambda (pos)
                    (if exact
                        (+ block-line 1 (cl-count ?\n command :end (min (length command) (1- pos))))
                      block-line)))
         (where (plist-put (copy-sequence step-where) :line block-line))
         findings)
    (setq findings
          (runbook-check--variable-findings
           scan (append declared (mapcar #'car (plist-get call :defaults))) where line-of))
    (pcase-dolist (`(,placeholder . ,quoted) (runbook-check-command-placeholders command scan))
      (push (if quoted
                (runbook-check--finding where 'warning "placeholder-quoted"
                                        (format "placeholder %s in quotes in the command: use a runbook variable, or, if it is literal text, :nocheck placeholder-quoted"
                                                placeholder))
              (runbook-check--finding where 'error "placeholder"
                                      (format "placeholder %s in the command; use a runbook variable" placeholder)))
            findings))
    (pcase-dolist (`(,key . ,label) '((:where . ":where") (:expect . ":expect")))
      (when-let* ((value (cdr (assq key params))))
        (dolist (placeholder (runbook-check-value-placeholders (format "%s" value)))
          ;; :expect holds text to look for, where a <word> may be literal.
          (push (if (and (eq key :expect) (string-prefix-p "<" placeholder))
                    (runbook-check--finding where 'warning "placeholder-quoted"
                                            (format "placeholder %s in %s %s: write the real value, or, if it is literal text, :nocheck placeholder-quoted"
                                                    placeholder label value))
                  (runbook-check--finding where 'error "placeholder"
                                          (format "placeholder %s in %s %s; write the real value"
                                                  placeholder label value)))
                findings))))
    (setq findings (append (reverse (runbook-check--slot-assignment-findings
                                     scan (plist-get block :variables) where line-of))
                           findings))
    (when-let* ((body (plist-get info :body))
                (lines (cl-count-if-not #'string-blank-p (split-string body "\n")))
                ((> lines runbook-check-max-block-lines)))
      (push (runbook-check--finding where 'warning "long-block"
                                    (format "%d lines, more than %d: split it into blocks, or move a long prefix into the library"
                                            lines runbook-check-max-block-lines))
            findings))
    (when (and (equal runner "manual") (> (plist-get scan :commands) 1))
      (push (runbook-check--finding where 'warning "manual-commands"
                                    (format "%d top-level commands in a block of a manual step, whose copy has no errexit: one block each, or join them with &&"
                                            (plist-get scan :commands)))
            findings))
    (let ((findings (nreverse findings)))
      (cl-stable-sort findings #'< :key (lambda (finding) (plist-get finding :line))))))

(defun runbook-check--silence (findings codes)
  "Return FINDINGS without the warnings CODES name, a block's :nocheck."
  (cl-remove-if (lambda (finding)
                  (and (eq (plist-get finding :level) 'warning)
                       (member (plist-get finding :code) codes)))
                findings))

(defun runbook-check--nocheck-findings (codes where)
  "Return an error at WHERE for each of CODES no block can silence."
  (cl-loop for code in codes
           unless (member code runbook-check-block-warnings)
           collect (runbook-check--finding
                    where 'error "bad-nocheck"
                    (format ":nocheck %s: not a warning a block can silence (%s); errors cannot be silenced"
                            code (string-join runbook-check-block-warnings ", ")))))

(defun runbook-check--step-findings (step file-problems)
  "Return the findings of STEP, a step of `runbook-check-findings'.
FILE-PROBLEMS, those of matrix rows and declarations, are reported on
their headings, so not again here."
  (let* ((pos (plist-get step :pos))
         (id (plist-get step :id))
         (row-id (plist-get step :row-id))
         (step-where (list :id id :row row-id :line (runbook-check--line pos)))
         (resolution (runbook-resolve-step-at pos))
         (runner (plist-get resolution :runner))
         (positions (org-with-wide-buffer (goto-char pos) (runbook--entry-commands)))
         (declared (runbook--declarations pos))
         (names (mapcar #'car (car declared)))
         ;; An empty slot is state, not a finding: what fills it has not run.
         (slot-problems (cl-loop for (_ . declaration) in (car declared)
                                 for problem = (cdr (runbook--declaration-value declaration nil))
                                 when problem collect problem))
         (stub (and (equal (plist-get step :status) "AGNT") (null positions)))
         (count (length positions))
         (reported (append file-problems slot-problems))
         findings last)
    (cl-loop
     for position in positions
     for index from 1
     do (pcase-let* ((`(,block . ,problems) (runbook--resolve-block position declared row-id))
                     (info (runbook-check--block-info position))
                     (where (list :id id :row row-id :block index :line (plist-get info :line)))
                     (variable-problems
                      (cl-remove-if (lambda (problem) (member problem slot-problems))
                                    (delq nil (mapcar (lambda (variable) (plist-get variable :problem))
                                                      (plist-get block :variables)))))
                     (codes (runbook-check--nocheck (plist-get info :params)))
                     (block-findings (mapcar (lambda (problem)
                                               (runbook-check--finding where 'error "problem" problem))
                                             (append problems variable-problems))))
          (dolist (problem problems)
            (push (if (> count 1) (format "block %d: %s" index problem) problem) reported))
          (setq reported (append variable-problems reported))
          ;; A failed noweb expansion leaves the body as written, <<name>> and all.
          (unless (or (string-empty-p (or (plist-get block :command) ""))
                      (cl-some (lambda (problem) (string-prefix-p "noweb: " problem)) problems))
            (setq block-findings
                  (append block-findings (runbook-check--block-findings block info where names runner))))
          (setq last (list :block block :resolved (null problems) :params (plist-get info :params) :where where :codes codes))
          (setq findings (append findings
                                 (runbook-check--silence block-findings codes)
                                 (runbook-check--nocheck-findings codes where)))))
    (append
     (mapcar (lambda (problem) (runbook-check--finding step-where 'error "problem" problem))
             (delete-dups
              (cl-remove-if (lambda (problem)
                              (or (member problem reported)
                                  (string-prefix-p "blocked by step " problem)
                                  (and stub (equal problem "the step has no src block"))))
                            (plist-get resolution :problems))))
     (and stub
          (list (runbook-check--finding step-where 'warning "agnt-stub"
                                        "an AGNT checkpoint without blocks: its phase is not written yet")))
     findings
     (and last
          (plist-get last :resolved)
          (eq (plist-get resolution :kind) 'blocks)
          (not (equal runner "manual"))
          (not (runbook-check--preconditions-p (runbook-check--phase pos)))
          (not (plist-get (plist-get last :block) :expect))
          (not (assq :extract (plist-get last :params)))
          (runbook-check--silence
           (list (runbook-check--finding (plist-get last :where) 'warning "no-expect"
                                         "the step's last block has no :expect: a step that changes something ends with a check"))
           (plist-get last :codes))))))

(defun runbook-check--row-findings (layout)
  "Return (FINDINGS . PROBLEMS) of the matrix rows of LAYOUT.
PROBLEMS are their texts, which steps report too."
  (let (findings problems)
    (dolist (row (plist-get layout :rows))
      (dolist (problem (runbook--row-problems layout row))
        (push problem problems)
        (push (runbook-check--finding (list :line (runbook-check--line (plist-get row :pos)))
                                      'error "problem" problem)
              findings)))
    (cons (nreverse findings) problems)))

(defun runbook-check--duplicate-findings (steps)
  "Return an error for each of STEPS that repeats an earlier one's :ID:.
Steps in matrix rows are left to the rows' own problems."
  (let (seen findings)
    (dolist (step steps)
      (let ((id (plist-get step :id))
            (line (runbook-check--line (plist-get step :pos))))
        (when (and id (not (string-blank-p id)) (not (plist-get step :row)))
          (if-let* ((first (assoc id seen)))
              (push (runbook-check--finding
                     (list :id id :line line) 'error "duplicate-id"
                     (format "the step on line %d repeats the :ID: of the step on line %d; a step's :ID: is unique"
                             line (cdr first)))
                    findings)
            (push (cons id line) seen)))))
    (nreverse findings)))

(defun runbook-check--phase (pos)
  "Return the position of the top-level heading above the step at POS, or nil."
  (org-with-wide-buffer
   (goto-char pos)
   (while (and (> (org-outline-level) 1) (org-up-heading-safe)))
   (and (= (org-outline-level) 1) (/= (point) pos) (point))))

(defun runbook-check--preconditions-p (phase)
  "Return non-nil if the heading at PHASE is a Preconditions phase.
Its title starts with the word Preconditions, or it is tagged
:preconditions:."
  (and phase
       (or (let ((case-fold-search t))
             (string-match-p "\\`[ \t]*preconditions\\_>" (runbook-cli--heading-title phase)))
           (member "preconditions" (org-with-wide-buffer (goto-char phase) (org-get-tags nil t))))))

(defun runbook-check--phase-findings (steps)
  "Return the warnings about the phases of STEPS.
A phase is a top-level heading holding steps."
  (let (phases findings)
    (dolist (step steps)
      (when-let* ((phase (runbook-check--phase (plist-get step :pos))))
        (if-let* ((entry (assq phase phases)))
            (push step (cdr entry))
          (push (list phase step) phases))))
    (setq phases (sort (nreverse phases) (lambda (a b) (< (car a) (car b)))))
    (pcase-dolist (`(,phase . ,phase-steps) phases)
      (let ((title (runbook-cli--heading-title phase))
            ;; A matrix phase counts its columns, the steps of each row.
            (count (length (delete-dups
                            (mapcar (lambda (step)
                                      (if (plist-get step :row)
                                          (cons (plist-get step :phase) (plist-get step :title))
                                        (plist-get step :pos)))
                                    phase-steps)))))
        (when (> count runbook-check-max-phase-steps)
          (push (runbook-check--finding (list :line (runbook-check--line phase)) 'warning "long-phase"
                                        (format "phase %S has %d steps, more than %d: split it"
                                                title count runbook-check-max-phase-steps))
                findings))))
    (when-let* ((first (caar phases))
                ((not (runbook-check--preconditions-p first))))
      (push (runbook-check--finding (list :line (runbook-check--line first)) 'warning "first-phase"
                                    (format "the first phase is %S, not Preconditions"
                                            (runbook-cli--heading-title first)))
            findings))
    (nreverse findings)))

;;; Org structure

(defun runbook-check--displaced-steps (tree)
  "Return positions in Org TREE with a fused heading before a displaced ID drawer.
A heading run into the text before it (\"... text.** TODO Step\") is no
heading, so its :PROPERTIES: drawer is a plain `drawer', not the
`property-drawer' of a step."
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

(defun runbook-check--orphan-results (tree)
  "Return positions of results markers in Org TREE that no src or CALL claims.
Use Babel's positional association for anonymous results.  A surviving
name prevents warning on ambiguous duplicate markers.  Neither says
anything about the freshness of the results, whose text is not read."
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

(defun runbook-check--structure-findings (steps)
  "Return the findings of the Org structure: displaced steps, orphan results.
STEPS as `runbook-check-findings' has them; an orphan result under a
step is reported on that step."
  (let ((tree (org-element-parse-buffer)))
    (append
     (mapcar (lambda (pos)
               (runbook-check--finding
                (list :line (runbook-check--line pos)) 'error "displaced-step"
                "a step heading run into the text before it, its :PROPERTIES: drawer with an :ID: below: Org sees no heading there; start the heading on a line of its own"))
             (runbook-check--displaced-steps tree))
     (mapcar (lambda (pos)
               (let* ((heading (org-with-point-at pos
                                  (unless (org-before-first-heading-p) (org-back-to-heading t) (point))))
                      (where (if (and heading (cl-find heading steps :key (lambda (step) (plist-get step :pos))))
                                 (runbook-check--heading-where heading steps)
                               (list :line (runbook-check--line pos)))))
                 (runbook-check--finding
                  (plist-put where :line (runbook-check--line pos)) 'warning "orphan-result"
                  "a #+RESULTS: marker no src block or #+CALL claims, left by one removed or moved: delete it with its output")))
             (runbook-check--orphan-results tree)))))

(defun runbook-check-findings ()
  "Return the findings of the runbook in the current buffer, by line.
Each is a plist :id :row :block :line :level :code :message; :level is
`error' or `warning'.  It reads the runbook as away from the Emacs host."
  (let ((runbook-on-emacs-host nil))
    (org-with-wide-buffer
     (let* ((layout (runbook--layout))
            (steps (mapcar (lambda (step)
                             (append (list :row-id (plist-get (runbook--step-row layout (plist-get step :pos)) :id))
                                     step))
                           (plist-get layout :steps)))
            (rows (runbook-check--row-findings layout))
            (scopes (runbook-check--scope-findings steps))
            (file-problems (append (cdr rows) (cdr scopes))))
       (cl-stable-sort
        (append (car rows)
                (car scopes)
                (runbook-check--duplicate-findings steps)
                (runbook-check--phase-findings steps)
                (runbook-check--structure-findings steps)
                (mapcan (lambda (step) (runbook-check--step-findings step file-problems)) steps))
        #'< :key (lambda (finding) (plist-get finding :line)))))))


;;; Output

(defun runbook-check-finding-text (finding)
  "Return FINDING as a line: ID[@ROW] block N: LEVEL CODE: MESSAGE.
A finding on no step has `line N' in place of the step."
  (let ((id (plist-get finding :id))
        (row (plist-get finding :row))
        (block (plist-get finding :block)))
    (format "%s%s: %s %s: %s"
            (if id (concat id (if row (concat "@" row) "")) (format "line %d" (plist-get finding :line)))
            (if block (format " block %d" block) "")
            (plist-get finding :level) (plist-get finding :code) (plist-get finding :message))))

(defun runbook-check-json (findings)
  "Return FINDINGS as the JSON object of `runbook check --json'."
  `((errors . ,(cl-count 'error findings :key (lambda (finding) (plist-get finding :level))))
    (warnings . ,(cl-count 'warning findings :key (lambda (finding) (plist-get finding :level))))
    (findings . ,(vconcat (mapcar (lambda (finding)
                                    `((id . ,(runbook-cli--or-null (plist-get finding :id)))
                                      (row . ,(runbook-cli--or-null (plist-get finding :row)))
                                      (block . ,(runbook-cli--or-null (plist-get finding :block)))
                                      (line . ,(plist-get finding :line))
                                      (level . ,(symbol-name (plist-get finding :level)))
                                      (code . ,(plist-get finding :code))
                                      (message . ,(plist-get finding :message))))
                                  findings)))))

(defun runbook-check-command (file json)
  "Check the runbook FILE; return (OUTPUT . EXIT-STATUS).
OUTPUT is a line per finding, or with JSON non-nil the JSON object.
EXIT-STATUS is 1 when there is an error, else 0."
  (runbook-cli--with-runbook file
    (let ((findings (runbook-check-findings)))
      (cons (if json
                (runbook-cli--json (runbook-check-json findings))
              (mapconcat (lambda (finding) (concat (runbook-check-finding-text finding) "\n")) findings ""))
            (if (cl-find 'error findings :key (lambda (finding) (plist-get finding :level))) 1 0)))))

(provide 'runbook-check)
;;; runbook-check.el ends here
