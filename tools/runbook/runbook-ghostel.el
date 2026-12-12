;;; runbook-ghostel.el --- Run runbook steps in ghostel terminals -*- lexical-binding: t; -*-

;;; Commentary:

;; The default `runbook-run-function': each run goes through
;; `ghostel-compile' in a fresh interactive terminal in the buffer
;; `runbook-buffer-name', in the window where the preview was, so
;; prompts, PIN entry and key touches work.  A step whose :where is
;; remote runs over TRAMP, in a terminal on that host.  Raw output and
;; the exit status are taken from the terminal's process.  When the run ends the
;; terminal stays, with a footer line and `runbook-terminal-mode'.

;;; Code:

(require 'cl-lib)
(require 'runbook)
(require 'ghostel-compile)

(defun runbook-ghostel--shell-program (shell)
  "Return the absolute file name of SHELL on the Emacs host."
  (or (and (file-name-absolute-p shell) shell)
      (executable-find shell)
      (user-error "No %s on this host" shell)))

;;;###autoload
(defun runbook-ghostel-run (run)
  "Run RUN's command in a fresh interactive ghostel terminal.
The terminal takes the buffer `runbook-buffer-name' and the window that
shows it (see `runbook-display-action').  The command runs in RUN's
directory: on the Emacs host, whatever host the runbook file is on, or,
for a remote directory, over TRAMP on its host, where the connection's
shell runs it."
  (let* ((buffer (get-buffer-create runbook-buffer-name))
         (window (runbook--show-buffer buffer))
         (remote (file-remote-p (runbook-run-directory run))))
    (with-current-buffer buffer
      (setq default-directory (file-name-as-directory (runbook-run-directory run))))
    ;; `ghostel-compile' displays its buffer itself, without an action
    ;; of its own; called from the window that already shows the buffer,
    ;; Emacs keeps it there (or `display-buffer-alist' decides).
    (with-selected-window window
      ;; On a remote host the connection's shell runs the command; ghostel
      ;; takes it from the connection-local variables, which must not be
      ;; let-bound here.
      (cl-progv (unless remote '(shell-file-name shell-command-switch))
          (unless remote (list (runbook-ghostel--shell-program (runbook-run-shell run)) "-c"))
        (runbook-ghostel--compile run)))))

(defun runbook-ghostel--compile (run)
  "Run RUN's command with `ghostel-compile'; return the terminal."
  (let* ((ghostel-compile-buffer-name runbook-buffer-name)
         ;; `ghostel-compile' records its command as `compile-command'
         ;; and offers to save buffers; neither belongs to a step.
         (compile-command compile-command)
         (compilation-ask-about-save t)
         (compilation-save-buffers-predicate #'ignore)
         (compilation-environment (append (runbook-run-environment run)
                                          compilation-environment))
         (terminal (ghostel-compile (runbook-run-command run) t))
         (process (get-buffer-process terminal)))
    (setf (runbook-run-terminal run) terminal
          (runbook-run-send-function run)
          (lambda (string)
            (when (process-live-p process)
              (process-send-string process string))))
    (add-function :before (process-filter process)
                  (lambda (_process output) (runbook-run-receive run output)))
    (add-function :after (process-sentinel process)
                  (lambda (process _event)
                    (when (memq (process-status process) '(exit signal))
                      (runbook-ghostel--finished run process))))
    terminal))

(defun runbook-ghostel--finished (run process)
  "Write the outcome of RUN, whose PROCESS ended, and say so in its terminal."
  (let* ((exit (process-exit-status process))
         (exit (if (eq (process-status process) 'signal) (+ 128 exit) exit)))
    (runbook-run-finish run exit)
    (runbook-terminal-finished run (runbook-run-terminal run))))

(provide 'runbook-ghostel)
;;; runbook-ghostel.el ends here
