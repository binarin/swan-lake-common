;; -*- lexical-binding: t; -*-
(require 'direnv)
(direnv-mode t)

(setf direnv-show-paths-in-summary nil)

(defun binarin/direnv--summarise-changes (items)
  (list (cl-remove-if-not (lambda (i) (string= (car i) "PATH")) (car items))))

(advice-add 'direnv--summarise-changes :filter-args #'binarin/direnv--summarise-changes)

(defvar binarin/direnv--last-check nil
  "(INPUTS . ACTIVE-DIRECTORY) after the last direnv check.
INPUTS are what `direnv--directory' read.")

;; `direnv--maybe-update-environment' runs on every command, and in a
;; TRAMP buffer its file name calls go through the file name handler
;; on each keypress.  Its result can only change with the buffer's
;; file name, mode or default directory, or when direnv was updated
;; elsewhere.
(defun binarin/direnv--maybe-update-environment (orig)
  (let* ((buffer (window-buffer))
         (base (or (buffer-base-buffer buffer) buffer))
         (key (list (buffer-local-value 'buffer-file-name base)
                    (buffer-local-value 'major-mode base)
                    (buffer-local-value 'default-directory base))))
    (unless (and (equal key (car binarin/direnv--last-check))
                 (equal direnv--active-directory (cdr binarin/direnv--last-check)))
      (funcall orig)
      (setq binarin/direnv--last-check (cons key direnv--active-directory)))))

(advice-add 'direnv--maybe-update-environment :around #'binarin/direnv--maybe-update-environment)

(provide 'b-direnv)
