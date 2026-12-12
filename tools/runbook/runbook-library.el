;;; runbook-library.el --- Data-only same-file block calls -*- lexical-binding: t; -*-

;;; Code:

(require 'org-element)
(require 'ob-core)
(require 'ob-ref)
(require 'runbook-matrix)

(declare-function runbook--inherited-property "runbook")
(declare-function runbook--describe-property "runbook")
(declare-function runbook--flag-true-p "runbook")
(defvar runbook--generated-variables)

(defun runbook--named-source (name)
  "Return the unique source block NAME in this buffer, never a Babel reference."
  (unless (and (stringp name) (string-match-p "\\`[^][():[:space:]]+\\'" name))
    (user-error "Expected a same-file block name"))
  (org-with-wide-buffer
   (goto-char (point-min))
   (let ((case-fold-search t) found)
     (while (re-search-forward (org-babel-named-data-regexp-for-name name) nil t)
       (let ((element (org-element-at-point)))
         (when (and (eq (org-element-type element) 'src-block)
                    (< (line-beginning-position) (org-element-post-affiliated element))
                    (equal name (org-element-property :name element)))
           (when found (user-error "Ambiguous named block %s" name))
           (setq found element))))
     (or found (user-error "No named block %s in this file" name)))))

(defun runbook--expand-body (body &optional ancestors no-prefix)
  "Expand named source text only.  Never call Babel's reference resolver."
  (replace-regexp-in-string
   (concat "\\(.*?\\)" (org-babel-noweb-wrap))
   (lambda (match)
     (save-match-data
       (let* ((prefix (match-string 1 match)) (name (match-string 2 match))
              (block (runbook--named-source name)))
         (when (member name ancestors) (user-error "Recursive noweb reference %s" name))
         (let ((expanded (runbook--expand-body (org-babel--normalize-body block)
                                               (cons name ancestors) no-prefix)))
           (concat prefix (if no-prefix expanded (string-replace "\n" (concat "\n" prefix) expanded)))))))
   body t t))

(defun runbook--source-params (element)
  "Read effective header arguments without processing values or references."
  (let* ((lang (org-element-property :language element))
         (defaults (intern-soft (concat "org-babel-default-header-args:" lang))))
    ;; Most specific first for `assq'.  Keep repeated :var declarations.
    (apply #'append
           (reverse (append (list org-babel-default-header-args
                                  (and defaults (boundp defaults) (symbol-value defaults)))
                            (org-with-point-at (org-element-begin element)
                              (org-babel-params-from-properties lang t))
                            (mapcar (lambda (s) (org-babel-parse-header-arguments s t))
                                    (cons (org-element-property :parameters element)
                                          (org-element-property :header element))))))))

(defun runbook--bindings (assignments)
  "Parse ASSIGNMENTS as data: name=literal or name=$slot.
Return (NAME :literal STRING) or (NAME :reference NAME) entries."
  (let ((case-fold-search nil) bindings)
    (dolist (assignment assignments)
      (unless (and (stringp assignment)
                   (string-match "\\`\\([a-z_][a-z0-9_]*\\)[ \t]*=[ \t]*\\(.*\\)\\'" assignment))
        (user-error "Call arguments need name=value assignments"))
      (let ((name (match-string 1 assignment)) (value (match-string 2 assignment)))
        (when (or (member name runbook--generated-variables) (assoc name bindings))
          (user-error "Duplicate or reserved call parameter %s" name))
        (push (cons name
                    (cond
                     ((string-match "\\`\\$\\(?:{\\([a-z_][a-z0-9_]*\\)}\\|\\([a-z_][a-z0-9_]*\\)\\)\\'" value)
                      (list :reference (or (match-string 1 value) (match-string 2 value))))
                     ((string-prefix-p "\"" value)
                      (pcase-let ((`(,literal . ,end) (read-from-string value)))
                        (unless (and (stringp literal) (= end (length value)))
                          (user-error "Invalid string for %s" name))
                        (list :literal (substring-no-properties literal))))
                     ((string-match-p "\\`[-a-zA-Z0-9_./:+]+\\'" value) (list :literal value))
                     (t (user-error "Use a quoted literal or $variable for %s" name))))
              bindings)))
    (nreverse bindings)))

(defun runbook--sensitive-params-p (params)
  ;; An inner override cannot opt back in to storing sensitive output.
  (cl-some (pcase-lambda (`(,key . ,value))
             (and (eq key :sensitive) (runbook--flag-true-p value))) params))

(defun runbook--setting-source (key caller library)
  "Describe who supplied KEY on this call."
  (cond ((and (eq key :sensitive) (runbook--sensitive-params-p library))
         (if (runbook--sensitive-params-p caller) "call and library" "library"))
        ((assq key caller) "call")
        ((assq key library) "library")
        ((when-let* ((property (cdr (assq key '((:where . "WHERE") (:runner . "RUNNER")))))
                     (setting (runbook--inherited-property (point) property)))
           (runbook--describe-property property (car setting) (cdr setting))))
        (t "runner default")))

(defun runbook--call-spec (call)
  "Read CALL's source, settings and named arguments, without Babel execution."
  (let* ((name (org-element-property :call call))
         (source (runbook--named-source name))
         (lib (runbook--source-params source))
         (args (org-element-property :arguments call))
         (defaults (runbook--bindings (cl-loop for (key . value) in lib when (eq key :var) collect value)))
         (explicit (and args (runbook--bindings (org-babel-ref-split-args args))))
         (end (org-element-property :end-header call))
         (inside (org-element-property :inside-header call))
         (step-params (cl-loop for (key property) in '((:expect "EXPECT") (:sensitive "SENSITIVE"))
                               for value = (org-entry-get nil property)
                               when value collect (cons key value)))
         (caller (append (org-babel-parse-header-arguments end t)
                         (org-babel-parse-header-arguments inside t)
                         (cl-loop for header in (org-element-property :header call)
                                  append (org-babel-parse-header-arguments header t))
                         step-params
                         (apply #'append (reverse (org-babel-params-from-properties
                                                   (org-element-property :language source) t)))))
         (settings (append caller lib)))
    (unless (org-with-point-at (org-element-begin source) (runbook--in-library-p))
      (user-error "Block %s is not under a :library: heading" name))
    (unless (and (string-prefix-p (concat name (if inside (concat "[" inside "]") "")
                                          "(" (or args "") ")")
                                  (org-element-property :value call))
                 (or (not end) (string-prefix-p ":" end)))
      (user-error "Malformed call to %s" name))
    (when (assq :var caller) (user-error "Pass named arguments inside the call parentheses"))
    (dolist (arg explicit)
      (unless (assoc (car arg) defaults) (user-error "Unknown parameter %s of %s" (car arg) name)))
    (list :source source :name name :params settings
          :sources (cl-loop for key in '(:where :runner :errexit :expect :extract :sensitive)
                            collect (format "%s ← %s" key (runbook--setting-source key caller lib)))
          :sensitive (or (runbook--sensitive-params-p caller) (runbook--sensitive-params-p lib))
          :defaults defaults :explicit explicit)))

(provide 'runbook-library)
;;; runbook-library.el ends here
