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

(defvar b/open-file-link-hosts nil
  "Hosts whose file links open over TRAMP: an alist of (HOST . PREFIX).
HOST is a link's host as the `open-file-link' script passes it (a
file:// URL's host, or herdr-app's machine name for the clicked
terminal), compared ignoring letter case.  PREFIX goes before the
link's path, e.g. \"/rpc:build-box:\".  A link to any other host but
this computer opens nothing.  `b/open-file-link' sets this from
`b/open-file-link-hosts-file'.")

(defvar b/open-file-link-hosts-file
  (expand-file-name "~/.config/emacs/file-link-hosts.el")
  "File that sets `b/open-file-link-hosts'.
Common's Emacs home module writes it from swanLake.emacs.fileLinkHosts.
`b/open-file-link' loads it on every call, so a new home generation
applies without restarting Emacs.")

(defun b/open-file-link-local-host-p (host)
  "Return non-nil if HOST names this computer.
Nil, the empty string, \"localhost\" and `system-name' do."
  (or (null host)
      (member (downcase host) (list "" "localhost" (downcase (system-name))))))

(defun b/open-file-link-remote-file (file host)
  "Return the name to visit FILE on HOST by, or nil if HOST is not mapped.
On this computer (`b/open-file-link-local-host-p') that is FILE; on a
host in `b/open-file-link-hosts', FILE after that host's prefix."
  (if (b/open-file-link-local-host-p host)
      file
    (when-let* ((entry (assoc-string host b/open-file-link-hosts t)))
      (concat (cdr entry) file))))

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
(defun b/open-file-link (file &optional line column host)
  "Visit FILE from a terminal link, at LINE and COLUMN when given.
Both are 1-based.  FILE is on HOST, nil for this computer; another
host's file is visited under its prefix in `b/open-file-link-hosts',
which is first reloaded from `b/open-file-link-hosts-file'.  The
frame is `b/open-file-link-frame', or a new one; it gets the focus.
A directory opens in Dired.

Return nil, or `unmapped-host' when HOST has no prefix: then nothing
opens, and the caller tells the user."
  (when (file-exists-p b/open-file-link-hosts-file)
    (load b/open-file-link-hosts-file nil t t))
  (if-let* ((name (b/open-file-link-remote-file file host)))
      (let ((frame (or (b/open-file-link-frame) (make-frame))))
        (b/open-file-link-focus frame)
        (find-file name)
        (when line
          (goto-char (point-min))
          (forward-line (1- line))
          (when column
            (move-to-column (1- column))))
        nil)
    'unmapped-host))

(provide 'l-open-file-link)
