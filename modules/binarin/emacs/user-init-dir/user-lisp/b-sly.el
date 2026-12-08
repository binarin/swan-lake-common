;; -*- lexical-binding: t; -*-
;;; Common Lisp via Sly.  The SBCL comes from the project's dev shell
;;; through direnv; sly-asdf and sly-macrostep add themselves to
;;; `sly-contribs' from their autoloads.

(defvar paredit-mode-map)
(declare-function paredit-mode "paredit")
(declare-function sly-mrepl-return "sly-mrepl")
(declare-function sly-connect "sly")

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

(defun b/cygnus-wm-slynk-port ()
  "Port of the slynk server in cygnus-wm's scripts/nested-river.
CYGNUS_WM_SLYNK_PORT when set and not empty, else 4008, as in the script."
  (let ((port (getenv "CYGNUS_WM_SLYNK_PORT")))
    (cond ((or (null port) (string-empty-p port)) 4008)
          ((string-match-p "\\`[0-9]+\\'" port) (string-to-number port))
          (t (user-error "CYGNUS_WM_SLYNK_PORT is not a port number: %S" port)))))

(defun cygnus-wm-connect ()
  "Connect Sly to the slynk server of cygnus-wm's scripts/nested-river.
The server listens on 127.0.0.1, port `b/cygnus-wm-slynk-port'."
  (interactive)
  (sly-connect "127.0.0.1" (b/cygnus-wm-slynk-port)))

(provide 'b-sly)
