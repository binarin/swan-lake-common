;; -*- lexical-binding: t; -*-
(require 'direnv)

(setf direnv-show-paths-in-summary nil)

(defun binarin/direnv--summarise-changes (items)
  (list (cl-remove-if-not (lambda (i) (string= (car i) "PATH")) (car items))))

(advice-add 'direnv--summarise-changes :filter-args #'binarin/direnv--summarise-changes)

;; Upstream checks on every command via `post-command-hook', which goes
;; through TRAMP on each keypress in remote buffers; checking when the
;; window's buffer changes is enough.
(setq direnv--hooks '(before-hack-local-variables-hook after-save-hook))

(defun binarin/direnv--window-changed (_frame)
  (direnv--maybe-update-environment))

(defun binarin/direnv--window-hooks ()
  (dolist (hook '(window-buffer-change-functions window-selection-change-functions))
    (if direnv-mode
        (add-hook hook #'binarin/direnv--window-changed)
      (remove-hook hook #'binarin/direnv--window-changed))))

(add-hook 'direnv-mode-hook #'binarin/direnv--window-hooks)

(direnv-mode t)

(provide 'b-direnv)
