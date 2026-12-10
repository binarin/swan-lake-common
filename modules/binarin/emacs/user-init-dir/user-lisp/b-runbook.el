;; -*- lexical-binding: t; -*-

;; Org runbooks (swan-lake-common tools/runbook).  Not turned on for every
;; Org file: a runbook asks for it in its first line,
;;   # -*- mode: org; mode: runbook -*-
;; or M-x runbook-mode turns it on in the current buffer.
(use-package runbook
  :ensure nil
  :commands (runbook-mode runbook-preview runbook-pace))

(provide 'b-runbook)
