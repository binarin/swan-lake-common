;;; runbook-ghostel.el --- Run runbook steps in ghostel terminals -*- lexical-binding: t; -*-

;;; Commentary:

;; The default `runbook-run-function': each step runs through
;; `ghostel-compile' in a fresh interactive terminal shown in a side
;; window, so prompts, PIN entry and key touches work.  Raw output and
;; the exit status are taken from the terminal's process.  When every
;; block of the run passed the terminal closes; otherwise it stays until
;; `q'.

;;; Code:

(require 'runbook)
(require 'ghostel-compile)

(defcustom runbook-ghostel-display-action
  '((display-buffer-in-side-window)
    (side . bottom)
    (slot . 0)
    (window-height . 0.35))
  "How the terminal of a running step is displayed."
  :type 'sexp
  :group 'runbook)

(defun runbook-ghostel--shell-program (shell)
  "Return the absolute file name of SHELL on the Emacs host."
  (or (and (file-name-absolute-p shell) shell)
      (executable-find shell)
      (user-error "No %s on this host" shell)))

;;;###autoload
(defun runbook-ghostel-run (run)
  "Run RUN's command in a fresh interactive ghostel terminal.
The command always runs on the Emacs host, whatever host the runbook
file is on."
  (when (file-remote-p (runbook-run-directory run))
    (error "Refusing to run step %s in a remote directory" (runbook-run-id run)))
  (let* ((default-directory (file-name-as-directory (runbook-run-directory run)))
         (shell-file-name (runbook-ghostel--shell-program (runbook-run-shell run)))
         (shell-command-switch "-c")
         (ghostel-compile-buffer-name (format "*runbook %s*" (runbook-run-id run)))
         ;; `ghostel-compile' records its command as `compile-command' and
         ;; offers to save buffers; neither belongs to a runbook step.
         (compile-command compile-command)
         (compilation-ask-about-save t)
         (compilation-save-buffers-predicate #'ignore)
         (compilation-environment (append (runbook-run-environment run)
                                          compilation-environment))
         (display-buffer-overriding-action runbook-ghostel-display-action)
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
    (when-let* ((window (get-buffer-window terminal)))
      (select-window window))
    terminal))

(defun runbook-ghostel--finished (run process)
  "Write the outcome of RUN, whose PROCESS ended; close a passed run's terminal."
  (let* ((exit (process-exit-status process))
         (exit (if (eq (process-status process) 'signal) (+ 128 exit) exit))
         (status (runbook-run-finish run exit))
         (terminal (runbook-run-terminal run)))
    (when (and (equal status "DONE") (buffer-live-p terminal))
      (if-let* ((window (get-buffer-window terminal t)))
          (quit-window t window)
        (kill-buffer terminal)))
    (when-let* ((runbook (runbook-run-buffer run))
                (window (and (buffer-live-p runbook) (get-buffer-window runbook))))
      (when (equal status "DONE")
        (select-window window)))))

(provide 'runbook-ghostel)
;;; runbook-ghostel.el ends here
