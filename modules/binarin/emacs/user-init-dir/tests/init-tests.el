;; -*- lexical-binding: t; -*-

;; Tests that need the whole configuration: the user-init-dir build's check
;; (modules/binarin/emacs/default.nix) loads init.el before this file.

(require 'ert)
(require 'org)

(defvar runbook-mode)
(defvar runbook-buffer-name)

(defconst init-test-runbook-demo
  (expand-file-name "../../../../tools/runbook/examples/demo.org" user-emacs-directory)
  "The example runbook in this checkout.")

(ert-deftest init-test-runbook-demo-preview-shows-expanded-command ()
  "With the whole configuration, C-c C-c on the demo's noweb step previews
the command with its reference expanded."
  (let* ((dir (make-temp-file "init-test-runbook-" t))
         (file (expand-file-name "demo.org" dir)))
    (unwind-protect
        (progn
          (copy-file init-test-runbook-demo file)
          (with-current-buffer (find-file-noselect file)
            (unwind-protect
                (progn
                  (should runbook-mode)
                  (should (member "FAIL" org-todo-keywords-1))
                  (goto-char (point-min))
                  (search-forward "<<report-host>>")
                  (switch-to-buffer (current-buffer))
                  ;; C-c C-c goes to the preview, not to Babel; shown on
                  ;; this frame, the preview gets the focus.
                  (save-current-buffer (org-ctrl-c-ctrl-c))
                  (should (eq (window-buffer (selected-window))
                              (get-buffer runbook-buffer-name)))
                  (with-current-buffer runbook-buffer-name
                    (let ((text (buffer-string)))
                      (should (string-match-p
                               (concat "^    "
                                       (regexp-quote "printf 'running on %s in %s\\n' \"$(uname -n)\" \"$PWD\"")
                                       "$")
                               text))
                      (should (string-match-p
                               "^      expanded  from <<report-host>> (Library, line [0-9]+)$"
                               text)))))
              (set-buffer-modified-p nil)
              (kill-buffer))))
      (when (get-buffer runbook-buffer-name)
        (kill-buffer runbook-buffer-name))
      (delete-directory dir t))))

(ert-deftest init-test-org-fail-keyword-face ()
  "Failed runbook steps have a face of their own, not TODO's."
  (require 'b-org)
  (let ((fail (cdr (assoc "FAIL" org-todo-keyword-faces)))
        (todo (cdr (assoc "TODO" org-todo-keyword-faces))))
    (should fail)
    (should-not (equal fail todo))))

(ert-deftest init-test-org-new-tag-face ()
  "Runbook steps tagged :new: stand out."
  (require 'b-org)
  (should (assoc "new" org-tag-faces)))
