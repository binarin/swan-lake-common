;;; runbook-matrix-tests.el --- Library calls, ordering and grids -*- lexical-binding: t; -*-

;;; Code:

(require 'runbook-tests)

(defconst runbook-test-library "
* Library :library:
** TODO Recipes are never steps
:PROPERTIES:
:ID: recipe
:END:
#+name: inner
#+begin_src sh
echo \"$label\"
#+end_src
#+name: recipe
#+begin_src sh :var label=\"default label\" :expect contains \"default\"
<<inner>>
#+end_src
")

(defun runbook-test-caller (call &optional properties)
  (concat "* TODO Caller\n:PROPERTIES:\n:ID: caller\n" properties ":END:\n" call "\n"))

(ert-deftest runbook-test-call-argument-precedence-and-provenance ()
  (runbook-test-with-book (concat (runbook-test-caller "#+CALL: recipe()") runbook-test-library)
    (cl-flet ((label () (runbook-test-variable (runbook-resolve-step "caller") "label")))
      (should (equal (plist-get (label) :value) "default label"))
      (should (equal (plist-get (label) :source) "library default"))
      (runbook-test-replace-in-book ":ID: caller" ":ID: caller\n:VAR-label: nearer")
      (should (equal (plist-get (label) :value) "nearer"))
      (should (string-match-p "VAR-label.*Caller" (plist-get (label) :source)))
      (runbook-test-replace-in-book ":VAR-label: nearer" ":VAR-label:")
      (should (plist-get (runbook-resolve-step "caller" nil t) :problems))
      (runbook-test-replace-in-book "recipe()" "recipe(label=\"one, two; $(false)\") :expect contains \"one\"")
      (let* ((resolution (runbook-resolve-step "caller")) (block (car (plist-get resolution :blocks))))
        (should-not (plist-get resolution :problems))
        (should (equal (plist-get (label) :value) "one, two; $(false)"))
        (should (equal (plist-get block :expect) '((contains . "one"))))
        (should (equal (plist-get block :command) "echo \"$label\""))
        (should (equal (plist-get block :noweb) '("inner")))
        (should (member ":expect ← call" (plist-get block :setting-sources)))
        (with-temp-buffer
          (runbook--insert-preview resolution buffer)
          (goto-char (point-min)) (search-forward "calls recipe")
          (should (equal (get-text-property (1- (point)) 'runbook-noweb) "recipe")))))))

(ert-deftest runbook-test-call-sensitive-rebinding ()
  (runbook-test-with-book
      (concat (runbook-test-caller "#+CALL: recipe(label=$fixture)" ":VAR-fixture+sensitive: mock-only\n:EXPECT: contains \"ok\"\n")
              runbook-test-library)
    (let* ((resolution (runbook-resolve-step "caller"))
           (var (runbook-test-variable resolution "label")))
      (should-not (plist-get resolution :problems))
      (should (equal (plist-get var :value) "mock-only"))
      (should (equal (runbook-describe-variable var)
                     "label = •••• ← call argument ← :VAR-fixture+sensitive: on \"Caller\""))
      (with-temp-buffer
        (runbook--insert-preview resolution buffer)
        (should-not (string-search "mock-only" (buffer-string)))))
    (runbook-test-run "caller" "ok mock-only\n" 0)
    (should (equal (runbook-test-block-results "caller" 1) ": ok ••••\n"))
    (let ((log (runbook-test-disk-text (runbook-log-file file "caller"))))
      (should (string-search "#   label=••••" log))
      (should-not (string-search "mock-only" log)))))

(ert-deftest runbook-test-call-either-side-suppresses-output ()
  (dolist (library '(nil t))
    (runbook-test-with-book
        (concat (runbook-test-caller (concat "#+CALL: recipe() :sensitive " (if library "no" "t")))
                (if library (string-replace ":var label=" ":sensitive t :var label=" runbook-test-library)
                  runbook-test-library))
      (runbook-test-run "caller" "default not-to-be-stored\n" 0)
      (should (equal (runbook-test-status "caller") "DONE"))
      (should (string-match-p "not stored" (runbook-test-block-results "caller" 1)))
      (should-not (file-exists-p (runbook-log-file file "caller")))
      (should-not (string-search "not-to-be-stored" (runbook-test-disk-text file))))))

(ert-deftest runbook-test-call-results-stay-at-each-invocation ()
  (runbook-test-with-book
      (concat (runbook-test-caller "#+CALL: recipe(label=first) :expect first\n#+CALL: recipe(label=second) :expect second")
              runbook-test-library)
    (runbook-test-run-blocks "caller" nil '("first\n" . 0) '("second\n" . 0))
    (should (equal (runbook-test-status "caller") "DONE"))
    (should (equal (runbook-test-block-results "caller" 1) ": first\n"))
    (should (equal (runbook-test-block-results "caller" 2) ": second\n"))
    (let ((log (runbook-test-disk-text (runbook-log-file file "caller"))))
      (should (string-search "#   label=first" log))
      (should (string-search "#   label=second" log)))
    (goto-char (point-min)) (search-forward "* Library")
    (should-not (search-forward "#+RESULTS:" nil t))))

(defvar runbook-test-evaluated nil)

(ert-deftest runbook-test-no-babel-evaluation-on-preview-grid-or-ctrl-c ()
  (let ((runbook-test-evaluated nil))
    (cl-letf (((symbol-function 'org-babel-execute-src-block)
               (lambda (&rest _) (setq runbook-test-evaluated t) (error "Babel called")))
              ((symbol-function 'org-babel-ref-resolve)
               (lambda (&rest _) (setq runbook-test-evaluated t) (error "Babel resolver called"))))
      (runbook-test-with-book
          (concat "* Matrix\n:PROPERTIES:\n:MATRIX: t\n:END:\n#+begin: runbook-grid\n#+end:\n"
                  "** Row\n:PROPERTIES:\n:ID: row\n:END:\n**"
                  (runbook-test-caller "#+CALL: recipe(label=(setq runbook-test-evaluated t))")
                  (string-replace "echo \"$label\"" "<<other()>>" runbook-test-library)
                  "#+name: other\n#+begin_src emacs-lisp :eval yes\n(setq runbook-test-evaluated t)\n#+end_src\n"
                  "* A note\n#+CALL: other()\n")
        (should (equal (length (runbook-steps)) 1))
        (goto-char (runbook-find-step "caller")) (search-forward "#+CALL:")
        (save-current-buffer (org-ctrl-c-ctrl-c '(4)))
        (with-current-buffer runbook-buffer-name
          (should (plist-get runbook-preview--resolution :problems))
          (should-error (runbook-preview-run) :type 'user-error))
        (runbook-test-replace-in-book "label=(setq runbook-test-evaluated t)" "label=ok")
        (should (string-match-p "noweb" (car (plist-get (runbook-resolve-step "caller" nil t) :problems))))
        (runbook-test-replace-in-book "<<other()>>" "<<recipe>>")
        (should (string-match-p "Recursive" (car (plist-get (runbook-resolve-step "caller") :problems))))
        (goto-char (point-min)) (search-forward "#+begin: runbook-grid")
        (beginning-of-line) (org-update-dblock)
        (dolist (needle '("#+begin_src emacs-lisp" "#+CALL: other()"))
          (goto-char (point-min)) (search-forward needle)
          (should-error (org-ctrl-c-ctrl-c) :type 'user-error))
        (should-not runbook-test-evaluated)))))

(ert-deftest runbook-test-call-invalid-targets-and-arguments-never-run ()
  (dolist (call '("not-here()" "outside()" "other.org:recipe()" "recipe(extra=1)" "recipe(label=$missing)"
                  "recipe(label=other())" "recipe(label=1,label=2)" "recipe(label=\"broken)" "recipe(garbage)"))
    (runbook-test-with-book
        (concat (runbook-test-caller (concat "#+CALL: " call))
                "* Note\n#+name: outside\n#+begin_src sh\ntrue\n#+end_src\n" runbook-test-library)
      (let ((resolution (runbook-resolve-step "caller" nil t)))
        (should (plist-get resolution :problems))
        (should-error (runbook--start (current-buffer) resolution) :type 'user-error)))))

(defconst runbook-test-sparse-matrix "\
* Phase
:PROPERTIES:
:MATRIX: t
:END:
#+begin: runbook-grid
#+end:
** DONE Same title
:PROPERTIES:
:ID: row-a
:END:
*** TODO First
:PROPERTIES:
:ID: a-first
:END:
#+CALL: recipe()
*** FAIL Second
:PROPERTIES:
:ID: a-second
:END:
#+CALL: recipe()
** TODO Same title
:PROPERTIES:
:ID: row-b
:END:
*** TODO Second
:PROPERTIES:
:ID: b-second
:END:
#+CALL: recipe()
*** TODO Third
:PROPERTIES:
:ID: b-third
:END:
#+CALL: recipe()
* TODO Later
:PROPERTIES:
:ID: later
:END:
#+begin_src sh
true
#+end_src
")

(ert-deftest runbook-test-matrix-order-independent-rows-and-barrier ()
  (runbook-test-with-book (concat runbook-test-sparse-matrix runbook-test-library)
    (should (equal (plist-get (runbook-resolve-step "a-second") :blocked-by) '("a-first (TODO)")))
    (should-not (plist-get (runbook-resolve-step "b-second") :problems))
    (should (equal (plist-get (runbook-resolve-step "b-third") :blocked-by) '("b-second (TODO)")))
    (let ((override (runbook-resolve-step "later" nil t)))
      (should-not (plist-get override :problems))
      (with-temp-buffer
        (runbook--insert-preview override buffer)
        (should (string-search "OUT OF ORDER: runs before unfinished a-first (TODO), a-second (FAIL), b-second (TODO), b-third (TODO)"
                               (buffer-string)))))
    (runbook-test-done "a-first" "b-second" "b-third")
    (should (equal (plist-get (runbook-resolve-step "later") :blocked-by) '("a-second (FAIL)")))
    (goto-char (runbook-find-step "a-second")) (org-todo "CNCL")
    (should-not (plist-get (runbook-resolve-step "later") :problems))))

(ert-deftest runbook-test-matrix-grid-authored-shape-state-and-exact-jump ()
  (runbook-test-with-book (concat runbook-test-sparse-matrix runbook-test-library)
    (goto-char (point-min)) (search-forward "#+begin: runbook-grid") (forward-line)
    (should (equal (org-table-to-lisp)
                   '(("Row" "First" "Second" "Third") hline
                     ("Same title" "[[runbook-step:a-first][TODO]]" "[[runbook-step:a-second][FAIL]]" "—")
                     ("Same title" "—" "[[runbook-step:b-second][TODO]]" "[[runbook-step:b-third][TODO]]"))))
    (goto-char (point-min)) (search-forward "runbook-step:b-second")
    (org-open-at-point)
    (should (= (point) (runbook-find-step "b-second")))
    (should-not (runbook-test-property "b-second" "ATTEMPTS"))
    (org-todo "DONE")
    (should (string-search "[[runbook-step:b-second][DONE]]" (buffer-string)))
    (runbook-test-replace-in-book "*** DONE Second" "*** FAIL Second")
    (should (string-search "[[runbook-step:b-second][FAIL]]" (runbook-test-disk-text file)))))

(ert-deftest runbook-test-matrix-grid-fontifies-clickable-status-labels ()
  ;; Exercise Org's link fontification, including a face customized by the user.
  (let ((org-todo-keyword-faces '(("FAIL" . (:inherit error :inverse-video t)))))
    (runbook-test-with-book (concat runbook-test-sparse-matrix "\nSee [[runbook-step:a-first][TODO]].\n")
      (cl-labels ((visit-cell (status)
                    (goto-char (point-min))
                    (search-forward "[[runbook-step:a-first][")
                    (font-lock-ensure)
                    (should (looking-at-p status))
                    (should (equal (car (get-text-property (point) 'face)) (org-get-todo-face status)))
                    (should (eq (get-text-property (point) 'mouse-face) 'highlight))
                    (should (eq (lookup-key (get-text-property (point) 'keymap) [mouse-2])
                                'org-open-at-mouse))
                    (org-open-at-point)
                    (should (= (point) (runbook-find-step "a-first")))))
        (visit-cell "TODO")
        (dolist (state '("NEXT" "AGNT" "CNCL" "FAIL" "DONE"))
          (org-todo state)
          (visit-cell state))
        (goto-char (point-min)) (search-forward "—")
        (should-not (get-text-property (1- (point)) 'mouse-face))
        (should-not (get-text-property (1- (point)) 'help-echo))
        (search-forward "See [[runbook-step:a-first][")
        (should (eq (get-text-property (point) 'face) 'org-link))
        (save-buffer)
        (kill-buffer buffer)
        (with-current-buffer (setq buffer (find-file-noselect file))
          (runbook-mode 1)
          (visit-cell "DONE"))))))

(ert-deftest runbook-test-matrix-row-validation ()
  (runbook-test-with-book (concat runbook-test-sparse-matrix runbook-test-library)
    (cl-flet ((reasons (id) (string-join (plist-get (runbook-resolve-step id nil t) :problems) " ")))
      (runbook-test-replace-in-book "*** FAIL Second" "*** FAIL First")
      (should (string-search "row row-a: duplicate step title \"First\"" (reasons "a-first")))
      (should (string-search "! row row-a: duplicate step title \"First\"" (buffer-string)))
      (runbook-test-replace-in-book "*** FAIL First" "*** FAIL Second")
      (runbook-test-replace-in-book ":ID: row-b" ":ID: row-a")
      (should (string-search "duplicate row :ID: row-a" (reasons "a-first")))
      (runbook-test-replace-in-book "\n:ID: row-a\n" "\n:ID: ../escape\n")
      (should (string-search "stable :ID: slug" (reasons "a-first")))
      (runbook-test-replace-in-book ":ID: ../escape\n" "")
      (should (string-search "stable :ID: slug" (reasons "a-first"))))))

(ert-deftest runbook-test-empty-matrix-row-holds-barrier-not-peers ()
  (runbook-test-with-book
      (concat (string-replace "** DONE Same title" "** Empty\n:PROPERTIES:\n:ID: empty\n:END:\n** DONE Same title" runbook-test-sparse-matrix)
              runbook-test-library)
    (should-not (plist-get (runbook-resolve-step "a-first") :problems))
    (runbook-test-done "a-first" "a-second" "b-second" "b-third")
    (should (equal (plist-get (runbook-resolve-step "later") :problems) '("empty row empty")))
    (should (string-search "! empty row empty" (buffer-string)))))

(ert-deftest runbook-test-row-generated-variables-and-remote-restriction ()
  (runbook-test-with-book
      (concat runbook-test-sparse-matrix (string-replace "echo \"$label\"" "echo \"$sl_row $sl_tmp\"" runbook-test-library))
    (cl-flet ((value (id name) (plist-get (runbook-test-variable (runbook-resolve-step id nil t) name) :value)))
      (should (equal (value "a-first" "sl_row") "row-a"))
      (should (equal (value "a-first" "sl_tmp") (value "a-second" "sl_tmp")))
      (should-not (equal (value "a-first" "sl_tmp") (value "b-third" "sl_tmp")))
      (runbook-test-replace-in-book ":ID: row-a" ":ID: row-a\n:WHERE: host:/tmp")
      (should (string-search "sl_tmp is on the Emacs host" (car (plist-get (runbook-resolve-step "a-first" nil t) :problems)))))))

(ert-deftest runbook-test-library-link-jumps-to-source-not-call ()
  (runbook-test-with-book (concat (runbook-test-caller "#+CALL: recipe()") runbook-test-library)
    (goto-char (runbook-find-step "caller")) (search-forward "#+CALL:")
    (save-current-buffer (org-ctrl-c-ctrl-c))
    (with-current-buffer runbook-buffer-name
      (goto-char (point-min)) (search-forward "calls reci") (runbook-preview-run)
      (should (eq (current-buffer) buffer))
      (should (looking-at-p "#\\+begin_src sh :var label")))
    (should-not (runbook-test-property "caller" "ATTEMPTS"))))

(ert-deftest runbook-test-affiliated-call-headers-cannot-expose-output ()
  (runbook-test-with-book
      (concat (runbook-test-caller "#+header: :sensitive t\n#+CALL: recipe() :sensitive no") runbook-test-library)
    (runbook-test-run "caller" "default mock value\n" 0)
    (should-not (file-exists-p (runbook-log-file file "caller")))
    (should (string-match-p "not stored" (runbook-test-block-results "caller" 1)))))

(ert-deftest runbook-test-two-grids-refresh-without-running-other-dblocks ()
  (runbook-test-with-book
      (concat "#+begin: unrelated\nuntouched\n#+end:\n" runbook-test-sparse-matrix
              "* Next phase\n:PROPERTIES:\n:MATRIX: t\n:END:\n#+begin: runbook-grid\n#+end:\n"
              "** Only row\n:PROPERTIES:\n:ID: row-c\n:END:\n*** TODO Last\n:PROPERTIES:\n:ID: last\n:END:\n#+CALL: recipe()\n"
              runbook-test-library)
    (should (string-search "| Only row | [[runbook-step:last][TODO]] |" (buffer-string)))
    (cl-letf (((symbol-function 'org-dblock-write:unrelated) (lambda (_) (ert-fail "unrelated writer ran")))
              ((symbol-function 'runbook--resolve-block) (lambda (&rest _) (ert-fail "grid resolved code"))))
      (goto-char (point-min)) (search-forward "*** TODO First") (replace-match "*** DONE A longer title")
      (run-hooks 'post-command-hook)
      (should (string-search "| A longer title | Second | Third |" (buffer-string)))
      (should (string-search "| Only row | [[runbook-step:last][TODO]] |" (buffer-string)))
      (should (string-search "#+begin: unrelated\nuntouched\n#+end:" (buffer-string))))))

(ert-deftest runbook-test-call-rebound-generated-tmp-created-only-at-run ()
  (runbook-test-with-book
      (concat (string-replace "recipe()" "recipe(label=$sl_tmp)" runbook-test-sparse-matrix) runbook-test-library)
    (let ((tmp (plist-get (runbook-test-variable (runbook-resolve-step "a-first") "label") :value)))
      (should (string-suffix-p "/row-a/" tmp))
      (should-not (file-exists-p tmp))
      (runbook-test-run "a-first" "default\n" 0)
      (should (file-directory-p tmp)))))

(ert-deftest runbook-test-grid-follows-successive-disk-edits ()
  (runbook-test-with-book (concat runbook-test-sparse-matrix runbook-test-library)
    (dolist (state '("NEXT" "DONE"))
      (with-temp-file file
        (insert (string-replace "*** TODO First" (concat "*** " state " First") runbook-test-sparse-matrix)
                runbook-test-library))
      (revert-buffer t t t)
      (should (string-search (format "[[runbook-step:a-first][%s]]" state) (buffer-string)))
      (should-not (buffer-modified-p)))))

(provide 'runbook-matrix-tests)
;;; runbook-matrix-tests.el ends here
