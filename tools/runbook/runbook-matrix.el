;;; runbook-matrix.el --- Authored rows and status grid -*- lexical-binding: t; -*-

;;; Code:

(require 'org)
(require 'org-element)
(require 'cl-lib)
(require 'subr-x)

(declare-function runbook--attempts "runbook")
(declare-function runbook-step-status-p "runbook")
(declare-function runbook-find-step "runbook")
(declare-function runbook--show-step "runbook")

(defun runbook--slug-p (name)
  "Whether NAME is safe as an ID in a matrix log or directory name."
  (and name (string-match-p "\\`[a-zA-Z0-9_][a-zA-Z0-9_.-]*\\'" name)))

(defun runbook--library-heading-p ()
  "Whether the heading at point starts a library."
  (member "library" (org-get-tags nil t)))

(defun runbook--in-library-p ()
  (save-excursion
    (when (ignore-errors (org-back-to-heading t))
      (or (runbook--library-heading-p)
          (cl-loop while (org-up-heading-safe) thereis (runbook--library-heading-p))))))

(defun runbook--layout ()
  "Read steps, phases and rows, without resolving any commands.
A row is the direct child of a matrix phase, regardless of its keyword.
Step identity stays the authored Org ID; :row is the enclosing row position."
  (org-with-wide-buffer
   (goto-char (point-min))
   (let (steps phases rows phase phase-level row row-level library-level)
     (while (re-search-forward org-outline-regexp-bol nil t)
       (let ((level (org-outline-level)) (pos (line-beginning-position)))
         (when (and library-level (<= level library-level)) (setq library-level nil))
         (when (and phase (<= level phase-level)) (setq phase nil))
         (when (and row (<= level row-level)) (setq row nil))
         (cond
          (library-level)
          ((runbook--library-heading-p) (setq library-level level))
          ((and (not phase) (equal (org-entry-get nil "MATRIX") "t"))
           (setq phase pos phase-level level)
           (push pos phases))
          ((and phase (not row))
           (setq row (list :pos pos :phase phase :id (org-entry-get nil "ID")
                           :title (substring-no-properties (org-get-heading t t t t)))
                 row-level level)
           (push row rows))
          ((runbook-step-status-p (org-get-todo-state))
           (push (list :id (org-entry-get nil "ID") :title (substring-no-properties (org-get-heading t t t t))
                       :status (org-get-todo-state) :attempts (runbook--attempts)
                       :pos pos :phase phase :row (plist-get row :pos)) steps))))
       (end-of-line))
     (list :steps (nreverse steps) :phases (nreverse phases) :rows (nreverse rows)))))

(defun runbook--row-cells (layout row)
  (cl-remove-if-not (lambda (step) (equal (plist-get step :row) (plist-get row :pos)))
                    (plist-get layout :steps)))

(defun runbook--row-problems (layout row)
  (let ((id (plist-get row :id)) (row-title (plist-get row :title)) titles problems)
    (cond ((not (runbook--slug-p id))
           (push (format "row %S needs a stable :ID: slug" row-title) problems))
          ((> (cl-count id (plist-get layout :rows) :test #'equal
                        :key (lambda (r) (plist-get r :id))) 1)
           (push (format "row %S: duplicate row :ID: %s" row-title id) problems)))
    (dolist (cell (runbook--row-cells layout row))
      (let ((title (plist-get cell :title)) (cell-id (plist-get cell :id)))
        (unless (runbook--slug-p cell-id)
          (push (format "row %s, step %S needs an :ID: slug" (or id row-title) title) problems))
        (when (and cell-id (> (cl-count cell-id (plist-get layout :steps) :test #'equal
                                        :key (lambda (s) (plist-get s :id))) 1))
          (push (format "row %s: ambiguous step :ID: %s" (or id row-title) cell-id) problems))
        (when (member title titles)
          (push (format "row %s: duplicate step title %S" (or id row-title) title) problems))
        (push title titles)))
    (unless titles (push (format "empty row %s" (or id row-title)) problems))
    (nreverse problems)))

(defun runbook--grid-label (title)
  (string-replace "|" "\\vert{}" title))

(defun runbook--grid-text (layout phase)
  "Render the grid belonging to PHASE from LAYOUT, using heading states only."
  (let ((rows (cl-remove-if-not (lambda (row) (equal phase (plist-get row :phase)))
                                (plist-get layout :rows))) columns problems)
    (dolist (row rows)
      (dolist (step (runbook--row-cells layout row))
        (cl-pushnew (plist-get step :title) columns :test #'equal)))
    (setq columns (nreverse columns))
    ;; Org hides the link targets.  Pad by the width of the displayed text,
    ;; not the authored ID, without running table formulas or mode hooks.
    (let ((widths (cons (apply #'max 3 (mapcar (lambda (row) (string-width (runbook--grid-label (plist-get row :title)))) rows))
                        (mapcar (lambda (title) (max 4 (string-width (runbook--grid-label title)))) columns))))
      (cl-labels ((field (text width &optional target)
                    (concat " " (if target (format "[[runbook-step:%s][%s]]" target text) text)
                            (make-string (1+ (- width (string-width text))) ?\s) "|")))
        (with-temp-buffer
          (insert "|" (field "Row" (car widths)))
          (cl-loop for title in columns for width in (cdr widths)
                   do (insert (field (runbook--grid-label title) width)))
          (insert "\n|" (mapconcat (lambda (w) (make-string (+ 2 w) ?-)) widths "+") "|\n")
          (dolist (row rows)
            (let ((cells (runbook--row-cells layout row)) (issues (runbook--row-problems layout row)))
              (setq problems (append problems issues))
              (insert "|" (field (runbook--grid-label (plist-get row :title)) (car widths)))
              (cl-loop for title in columns for width in (cdr widths)
                       for cell = (cl-find title cells :key (lambda (s) (plist-get s :title)) :test #'equal)
                       do (insert (field (or (plist-get cell :status) "—") width
                                         (and (not issues) (plist-get cell :id)))))
              (insert "\n")))
          (dolist (problem problems) (insert "\n! " problem "\n"))
          (buffer-string))))))

(defun runbook--grid-at-point (layout)
  (let ((phase (save-excursion (and (ignore-errors (org-back-to-heading t)) (point)))))
    (if (memq phase (plist-get layout :phases))
        (runbook--grid-text layout phase)
      "! Place runbook-grid in the :MATRIX: t phase, before its rows.\n")))

(defun org-dblock-write:runbook-grid (_params)
  "Write the current phase's state grid.  No block is resolved or evaluated."
  (insert (string-trim-right (runbook--grid-at-point (runbook--layout)))))

(defvar-local runbook--grid-tick nil)

(defun runbook--refresh-grids ()
  "Update only runbook grids; do not execute arbitrary dynamic block writers."
  (unless (equal runbook--grid-tick (buffer-chars-modified-tick))
    (org-with-wide-buffer
     (goto-char (point-min))
     (let ((case-fold-search t) layout replacements)
       (while (re-search-forward "^[ \t]*#\\+begin:[ \t]+runbook-grid[ \t]*$" nil t)
         (let* ((element (org-element-at-point))
                (start (line-beginning-position 2))
                (text (when (eq (org-element-type element) 'dynamic-block)
                        (runbook--grid-at-point (or layout (setq layout (runbook--layout)))))))
           (when (and text (re-search-forward "^[ \t]*#\\+end:[ \t]*$" (org-element-end element) t))
             (let ((end (line-beginning-position)))
               (unless (equal text (buffer-substring-no-properties start end))
                 (push (list start end text) replacements))))))
       ;; Apply from the bottom so positions of other phases remain valid.
       (pcase-dolist (`(,start ,end ,text) replacements)
         (goto-char start)
         (delete-region start end)
         (insert text))))
    (setq runbook--grid-tick (buffer-chars-modified-tick))))

(defun runbook--follow-step (id _argument)
  (goto-char (runbook-find-step id))
  (runbook--show-step (point)))

(defun runbook--fontify-grid-step (start _end _path bracketp)
  "Give a grid link's description at START the face of its TODO keyword."
  (when (and bracketp (bound-and-true-p runbook-mode))
    (save-match-data
      (save-excursion
        (goto-char start)
        (when-let* ((link (org-element-context))
                    ((eq (org-element-type link) 'link))
                    (block (org-element-lineage link '(dynamic-block)))
                    ((equal (downcase (org-element-property :block-name block)) "runbook-grid"))
                    (beg (org-element-contents-begin link))
                    (end (org-element-contents-end link))
                    (status (buffer-substring-no-properties beg end))
                    ((runbook-step-status-p status)))
          (add-face-text-property beg end (org-get-todo-face status)))))))

(org-link-set-parameters "runbook-step" :follow #'runbook--follow-step
                         :activate-func #'runbook--fontify-grid-step)

(provide 'runbook-matrix)
;;; runbook-matrix.el ends here
