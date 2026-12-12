;; -*- lexical-binding: t; -*-
(require 'l-windows)

;; Org runbooks (swan-lake-common tools/runbook).  Not turned on for every
;; Org file: a runbook asks for it in its first line,
;;   # -*- mode: org; mode: runbook -*-
;; or M-x runbook-mode turns it on in the current buffer.
(use-package runbook
  :ensure nil
  :commands (runbook-mode runbook-preview runbook-pace runbook-clean-tmp))

;; *runbook* (a step's preview, then its terminal) goes where *compilation*
;; goes (b-compilation.el): the window already showing it on a visible
;; frame, else the dedicated output frame; without one, runbook's own
;; action shows it on the selected frame.
(setf (alist-get (rx bos "*runbook*" eos) display-buffer-alist nil nil #'equal)
      '((display-buffer-reuse-window b/display-buffer-use-dedicated-frame)
        (reusable-frames . visible)))

(provide 'b-runbook)
