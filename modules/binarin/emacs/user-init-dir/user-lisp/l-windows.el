;; -*- lexical-binding: t; -*-

(require 'cl-lib)

(declare-function niri-rpc-connected-p "niri-rpc")
(declare-function niri-frame-niri-id "niri-frame")
(declare-function niri-rpc-focus-window "niri-rpc")
(declare-function niri-rpc-window-by-id "niri-rpc" (id))
(declare-function niri-rpc-window-workspace-id "niri-rpc" (window))
(declare-function niri-rpc-workspace-by-id "niri-rpc" (id))
(declare-function niri-rpc-workspace-name "niri-rpc" (workspace))
(declare-function niri-rpc-workspace-is-active "niri-rpc" (workspace))
(defvar niri-frame-visible-inhibit) ; defined in niri-frame-visible.el

;;;###autoload
(defun b/dedicated-frame-p (frame)
  (frame-parameter frame 'b/dedicated-frame))

(defun b/another-toplevel-frame-p (frame)
  "Return non-nil if FRAME has a usable sibling it can fall back to.

Mirrors the other-frame test inside `handle-delete-frame' (a
visible, non-child frame with no `delete-before' parameter, other
than FRAME), but evaluates visibility with the niri-awareness
override on `frame-visible-p' disabled.

`track-niri-frame-visibility-mode' advises `frame-visible-p' to
report frames on inactive niri workspaces as invisible.  Left in
place, that advice would make `handle-delete-frame' believe no
other frame exists when the only siblings live on other
workspaces — so closing the last frame on the active workspace
would be escalated to `save-buffers-kill-emacs' (and then vetoed
by `emacs-lock-mode', stranding the frame).  Binding
`niri-frame-visible-inhibit' for this scan restores the intended
meaning: any live sibling, on any workspace, counts."
  (let ((niri-frame-visible-inhibit t))
    (catch 'other-frame
      (dolist (other (frame-list))
        (when (and (not (eq other frame))
                   (frame-visible-p other)
                   (not (frame-parent other))
                   (not (frame-parameter other 'delete-before)))
          (throw 'other-frame t))))))

(defun b/handle-delete-frame-1 (frame)
  "Decide what a WM close of FRAME should do.
If FRAME has a sibling it can fall back to (per
`b/another-toplevel-frame-p'), delete just FRAME; otherwise signal
Emacs to quit via `save-buffers-kill-emacs'.

This is the routing core factored out of the
`b/handle-delete-frame-around' advice so it can be tested without
constructing a real input event."
  (if (b/another-toplevel-frame-p frame)
      (delete-frame frame t)
    (save-buffers-kill-emacs)))

;;;###autoload
(defun b/handle-delete-frame-around (_orig event &rest _args)
  "Around advice for `handle-delete-frame'.

ORIG is the original `handle-delete-frame'; EVENT is the
`delete-frame' event from the window system.  Routes the close
through `b/handle-delete-frame-1', which uses niri-unaware
visibility so siblings on other workspaces keep a close from
being escalated to a full Emacs quit."
  (b/handle-delete-frame-1 (posn-window (event-start event))))

;;;###autoload
(defun b/maybe-install-handle-delete-frame-advice ()
  "Install the niri-aware `handle-delete-frame' advice, once.
Idempotent; safe to call from an idle timer after the niri frame
visibility mode may have been enabled."
  (unless (advice-member-p #'b/handle-delete-frame-around
                           'handle-delete-frame)
    (advice-add 'handle-delete-frame :around
                #'b/handle-delete-frame-around)))

(b/maybe-install-handle-delete-frame-advice)

;;; Projects of frames, from niri workspace names

(defun b/workspace-name-project (name)
  "Return the project part of niri workspace NAME, or nil.
Workspaces are named `PROJECT/n' (e.g. \"swan-lake/3\"); a NAME
without a `/' (or without a name at all) has no project."
  (when (and (stringp name)
             (string-match (rx bos (group (+ (not "/"))) "/") name))
    (match-string 1 name)))

(defun b/niri-frames-available-p ()
  "Return non-nil when niri frame tracking is loaded and connected.
`niri-frame' is loaded by `track-niri-frame-visibility-mode'
\(see init.el); outside niri it is never loaded."
  (and (featurep 'niri-frame)
       (niri-rpc-connected-p)))

(defun b/frame-niri-workspace (frame)
  "Return the `niri-rpc-workspace' holding FRAME's niri window, or nil."
  (when (b/niri-frames-available-p)
    (when-let* ((window-id (niri-frame-niri-id frame))
                (window (niri-rpc-window-by-id window-id))
                (workspace-id (niri-rpc-window-workspace-id window)))
      (niri-rpc-workspace-by-id workspace-id))))

(defun b/frame-project (frame)
  "Return the project of FRAME: its niri workspace name before the `/'.
nil outside niri, for frames not (yet) mapped to a niri window, and
when the workspace name has no `/'."
  (when-let* ((workspace (b/frame-niri-workspace frame)))
    (b/workspace-name-project (niri-rpc-workspace-name workspace))))

(defun b/frame-on-active-workspace-p (frame)
  "Return non-nil if FRAME is on the active (shown) workspace of its output."
  (when-let* ((workspace (b/frame-niri-workspace frame)))
    (niri-rpc-workspace-is-active workspace)))

;;; Frame selection tracking

(defvar b/frame-selection-order nil
  "Top-level frames, most recently selected first.
Maintained by `b/track-frame-selection'.")

(defvar b/last-non-dedicated-frame nil
  "The last selected frame without the `b/dedicated-frame' flag.
Used by `b/display-buffer-from-dedicated-frame' to redirect display
from the flagged frame to the frame the user was last working in.")

(defvar b/project-output-frames (make-hash-table :test #'equal)
  "Project name -> frame that last received the project's output.
Set by `b/display-buffer-use-dedicated-frame' when it routes a
buffer to another frame of the selected frame's project.  That
frame acts as the project's dedicated frame until output is routed
elsewhere.")

(defvar b/project-last-non-dedicated-frames (make-hash-table :test #'equal)
  "Project name -> the project's last selected frame other than its output frame.
Used by `b/display-buffer-from-dedicated-frame' to go back from the
project's output frame (see `b/project-output-frames') to the frame
the user was working in.")

(defun b/frame-trackable-p (frame)
  "Return non-nil if FRAME is a live top-level frame with its own windows.
Child frames and minibuffer-only frames are ignored by the
selection tracking and never chosen as a display target."
  (and (frame-live-p frame)
       (not (frame-parent frame))
       (not (eq (frame-parameter frame 'minibuffer) 'only))))

(defun b/track-frame-selection (&optional _frame)
  "Record the selected frame in the selection tracking state.
Updates `b/frame-selection-order', `b/last-non-dedicated-frame' and,
for frames with a project, `b/project-last-non-dedicated-frames'
\(unless the frame is its project's output frame).

Runs from the default value of `window-selection-change-functions',
which passes the frame whose selection changed; the frame selected
now is what matters, so the argument is ignored."
  (let ((frame (selected-frame)))
    (when (b/frame-trackable-p frame)
      (setq b/frame-selection-order
            (cons frame (cl-remove-if (lambda (f)
                                        (or (eq f frame)
                                            (not (frame-live-p f))))
                                      b/frame-selection-order)))
      (unless (b/dedicated-frame-p frame)
        (setq b/last-non-dedicated-frame frame)
        (when-let* ((project (b/frame-project frame))
                    (_ (not (eq frame (gethash project b/project-output-frames)))))
          (puthash project frame b/project-last-non-dedicated-frames))))))

(add-hook 'window-selection-change-functions #'b/track-frame-selection)

(defun b/frames-by-recency ()
  "Return `frame-list', most recently selected frames first.
Frames never seen by `b/track-frame-selection' follow in
`frame-list' order."
  (let ((frames (frame-list)))
    (append (cl-remove-if-not (lambda (f) (memq f frames))
                              b/frame-selection-order)
            (cl-remove-if (lambda (f) (memq f b/frame-selection-order))
                          frames))))

(defun b/project-frame-candidates (project exclude)
  "Return the frames of PROJECT on an active niri workspace, except EXCLUDE.
Most recently selected first (see `b/frames-by-recency'), so with
three or more screens the frame the user selected last wins."
  (cl-remove-if-not
   (lambda (f)
     (and (not (eq f exclude))
          (b/frame-trackable-p f)
          (equal (b/frame-project f) project)
          (b/frame-on-active-workspace-p f)))
   (b/frames-by-recency)))

;;; Display in the dedicated frame

(defun b/display-buffer-in-frame (buffer alist frame)
  "Display BUFFER in FRAME as its only window, without raising FRAME.
Return the window used, or nil."
  (when-let* ((window (display-buffer-use-some-frame
                       buffer
                       (cl-list* '(inhibit-switch-frame . t)
                                 `(frame-predicate . ,(lambda (f) (eq f frame)))
                                 alist))))
    (delete-other-windows window)
    window))

;;;###autoload
(defun b/display-buffer-use-dedicated-frame (buffer alist)
  "Display BUFFER in the dedicated frame; a `display-buffer' action.
The frame flagged by `b/make-frame-dedicated' wins.  Otherwise, when
the selected frame has a project (see `b/frame-project'), use the
most recently selected other frame of that project on an active niri
workspace, and remember the pair in `b/project-output-frames' and
`b/project-last-non-dedicated-frames'.  Return nil (so display falls
through to the selected frame) when there is no such frame."
  (if-let* ((flagged (cl-find-if #'b/dedicated-frame-p (frame-list))))
      (b/display-buffer-in-frame buffer alist flagged)
    (let ((source (selected-frame)))
      (when-let* ((project (b/frame-project source))
                  (target (car (b/project-frame-candidates project source)))
                  (window (b/display-buffer-in-frame buffer alist target)))
        (puthash project target b/project-output-frames)
        (puthash project source b/project-last-non-dedicated-frames)
        window))))

;;;###autoload
(defun b/make-frame-dedicated (&optional prefix)
  (interactive "P")
  (dolist (frame (frame-list))
    (modify-frame-parameters frame '((b/dedicated-frame . nil))))

  (pcase prefix
    ('(4) (when-let* ((buffer (read-buffer "Use the frame of buffer: "))
                      (window (get-buffer-window buffer 'visible))
                      (frame (window-frame window)))
            (modify-frame-parameters frame '((b/dedicated-frame . t)))))
    ('(16)) ;; keep cleared by dolist above
    (_ (modify-frame-parameters nil '((b/dedicated-frame . t))))))

;;; Display from the dedicated frame

(defun b/flagged-frame-return-target ()
  "Return the frame to display in from the flagged dedicated frame, or nil.
A visible frame without the `b/dedicated-frame' flag; when there
are several, `b/last-non-dedicated-frame' if it is one of them."
  (when-let* ((visible-non-dedicated
               (cl-remove-if-not
                (lambda (f)
                  (and (not (b/dedicated-frame-p f))
                       (frame-visible-p f)))
                (visible-frame-list))))
    (if (memq b/last-non-dedicated-frame visible-non-dedicated)
        b/last-non-dedicated-frame
      (car visible-non-dedicated))))

(defun b/from-dedicated-frame-target (frame)
  "Return the frame that display from dedicated FRAME goes to, or nil.
nil means FRAME is not acting as a dedicated frame (or there is
nowhere else to go), so display is not redirected.

- FRAME has the `b/dedicated-frame' flag: see
  `b/flagged-frame-return-target'.
- Some other frame has the flag: nil, the flag wins over projects.
- FRAME is its project's output frame (`b/project-output-frames'):
  the project's last non-dedicated frame if it is still a candidate
  \(see `b/project-frame-candidates'), else the most recently
  selected candidate."
  (cond
   ((b/dedicated-frame-p frame)
    (b/flagged-frame-return-target))
   ((cl-some #'b/dedicated-frame-p (frame-list))
    nil)
   (t
    (when-let* ((project (b/frame-project frame))
                (_ (eq frame (gethash project b/project-output-frames)))
                (candidates (b/project-frame-candidates project frame)))
      (let ((last (gethash project b/project-last-non-dedicated-frames)))
        (if (memq last candidates)
            last
          (car candidates)))))))

;;;###autoload
(defun b/display-buffer-from-dedicated-frame (buffer alist)
  "When used from within a dedicated frame, displays buffer in the previous
frame. So e.g. when compilation is targeted to a dedicated frame,
clicking on an error message will most likely show error location in the
previously selected frame.  See `b/from-dedicated-frame-target'."
  (let ((display-buffer-overriding-action nil))
    (when-let* ((target-frame (b/from-dedicated-frame-target (selected-frame))))
      (display-buffer-use-some-frame
       buffer
       (cl-list* `(frame-predicate . ,(lambda (frame) (eq frame target-frame)))
                 alist)))))

;;;###autoload
(defun b/display-buffer-from-dedicated-frame-around-advice (orig &rest args)
  (if (b/from-dedicated-frame-target (selected-frame))
      (let ((display-buffer-overriding-action '(b/display-buffer-from-dedicated-frame)))
        (apply orig args))
    (apply orig args)))

(provide 'l-windows)
