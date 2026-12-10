;; -*- lexical-binding: t; -*-

;; Visiting files from terminal links: the `open-file-link' script (from
;; common's Emacs home module) calls `b/open-file-link' through
;; `emacsclient --eval'.

(require 'cl-lib)
(require 'l-windows)

(declare-function niri-frame-niri-id "niri-frame")
(declare-function niri-rpc-focus-window "niri-rpc")
(declare-function niri-rpc-focused-workspace "niri-rpc")
(declare-function niri-rpc-workspace-id "niri-rpc" (workspace))
(declare-function niri-rpc-workspace-name "niri-rpc" (workspace))

(defun b/open-file-link-usable-frame-p (frame)
  "Return non-nil if a file link may open in FRAME.
A live top-level graphical frame that is neither flagged dedicated
\(`b/make-frame-dedicated') nor a project's output frame
\(`b/project-output-frames')."
  (and (b/frame-trackable-p frame)
       (display-graphic-p frame)
       (not (b/dedicated-frame-p frame))
       (not (cl-loop for output being the hash-values of b/project-output-frames
                     thereis (eq output frame)))))

(defun b/niri-focused-workspace ()
  "Return the focused `niri-rpc-workspace', or nil outside niri."
  (when (b/niri-frames-available-p)
    (niri-rpc-focused-workspace)))

(defun b/open-file-link-frame ()
  "Return the frame to open a file link in, or nil for a new frame.
Only frames accepted by `b/open-file-link-usable-frame-p' count.
In niri: the most recently selected frame on the focused workspace,
else the most recently selected frame of the focused workspace's
project on any active workspace (see `b/project-frame-candidates').
Outside niri: the most recently selected visible frame."
  (let ((frames (cl-remove-if-not #'b/open-file-link-usable-frame-p
                                  (b/frames-by-recency))))
    (if-let* ((focused (b/niri-focused-workspace)))
        (let ((focused-id (niri-rpc-workspace-id focused)))
          (or (cl-find-if (lambda (frame)
                            (when-let* ((workspace (b/frame-niri-workspace frame)))
                              (equal (niri-rpc-workspace-id workspace) focused-id)))
                          frames)
              (when-let* ((project (b/workspace-name-project
                                    (niri-rpc-workspace-name focused))))
                (cl-find-if (lambda (frame) (memq frame frames))
                            (b/project-frame-candidates project nil)))))
      (cl-find-if #'frame-visible-p frames))))

(defun b/open-file-link-focus (frame)
  "Select FRAME and give it the input focus, through niri when it is mapped."
  (select-frame-set-input-focus frame)
  (when-let* (((b/niri-frames-available-p))
              (window-id (niri-frame-niri-id frame)))
    (niri-rpc-focus-window window-id)))

;;;###autoload
(defun b/open-file-link (file &optional line column prefix)
  "Visit FILE from a terminal link, at LINE and COLUMN when given.
Both are 1-based.  PREFIX, when given, is a TRAMP prefix such as
\"/rpc:build-box:\" for a FILE on another machine; it goes before FILE.
The frame is `b/open-file-link-frame', or a new one; it gets the
focus.  A directory opens in Dired."
  (let ((frame (or (b/open-file-link-frame) (make-frame))))
    (b/open-file-link-focus frame)
    (find-file (concat prefix file))
    (when line
      (goto-char (point-min))
      (forward-line (1- line))
      (when column
        (move-to-column (1- column))))
    nil))

(provide 'l-open-file-link)
