;; -*- lexical-binding: t; -*-
;;; Common Lisp via Sly.  The SBCL comes from the project's dev shell
;;; through direnv; sly-asdf and sly-macrostep add themselves to
;;; `sly-contribs' from their autoloads.

(defvar paredit-mode-map)
(declare-function paredit-mode "paredit")
(declare-function sly-mrepl-return "sly-mrepl")

(defun b/sly-mrepl-paredit ()
  "Enable `paredit-mode' in the Sly mREPL, with RET still sending input.
The paredit setup in b-prog-modes binds RET to `paredit-newline' in
`paredit-mode-map', and minor-mode maps shadow the mREPL's own RET."
  (paredit-mode 1)
  (let ((map (make-sparse-keymap)))
    (set-keymap-parent map paredit-mode-map)
    (keymap-set map "RET" #'sly-mrepl-return)
    (setf (alist-get 'paredit-mode minor-mode-overriding-map-alist) map)))

(use-package sly
  :ensure t
  :defer t
  :hook (sly-mrepl-mode . b/sly-mrepl-paredit)
  :custom
  ((inferior-lisp-program "sbcl")))

(provide 'b-sly)
