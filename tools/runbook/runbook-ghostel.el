;;; runbook-ghostel.el --- Run runbook steps in ghostel terminals -*- lexical-binding: t; -*-

;;; Commentary:

;; The default `runbook-run-function': each run goes through
;; `ghostel-compile' in a fresh interactive terminal in the buffer
;; `runbook-buffer-name', in the window where the preview was, so
;; prompts, PIN entry and key touches work.  Raw output and the exit
;; status are taken from the terminal's process.  When the run ends the
;; terminal stays, with a footer line and `runbook-terminal-mode'.

;;; Code:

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
shows it (see `runbook-display-action').  The command always runs on the
Emacs host, whatever host the runbook file is on."
  (when (file-remote-p (runbook-run-directory run))
    (error "Refusing to run step %s in a remote directory" (runbook-run-id run)))
  (let* ((buffer (get-buffer-create runbook-buffer-name))
         (window (runbook--show-buffer buffer)))
    (with-current-buffer buffer
      (setq default-directory (file-name-as-directory (runbook-run-directory run))))
    ;; `ghostel-compile' displays its buffer itself, without an action
    ;; of its own; called from the window that already shows the buffer,
    ;; Emacs keeps it there (or `display-buffer-alist' decides).
    (with-selected-window window
      (let* ((shell-file-name (runbook-ghostel--shell-program (runbook-run-shell run)))
             (shell-command-switch "-c")
             (ghostel-compile-buffer-name runbook-buffer-name)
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
        terminal))))

(defun runbook-ghostel--finished (run process)
  "Write the outcome of RUN, whose PROCESS ended, and say so in its terminal."
  (let* ((exit (process-exit-status process))
         (exit (if (eq (process-status process) 'signal) (+ 128 exit) exit)))
    (runbook-run-finish run exit)
    (runbook-terminal-finished run (runbook-run-terminal run))))

(provide 'runbook-ghostel)
;;; runbook-ghostel.el ends here
