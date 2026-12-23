;; -*- lexical-binding: t; -*-
(require 'ert)
(require 'cl-lib)
(require 'recentf)
(require 'eglot)

(ert-deftest config-test-eglot-action-key-is-command ()
  (require 'b-prog-modes)
  (let ((binding (lookup-key eglot-mode-map (kbd "<f23>"))))
    ;; use-package can create an interactive autoload for a nonexistent command.
    (should (symbolp binding))
    (when (autoloadp (symbol-function binding))
      (autoload-do-load (symbol-function binding) binding))
    (should (commandp binding))))

(ert-deftest config-test-lisp-mode-paredit ()
  (require 'b-prog-modes)
  (with-temp-buffer
    (lisp-mode)
    (should (bound-and-true-p paredit-mode))
    (should (eq (key-binding (kbd "RET")) 'paredit-newline))))

(defvar inferior-lisp-program)
(declare-function sly-mrepl-mode "sly-mrepl")
(ert-deftest config-test-sly-mrepl-paredit-keeps-ret ()
  (require 'b-prog-modes)
  (require 'b-sly)
  (require 'sly)
  (require 'sly-mrepl)
  (should (equal inferior-lisp-program "sbcl"))
  (with-temp-buffer
    (sly-mrepl-mode)
    (should (bound-and-true-p paredit-mode))
    (should (eq (key-binding (kbd "RET")) 'sly-mrepl-return))
    (should (eq (key-binding (kbd "M-D")) 'paredit-splice-sexp))))

(declare-function b/cygnus-wm-slynk-port "b-sly")
(declare-function cygnus-wm-connect "b-sly")
(ert-deftest config-test-cygnus-wm-slynk-port ()
  (require 'b-sly)
  (with-environment-variables (("CYGNUS_WM_SLYNK_PORT" nil))
    (should (equal (b/cygnus-wm-slynk-port) 4008)))
  (with-environment-variables (("CYGNUS_WM_SLYNK_PORT" ""))
    (should (equal (b/cygnus-wm-slynk-port) 4008)))
  (with-environment-variables (("CYGNUS_WM_SLYNK_PORT" "4123"))
    (should (equal (b/cygnus-wm-slynk-port) 4123)))
  (with-environment-variables (("CYGNUS_WM_SLYNK_PORT" "41x"))
    (should-error (b/cygnus-wm-slynk-port) :type 'user-error)))

(ert-deftest config-test-cygnus-wm-connect ()
  (require 'b-sly)
  (should (commandp 'cygnus-wm-connect))
  (let (connect-args)
    (cl-letf (((symbol-function 'sly-connect)
               (lambda (&rest args) (setq connect-args args))))
      (with-environment-variables (("CYGNUS_WM_SLYNK_PORT" "4123"))
        (call-interactively #'cygnus-wm-connect)))
    (should (equal connect-args '("127.0.0.1" 4123)))))

(ert-deftest config-test-user-emacs-directory-clean ()
  (recentf-save-list)
  (let (unnecessary-files)
    (cl-loop for (file-name) in (directory-files-and-attributes user-emacs-directory)
	     unless (pcase file-name
		      (".dir-locals.el" t)
		      ("init.el" t)
		      ("early-init.el" t)
		      ("tests" t)
		      ("user-lisp" t)
                      ("eln" t)
		      ("." t)
		      (".."t))
	     do (push file-name unnecessary-files))
    (should (equal nil unnecessary-files))))



(require 'b-wprintidle)
(require 'l-windows)
(require 'b-startup)

;; Defined in niri-frame-visible.el (emacs-niri-awareness), which is
;; not on the test load-path.  Provide a default so consumer code that
;; binds it can be exercised.
(defvar niri-frame-visible-inhibit nil)

;; Shared harness for the window-cycle tests.  Windows and frames are
;; plain symbols; the window primitives are stubbed to read from an
;; explicit window->frame map and per-frame window ordering, so the
;; cycle logic can be exercised without real frames.
(defmacro b/with-fake-windows (spec &rest body)
  "Run BODY with window primitives stubbed from SPEC.
SPEC is (:frames FRAMES :windows ((FRAME . WINDOWS)...)
         :selected-frame SF :selected-window SW
         &optional :visible-p FN :no-other WINDOWS).
FRAMES is the `frame-list' order.  :visible-p defaults to all-visible.
:no-other lists windows for which `window-no-other-p' returns t."
  (declare (indent 1))
  `(let* ((spec (list ,@spec))
          (frames (plist-get spec :frames))
          (fwins (plist-get spec :windows))
          (sf (plist-get spec :selected-frame))
          (sw (plist-get spec :selected-window))
          (visible-p (or (plist-get spec :visible-p) (lambda (_f) t)))
          (no-other (plist-get spec :no-other))
          (win->frame (cl-loop for (f . ws) in fwins
                               append (mapcar (lambda (w) (cons w f)) ws))))
     (cl-letf (((symbol-function 'frame-list) (lambda () frames))
               ((symbol-function 'selected-frame) (lambda () sf))
               ((symbol-function 'selected-window) (lambda () sw))
               ((symbol-function 'frame-visible-p) visible-p)
               ((symbol-function 'window-frame)
                (lambda (w) (cdr (assq w win->frame))))
               ((symbol-function 'frame-first-window)
                (lambda (f) (car (cdr (assq f fwins)))))
               ((symbol-function 'window-no-other-p)
                (lambda (w) (and (memq w no-other) t)))
               ((symbol-function 'window-list)
                (lambda (&optional f _mini w)
                  (let ((ws (cdr (assq f fwins))))
                    (if w (append (memq w ws)
                                  (cl-subseq ws 0 (cl-position w ws)))
                      ws)))))
       ,@body)))

(defmacro b/with-fake-frames (spec &rest body)
  "Run BODY with frame primitives stubbed from SPEC.
SPEC is (:frames FRAMES :selected SF :closing CLOSE
         :visible-p FN :parent PARENT-ALIST :delete-before DB-ALIST).
:closing is the frame being closed.  :visible-p defaults to all-visible
and is what `frame-visible-p' (advised or not) will report.
:parent / :delete-before are alists frame->value for frame-parent /
the delete-before parameter."
  (declare (indent 1))
  `(let* ((spec (list ,@spec))
          (frames (plist-get spec :frames))
          (sf (plist-get spec :selected-frame))
          (visible-p (or (plist-get spec :visible-p) (lambda (_f) t)))
          (parents (plist-get spec :parents))
          (delete-before (plist-get spec :delete-before)))
     (cl-letf (((symbol-function 'frame-list) (lambda () frames))
               ((symbol-function 'selected-frame) (lambda () sf))
               ((symbol-function 'frame-visible-p) visible-p)
               ((symbol-function 'frame-parent)
                (lambda (f) (cdr (assq f parents))))
               ((symbol-function 'frame-parameter)
                (lambda (f prop)
                  (when (and (eq prop 'delete-before)
                             (assq f delete-before))
                    (cdr (assq f delete-before))))))
       ,@body)))

(ert-deftest b/handle-delete-frame-deletes-when-siblings-on-other-workspaces ()
  "Closing the last frame on the active niri workspace must
`delete-frame' — not escalate to `save-buffers-kill-emacs' — when
other frames exist on inactive workspaces.

Regression: `track-niri-frame-visibility-mode' advises
`frame-visible-p' to return nil for frames on inactive workspaces,
which made `handle-delete-frame' think no other frame existed and
route the close to `save-buffers-kill-emacs', where `emacs-lock'
then vetoed the quit — stranding the frame."
  ;; Model the two-layer structure: an underlying `frame-visible-p'
  ;; that truthfully reports every frame visible, plus a fake niri
  ;; override layered on top that hides frames not on the active
  ;; workspace.  `b/handle-delete-frame-1' must (by binding
  ;; `niri-frame-visible-inhibit') bypass that override and see the
  ;; siblings, routing to `delete-frame'.
  (let (route
        (override (lambda (orig f)
                    (if niri-frame-visible-inhibit
                        (funcall orig f)
                      (eq f 'ws-a)))))
    (cl-letf* (((symbol-function 'frame-list) (lambda () '(ws-a ws-b ws-c)))
              ((symbol-function 'selected-frame) (lambda () 'ws-a))
              ((symbol-function 'frame-parent) (lambda (_f) nil))
              ((symbol-function 'frame-parameter) (lambda (_f _prop) nil))
              ;; Underlying `frame-visible-p': all frames visible.
              ((symbol-function 'frame-visible-p) (lambda (_f) t))
              ((symbol-function 'delete-frame)
               (lambda (&rest _) (setq route 'delete-frame)))
              ((symbol-function 'save-buffers-kill-emacs)
               (lambda (&optional _arg)
                 (setq route 'save-buffers-kill-emacs))))
      ;; niri override: only the active-workspace frame is visible.
      (advice-add 'frame-visible-p :around override)
      (unwind-protect
          (b/handle-delete-frame-1 'ws-a)
        (advice-remove 'frame-visible-p override)))
    (should (eq route 'delete-frame))))

(ert-deftest b/handle-delete-frame-quits-when-truly-last-frame ()
  "Closing the globally-last frame still routes to
`save-buffers-kill-emacs' (pgtk Emacs cannot run frameless, so the
last close must quit)."
  (let (route)
    (b/with-fake-frames (:frames '(sole)
                         :selected-frame 'sole
                         :visible-p (lambda (_f) t))
      (cl-letf (((symbol-function 'delete-frame)
                 (lambda (&rest _) (setq route 'delete-frame)))
                ((symbol-function 'save-buffers-kill-emacs)
                 (lambda (&optional _arg)
                   (setq route 'save-buffers-kill-emacs))))
        (b/handle-delete-frame-1 'sole)))
    (should (eq route 'save-buffers-kill-emacs))))

;; Harness for the per-project dedicated frame tests.  Frames are
;; plain symbols; the niri lookups (`b/frame-project',
;; `b/frame-on-active-workspace-p') and frame primitives are stubbed,
;; and the selection tracking state starts empty.

;; Bound by `b/with-fake-projects'.
(defvar b/test-selected-frame nil)
(defvar b/test-deleted-others nil)

(defmacro b/with-fake-projects (spec &rest body)
  "Run BODY with frame primitives and niri lookups stubbed from SPEC.
SPEC is (:frames FRAMES :projects ((FRAME . PROJECT)...)
         :active FRAMES :selected-frame SF
         &optional :flagged FRAMES :child FRAMES :minibuffer-only FRAMES).
:active lists the frames on an active niri workspace (also what
`frame-visible-p' reports).  `selected-frame' reads the variable
`b/test-selected-frame', so BODY can switch frames with `setq'.
`display-buffer-use-some-frame' returns (window-of FRAME) for the
first frame accepted by the frame-predicate, and BODY sees the calls
to `delete-other-windows' in `b/test-deleted-others'."
  (declare (indent 1))
  `(let* ((spec (list ,@spec))
          (frames (plist-get spec :frames))
          (projects (plist-get spec :projects))
          (active (plist-get spec :active))
          (flagged (plist-get spec :flagged))
          (child (plist-get spec :child))
          (minibuffer-only (plist-get spec :minibuffer-only))
          (b/test-selected-frame (plist-get spec :selected-frame))
          (b/test-deleted-others nil)
          (b/frame-selection-order nil)
          (b/last-non-dedicated-frame nil)
          (b/project-output-frames (make-hash-table :test #'equal))
          (b/project-last-non-dedicated-frames (make-hash-table :test #'equal)))
     (cl-letf (((symbol-function 'frame-list) (lambda () frames))
               ((symbol-function 'visible-frame-list)
                (lambda () (cl-remove-if-not (lambda (f) (memq f active)) frames)))
               ((symbol-function 'selected-frame) (lambda () b/test-selected-frame))
               ((symbol-function 'frame-live-p) (lambda (f) (and (memq f frames) t)))
               ((symbol-function 'frame-visible-p) (lambda (f) (and (memq f active) t)))
               ((symbol-function 'frame-parent) (lambda (f) (and (memq f child) 'parent)))
               ((symbol-function 'frame-parameter)
                (lambda (f prop)
                  (pcase prop
                    ('b/dedicated-frame (and (memq f flagged) t))
                    ('minibuffer (if (memq f minibuffer-only) 'only t)))))
               ((symbol-function 'b/frame-project)
                (lambda (f) (cdr (assq f projects))))
               ((symbol-function 'b/frame-on-active-workspace-p)
                (lambda (f) (and (memq f active) t)))
               ((symbol-function 'display-buffer-use-some-frame)
                (lambda (_buffer alist)
                  (when-let* ((frame (cl-find-if (cdr (assq 'frame-predicate alist))
                                                 frames)))
                    (list 'window-of frame))))
               ((symbol-function 'delete-other-windows)
                (lambda (&optional window) (push window b/test-deleted-others))))
       ,@body)))

(defun b/fake-select-frame (frame)
  "Select FRAME in a `b/with-fake-projects' body and run the tracking."
  (setq b/test-selected-frame frame)
  (b/track-frame-selection frame))

(ert-deftest b/workspace-name-project-splits-project-prefix ()
  (should (equal "home" (b/workspace-name-project "home/1")))
  (should (equal "swan-lake" (b/workspace-name-project "swan-lake/3")))
  (should (equal "proj-6" (b/workspace-name-project "proj-6/10")))
  (should-not (b/workspace-name-project "3"))
  (should-not (b/workspace-name-project "/3"))
  (should-not (b/workspace-name-project nil)))

(ert-deftest b/frame-project-follows-niri-window-to-workspace-name ()
  "frame -> niri window id -> window's workspace id -> workspace name."
  (cl-letf (((symbol-function 'b/niri-frames-available-p) (lambda () t))
            ((symbol-function 'niri-frame-niri-id)
             (lambda (f) (cdr (assq f '((main . 11) (extra . 12) (old . 13))))))
            ((symbol-function 'niri-rpc-window-by-id)
             (lambda (id) (list 'win id)))
            ((symbol-function 'niri-rpc-window-workspace-id)
             (lambda (win) (cdr (assq (cadr win) '((11 . 1) (12 . 2) (13 . 3))))))
            ((symbol-function 'niri-rpc-workspace-by-id)
             (lambda (id) (list 'ws id)))
            ((symbol-function 'niri-rpc-workspace-name)
             (lambda (ws) (cdr (assq (cadr ws) '((1 . "swan-lake/1") (2 . "swan-lake/3") (3 . "3")))))))
    (should (equal "swan-lake" (b/frame-project 'main)))
    (should (equal "swan-lake" (b/frame-project 'extra)))
    ;; Workspace names from before the projects slice: no project.
    (should-not (b/frame-project 'old))
    ;; Not (yet) mapped to a niri window.
    (should-not (b/frame-project 'unmapped))))

(ert-deftest b/frame-project-nil-outside-niri ()
  "Without niri-frame loaded and connected there is no project."
  (skip-unless (not (featurep 'niri-frame)))
  (should-not (b/frame-project (selected-frame)))
  (should-not (b/frame-on-active-workspace-p (selected-frame))))

(ert-deftest b/display-buffer-use-dedicated-frame-picks-projects-extra-frame ()
  "Output goes to the selected frame's project's other visible frame,
which becomes the only window there; the main frame is left alone."
  (b/with-fake-projects (:frames '(m1 e1 m2 e2)
                         :projects '((m1 . "home") (e1 . "home")
                                     (m2 . "swan-lake") (e2 . "swan-lake"))
                         :active '(m1 e1 m2 e2)
                         :selected-frame 'm1)
    (should (equal '(window-of e1)
                   (b/display-buffer-use-dedicated-frame 'buf nil)))
    (should (equal '((window-of e1)) b/test-deleted-others))
    (should (eq 'e1 (gethash "home" b/project-output-frames)))
    (should (eq 'm1 (gethash "home" b/project-last-non-dedicated-frames)))
    (should-not (gethash "swan-lake" b/project-output-frames))
    (setq b/test-deleted-others nil)
    (b/fake-select-frame 'm2)
    (should (equal '(window-of e2)
                   (b/display-buffer-use-dedicated-frame 'buf nil)))
    (should (equal '((window-of e2)) b/test-deleted-others))))

(ert-deftest b/display-buffer-use-dedicated-frame-single-screen-falls-through ()
  "With no other frame of the project on an active workspace, the
action declines, so display falls through to the selected frame."
  (b/with-fake-projects (:frames '(m1 e1 m2)
                         :projects '((m1 . "home") (e1 . "home") (m2 . "swan-lake"))
                         ;; e1 is on an inactive workspace of the same output.
                         :active '(m1 m2)
                         :selected-frame 'm1)
    (should-not (b/display-buffer-use-dedicated-frame 'buf nil))
    (should-not b/test-deleted-others)
    (should-not (gethash "home" b/project-output-frames))))

(ert-deftest b/display-buffer-use-dedicated-frame-without-project-unchanged ()
  "Outside niri / without `PROJECT/n' names only the flag counts."
  (b/with-fake-projects (:frames '(a b)
                         :active '(a b)
                         :selected-frame 'a)
    (should-not (b/display-buffer-use-dedicated-frame 'buf nil))
    (should-not (b/from-dedicated-frame-target 'a)))
  (b/with-fake-projects (:frames '(a b)
                         :active '(a b)
                         :flagged '(b)
                         :selected-frame 'a)
    (should (equal '(window-of b) (b/display-buffer-use-dedicated-frame 'buf nil)))
    (should (equal '((window-of b)) b/test-deleted-others))))

(ert-deftest b/display-buffer-use-dedicated-frame-flag-wins-over-project ()
  (b/with-fake-projects (:frames '(m1 e1 m2 e2)
                         :projects '((m1 . "home") (e1 . "home")
                                     (m2 . "swan-lake") (e2 . "swan-lake"))
                         :active '(m1 e1 m2 e2)
                         :flagged '(e2)
                         :selected-frame 'm1)
    (should (equal '(window-of e2) (b/display-buffer-use-dedicated-frame 'buf nil)))
    (should-not (gethash "home" b/project-output-frames))
    ;; The project roles are not consulted while a frame is flagged.
    (puthash "home" 'e1 b/project-output-frames)
    (should-not (b/from-dedicated-frame-target 'e1))))

(ert-deftest b/from-dedicated-frame-target-returns-to-projects-main-frame ()
  "Route m1 -> e1, select e1, jump back: lands in m1.  The same for
the second project, without the two interfering."
  (b/with-fake-projects (:frames '(m1 e1 m2 e2)
                         :projects '((m1 . "home") (e1 . "home")
                                     (m2 . "swan-lake") (e2 . "swan-lake"))
                         :active '(m1 e1 m2 e2)
                         :selected-frame 'm1)
    (b/fake-select-frame 'm1)
    (b/display-buffer-use-dedicated-frame 'buf nil)
    ;; Clicking into the output frame doesn't make it the main frame.
    (b/fake-select-frame 'e1)
    (should (eq 'm1 (gethash "home" b/project-last-non-dedicated-frames)))
    (should (eq 'm1 (b/from-dedicated-frame-target 'e1)))
    ;; From the main frame display is not redirected.
    (should-not (b/from-dedicated-frame-target 'm1))
    ;; Second project.
    (b/fake-select-frame 'm2)
    (b/display-buffer-use-dedicated-frame 'buf nil)
    (b/fake-select-frame 'e2)
    (should (eq 'm2 (b/from-dedicated-frame-target 'e2)))
    (should (eq 'm1 (b/from-dedicated-frame-target 'e1)))
    (should-not (b/from-dedicated-frame-target 'm2))
    ;; The jump redirects display-buffer to the main frame.
    (should (equal '(window-of m2)
                   (b/display-buffer-from-dedicated-frame 'buf nil)))
    ;; Roles swap when output is routed from the former output frame.
    (b/display-buffer-use-dedicated-frame 'buf nil)
    (should (eq 'm2 (gethash "swan-lake" b/project-output-frames)))
    (should (eq 'e2 (b/from-dedicated-frame-target 'm2)))
    (should-not (b/from-dedicated-frame-target 'e2))))

(ert-deftest b/from-dedicated-frame-around-advice-only-from-output-frame ()
  (b/with-fake-projects (:frames '(m1 e1)
                         :projects '((m1 . "home") (e1 . "home"))
                         :active '(m1 e1)
                         :selected-frame 'm1)
    (b/display-buffer-use-dedicated-frame 'buf nil)
    (let ((orig (lambda () display-buffer-overriding-action))
          (default-action display-buffer-overriding-action))
      (should (equal default-action
                     (b/display-buffer-from-dedicated-frame-around-advice orig)))
      (b/fake-select-frame 'e1)
      (should (equal '(b/display-buffer-from-dedicated-frame)
                     (b/display-buffer-from-dedicated-frame-around-advice orig))))))

(ert-deftest b/project-frame-candidates-most-recently-selected-first ()
  "Three screens: the other frame selected most recently wins."
  (b/with-fake-projects (:frames '(m1 e1 x1 m2)
                         :projects '((m1 . "home") (e1 . "home") (x1 . "home")
                                     (m2 . "swan-lake"))
                         :active '(m1 e1 x1 m2)
                         :selected-frame 'm1)
    ;; Never selected: `frame-list' order.
    (should (equal '(e1 x1) (b/project-frame-candidates "home" 'm1)))
    (b/fake-select-frame 'x1)
    (b/fake-select-frame 'e1)
    (b/fake-select-frame 'm1)
    (should (equal '(window-of e1) (b/display-buffer-use-dedicated-frame 'buf nil)))
    (b/fake-select-frame 'x1)
    (b/fake-select-frame 'm1)
    (should (equal '(window-of x1) (b/display-buffer-use-dedicated-frame 'buf nil)))))

(ert-deftest b/from-dedicated-frame-target-falls-back-when-main-frame-hidden ()
  "If the main frame left the active workspaces, use the most recently
selected remaining candidate; with none, don't redirect."
  (b/with-fake-projects (:frames '(m1 e1 x1)
                         :projects '((m1 . "home") (e1 . "home") (x1 . "home"))
                         :active '(m1 e1 x1)
                         :selected-frame 'm1)
    (b/fake-select-frame 'x1)
    (b/fake-select-frame 'm1)
    (b/display-buffer-use-dedicated-frame 'buf nil)
    (should (eq 'x1 (gethash "home" b/project-output-frames)))
    (setq active '(e1 x1))
    (should (eq 'e1 (b/from-dedicated-frame-target 'x1)))
    (setq active '(x1))
    (should-not (b/from-dedicated-frame-target 'x1))))

(ert-deftest b/track-frame-selection-ignores-child-and-minibuffer-frames ()
  (b/with-fake-projects (:frames '(m1 child mini)
                         :projects '((m1 . "home") (child . "home") (mini . "home"))
                         :active '(m1 child mini)
                         :child '(child)
                         :minibuffer-only '(mini)
                         :selected-frame 'm1)
    (b/fake-select-frame 'm1)
    (b/fake-select-frame 'child)
    (b/fake-select-frame 'mini)
    (should (equal '(m1) b/frame-selection-order))
    (should (eq 'm1 b/last-non-dedicated-frame))
    (should (eq 'm1 (gethash "home" b/project-last-non-dedicated-frames)))
    (should-not (b/project-frame-candidates "home" 'm1))))

(ert-deftest b/flagged-frame-return-target-prefers-last-non-dedicated ()
  "The explicit flag path: from the flagged frame go back to the last
selected unflagged frame (tracked again now that the hook exists)."
  (b/with-fake-projects (:frames '(a b ded)
                         :active '(a b ded)
                         :flagged '(ded)
                         :selected-frame 'a)
    (b/fake-select-frame 'b)
    (b/fake-select-frame 'ded)
    (should (eq 'b b/last-non-dedicated-frame))
    (should (eq 'b (b/from-dedicated-frame-target 'ded)))
    (b/fake-select-frame 'a)
    (should (eq 'a (b/from-dedicated-frame-target 'ded)))
    (should-not (b/from-dedicated-frame-target 'a))))

(require 'l-open-file-link)

(defmacro b/with-fake-niri-workspaces (spec &rest body)
  "Run BODY inside `b/with-fake-projects' with niri workspaces from SPEC.
SPEC is the `b/with-fake-projects' spec plus :workspaces ((FRAME . ID)...),
:names ((ID . NAME)...) and :focused ID (nil: outside niri).  Workspaces
are (ws ID) lists.  Every frame is graphical."
  (declare (indent 1))
  `(let* ((niri-spec (list ,@spec))
          (workspaces (plist-get niri-spec :workspaces))
          (names (plist-get niri-spec :names))
          (focused (plist-get niri-spec :focused)))
     (b/with-fake-projects (:frames (plist-get niri-spec :frames)
                            :projects (plist-get niri-spec :projects)
                            :active (plist-get niri-spec :active)
                            :flagged (plist-get niri-spec :flagged)
                            :selected-frame (plist-get niri-spec :selected-frame))
       (cl-letf (((symbol-function 'display-graphic-p) (lambda (&optional _f) t))
                 ((symbol-function 'b/niri-frames-available-p) (lambda () (and focused t)))
                 ((symbol-function 'niri-rpc-focused-workspace)
                  (lambda () (list 'ws focused)))
                 ((symbol-function 'niri-rpc-workspace-id) #'cadr)
                 ((symbol-function 'niri-rpc-workspace-name)
                  (lambda (ws) (cdr (assq (cadr ws) names))))
                 ((symbol-function 'b/frame-niri-workspace)
                  (lambda (f) (when-let* ((id (cdr (assq f workspaces))))
                                (list 'ws id)))))
         ,@body))))

(ert-deftest b/open-file-link-frame-most-recent-on-focused-workspace ()
  (b/with-fake-niri-workspaces (:frames '(a b c)
                                :workspaces '((a . 1) (b . 2) (c . 1))
                                :names '((1 . "home/1") (2 . "home/2"))
                                :projects '((a . "home") (b . "home") (c . "home"))
                                :active '(a b c)
                                :focused 1
                                :selected-frame 'b)
    (b/fake-select-frame 'c)
    (b/fake-select-frame 'b)
    (b/fake-select-frame 'a)
    (should (eq 'a (b/open-file-link-frame)))
    (b/fake-select-frame 'c)
    (b/fake-select-frame 'b)
    ;; b was selected last, but is on another workspace.
    (should (eq 'c (b/open-file-link-frame)))))

(ert-deftest b/open-file-link-frame-falls-back-to-project-frame ()
  "The only frame on the focused workspace is dedicated: a frame of the
same project on another active workspace wins; one of another project
never does."
  (b/with-fake-niri-workspaces (:frames '(ded other mine)
                                :workspaces '((ded . 1) (other . 3) (mine . 2))
                                :names '((1 . "home/1") (2 . "home/2") (3 . "work/1"))
                                :projects '((ded . "home") (mine . "home") (other . "work"))
                                :active '(ded other mine)
                                :flagged '(ded)
                                :focused 1
                                :selected-frame 'other)
    (b/fake-select-frame 'mine)
    (b/fake-select-frame 'other)
    (should (eq 'mine (b/open-file-link-frame)))
    ;; Not on an active workspace: a new frame.
    (setq active '(ded other))
    (should-not (b/open-file-link-frame))))

(ert-deftest b/open-file-link-frame-skips-output-frame-and-other-projects ()
  (b/with-fake-niri-workspaces (:frames '(out other)
                                :workspaces '((out . 1) (other . 3))
                                :names '((1 . "home/1") (3 . "work/1"))
                                :projects '((out . "home") (other . "work"))
                                :active '(out other)
                                :focused 1
                                :selected-frame 'out)
    (b/fake-select-frame 'other)
    (b/fake-select-frame 'out)
    (should (eq 'out (b/open-file-link-frame)))
    (puthash "home" 'out b/project-output-frames)
    (should-not (b/open-file-link-frame))))

(ert-deftest b/open-file-link-frame-workspace-without-project ()
  "A focused workspace named without `PROJECT/' has no project to fall back to."
  (b/with-fake-niri-workspaces (:frames '(a b)
                                :workspaces '((a . 2) (b . 3))
                                :names '((1 . "1") (2 . "home/2") (3 . "3"))
                                :projects '((a . "home"))
                                :active '(a b)
                                :focused 1
                                :selected-frame 'a)
    (should-not (b/open-file-link-frame))))

(ert-deftest b/open-file-link-frame-outside-niri ()
  "Outside niri: the most recently selected visible frame that is not dedicated."
  (b/with-fake-niri-workspaces (:frames '(a b ded hidden)
                                :active '(a b ded)
                                :flagged '(ded)
                                :focused nil
                                :selected-frame 'a)
    (b/fake-select-frame 'hidden)
    (b/fake-select-frame 'b)
    (b/fake-select-frame 'ded)
    (should (eq 'b (b/open-file-link-frame)))
    (setq active '(ded))
    (should-not (b/open-file-link-frame))))

(ert-deftest b/open-file-link-visits-at-line-and-column ()
  (let* ((dir (make-temp-file "open-file-link-ert-" t))
         (file (expand-file-name "f.txt" dir))
         focused made)
    (with-temp-file file (insert "one\ntwo\nthree three\n"))
    (unwind-protect
        (cl-letf (((symbol-function 'b/open-file-link-frame) (lambda () nil))
                  ((symbol-function 'make-frame)
                   (lambda (&optional _p) (setq made t) (selected-frame)))
                  ((symbol-function 'b/open-file-link-focus)
                   (lambda (f) (setq focused f))))
          (should-not (b/open-file-link file 3 7))
          (should made)
          (should (eq focused (selected-frame)))
          (should (equal file (buffer-file-name)))
          (should (equal 3 (line-number-at-pos)))
          (should (equal 6 (current-column)))
          (b/open-file-link file 2)
          (should (equal 2 (line-number-at-pos)))
          (should (equal 0 (current-column)))
          (b/open-file-link dir)
          (should (derived-mode-p 'dired-mode))
          (should (equal (file-name-as-directory dir) default-directory)))
      (dolist (buffer (buffer-list))
        (when (or (equal (buffer-file-name buffer) file)
                  (with-current-buffer buffer
                    (and (derived-mode-p 'dired-mode)
                         (equal default-directory (file-name-as-directory dir)))))
          (kill-buffer buffer)))
      (delete-directory dir t))))

;; Runs BODY with `find-file' recording the name it gets in VISITED and
;; making current a buffer of four lines, and with frame choice stubbed out.
(defmacro b/with-fake-file-link-visit (visited &rest body)
  (declare (indent 1))
  (let ((buffer (make-symbol "buffer")))
    `(let ((,visited nil)
           (,buffer (generate-new-buffer " *open-file-link-ert*")))
       (unwind-protect
           (cl-letf (((symbol-function 'b/open-file-link-frame) (lambda () nil))
                     ((symbol-function 'make-frame)
                      (lambda (&optional _p) (selected-frame)))
                     ((symbol-function 'b/open-file-link-focus) #'ignore)
                     ((symbol-function 'find-file)
                      (lambda (name &optional _wildcards)
                        (setq ,visited name)
                        (set-buffer ,buffer)
                        (erase-buffer)
                        (insert "one\ntwo\nthree\nfour\n"))))
             ,@body)
         (kill-buffer ,buffer)))))

(ert-deftest b/open-file-link-visits-under-tramp-prefix ()
  "A TRAMP prefix goes before the file; without one the file is visited as is."
  (b/with-fake-file-link-visit visited
    (should-not (b/open-file-link "/src/main.rs" 3 2 "/rpc:r1:"))
    (should (equal "/rpc:r1:/src/main.rs" visited))
    (should (equal 3 (line-number-at-pos)))
    (should (equal 1 (current-column)))
    (b/open-file-link "~/notes.txt" nil nil "/rpc:r1:")
    (should (equal "/rpc:r1:~/notes.txt" visited))
    (b/open-file-link "/src/main.rs" 2)
    (should (equal "/src/main.rs" visited))
    (should (equal 2 (line-number-at-pos)))))

(defvar org-capture-templates)
(defvar b/work-org-file)
(defvar b/murmur-home-path)
(ert-deftest b-org-test-work-capture-templates ()
  "The \"bl\" and \"bls\" templates exist only with `b/work-org-file' set."
  (require 'b-org)
  (should-not (assoc "bl" org-capture-templates))
  (should-not (assoc "bls" org-capture-templates))
  (let ((org-capture-templates nil)
        (b/work-org-file "org/work.org")
        (b/murmur-home-path "/rpc:murmur:~"))
    (load "b-org" nil t)
    (should (equal '(file+headline "/rpc:murmur:~/org/work.org" "Refile")
                   (nth 3 (assoc "bl" org-capture-templates))))
    (should (equal '(file+headline "/rpc:murmur:~/org/work.org" "Refile")
                   (nth 3 (assoc "bls" org-capture-templates))))))

(defvar b/voice-corpus-directory)
(defvar org-link-any-re)
(defvar org-inhibit-logging)
(declare-function org-back-to-heading "org")
(declare-function org-todo "org")
(declare-function org-find-property "org")
(declare-function org-capture-finalize "org-capture")
(declare-function org-element-context "org-element")
(declare-function org-element-property "org-element-ast")
(declare-function b/voice-corpus-flag "b-org")
(declare-function b/voice-corpus-flag-edit "b-org")
(declare-function b/voice-corpus-export "b-org")

(defun b/test-voice-corpus-add (corpus id text)
  "Store a transcription in CORPUS as voice-corpus-proxy does."
  (let ((raw (expand-file-name "raw" corpus)))
    (make-directory raw t)
    (with-temp-file (expand-file-name (concat id ".wav") raw)
      (set-buffer-multibyte nil)
      (insert "RIFF fake wav " id))
    (let ((coding-system-for-write 'utf-8-unix))
      (with-temp-file (expand-file-name (concat id ".json") raw)
        (insert (json-serialize `((id . ,id) (text . ,text) (model . "m"))))))
    (let ((latest (expand-file-name "latest" corpus)))
      (when (file-symlink-p latest) (delete-file latest))
      (make-symbolic-link (concat "raw/" id ".json") latest))))

(defmacro b/with-test-voice-corpus (corpus &rest body)
  "Run BODY with `b/voice-corpus-directory' a fresh directory, bound to CORPUS."
  (declare (indent 1))
  `(let* ((,corpus (make-temp-file "voice-corpus-ert-" t))
          (b/voice-corpus-directory ,corpus))
     (require 'b-org)
     (unwind-protect
         (cl-letf (((symbol-function 'notifications-notify) #'ignore))
           ,@body)
       (dolist (buffer (buffer-list))
         (when (string-prefix-p (file-name-as-directory ,corpus)
                                (or (buffer-file-name (or (buffer-base-buffer buffer) buffer)) ""))
           (with-current-buffer buffer (set-buffer-modified-p nil))
           (kill-buffer buffer)))
       (delete-directory ,corpus t))))

(defun b/test-file-string (file)
  (with-temp-buffer
    (let ((coding-system-for-read 'utf-8))
      (insert-file-contents file))
    (buffer-string)))

(ert-deftest b-org-test-voice-corpus-without-corpus-does-nothing ()
  (b/with-test-voice-corpus corpus
    (should-not (b/voice-corpus-flag))
    (should-not (b/voice-corpus-flag-edit))
    (should-not (file-exists-p (expand-file-name "review.org" corpus)))))

(ert-deftest b-org-test-voice-corpus-quick-flag ()
  "The quick flag files the latest transcription, verbatim, without a capture buffer."
  (b/with-test-voice-corpus corpus
    (b/test-voice-corpus-add corpus "20261220T101010-001" "older")
    (b/test-voice-corpus-add corpus "20261220T101112-345"
                             " Hello wörld, 100% %t %(error \"x\") %?\n* not a heading\n")
    (b/voice-corpus-flag)
    (should-not (cl-some (lambda (b) (string-prefix-p "CAPTURE-" (buffer-name b))) (buffer-list)))
    (let ((review (b/test-file-string (expand-file-name "review.org" corpus))))
      (should (string-match-p "^#\\+STARTUP: showblocks$" review))
      (should-not (string-match-p "20261220T101010-001" review))
      (should (string-search
               (concat "* TODO Hello wörld, 100% %t %(error \"x\") %? * not a heading\n"
                       ":PROPERTIES:\n:VOICE_ID: 20261220T101112-345\n:END:\n"
                       "[[file:raw/20261220T101112-345.wav][20261220T101112-345.wav]] "
                       "[[file:raw/20261220T101112-345.json][20261220T101112-345.json]]\n\n"
                       "#+begin_original\nHello wörld, 100% %t %(error \"x\") %?\n,* not a heading\n#+end_original\n\n"
                       "#+begin_corrected\nHello wörld, 100% %t %(error \"x\") %?\n,* not a heading\n#+end_corrected\n")
               review))
      ;; The relative links resolve against review.org.
      (with-current-buffer (find-file-noselect (expand-file-name "review.org" corpus))
        (goto-char (point-min))
        (re-search-forward org-link-any-re)
        (should (file-exists-p (expand-file-name (org-element-property :path (org-element-context)))))))
    ;; Flagging the same transcription again adds nothing.
    (b/voice-corpus-flag)
    (should (= 1 (with-temp-buffer
                   (insert-file-contents (expand-file-name "review.org" corpus))
                   (count-matches ":VOICE_ID:" (point-min) (point-max)))))))

(ert-deftest b-org-test-voice-corpus-edit-flag-point-in-corrected ()
  (b/with-test-voice-corpus corpus
    (b/test-voice-corpus-add corpus "20261220T111111-111" "Swan Lake is a foam lab.")
    (b/voice-corpus-flag-edit)
    (should (string-prefix-p "CAPTURE-" (buffer-name)))
    (should (looking-at-p "Swan Lake is a foam lab.\n#\\+end_corrected"))
    (delete-char (length "Swan Lake is a foam lab."))
    (insert "Swan Lake is a home lab.")
    (org-capture-finalize)
    (let ((review (b/test-file-string (expand-file-name "review.org" corpus))))
      (should (string-search "#+begin_original\nSwan Lake is a foam lab.\n#+end_original" review))
      (should (string-search "#+begin_corrected\nSwan Lake is a home lab.\n#+end_corrected" review)))))

(ert-deftest b-org-test-voice-corpus-export ()
  "DONE entries are exported with their corrected text; TODO and CNCL are not."
  (b/with-test-voice-corpus corpus
    (dolist (spec '(("20261220T120000-001" "one" "DONE" "First,\n  corrected  line.")
                    ("20261220T120000-002" "two" "CNCL" nil)
                    ("20261220T120000-003" "three" nil nil)
                    ("20261220T120000-004" "föur" "DONE" nil)))
      (pcase-let ((`(,id ,text ,state ,corrected) spec))
        (b/test-voice-corpus-add corpus id text)
        (b/voice-corpus-flag)
        (with-current-buffer (find-file-noselect (expand-file-name "review.org" corpus))
          (goto-char (org-find-property "VOICE_ID" id))
          (when corrected
            (re-search-forward "^#\\+begin_corrected\n")
            (delete-region (point) (line-end-position))
            (insert corrected))
          (when state
            (let ((org-inhibit-logging t))
              (org-back-to-heading)
              (cl-letf (((symbol-function 'org-add-log-note) #'ignore))
                (org-todo state)))))))
    (let ((dataset (expand-file-name "dataset" corpus)))
      (make-directory dataset)
      (with-temp-file (expand-file-name "stale.wav" dataset) (insert "old"))
      (should (= 2 (b/voice-corpus-export dataset)))
      (should (equal (b/test-file-string (expand-file-name "metadata.jsonl" dataset))
                     (concat "{\"file_name\":\"20261220T120000-001.wav\",\"transcription\":\"First, corrected line.\"}\n"
                             "{\"file_name\":\"20261220T120000-004.wav\",\"transcription\":\"föur\"}\n")))
      (should (equal (directory-files dataset nil directory-files-no-dot-files-regexp)
                     '("20261220T120000-001.wav" "20261220T120000-004.wav" "metadata.jsonl")))
      (should (equal "RIFF fake wav 20261220T120000-001"
                     (b/test-file-string (expand-file-name "20261220T120000-001.wav" dataset))))
      ;; A directory with anything else in it is not overwritten.
      (with-temp-file (expand-file-name "notes.txt" dataset) (insert "mine"))
      (should-error (b/voice-corpus-export dataset) :type 'user-error)
      (should (file-exists-p (expand-file-name "notes.txt" dataset))))))

(defvar b/ripgrep-main-target)
(defvar b/ripgrep-main-ignore-paths)
(declare-function b/ripgrep-main "b-ripgrep")
(ert-deftest b-ripgrep-test-main-without-target-searches-project-root ()
  "With `b/ripgrep-main-target' nil, `b/ripgrep-main' searches the
current buffer's project root and leaves the target nil."
  (require 'b-ripgrep)
  (let* ((root (file-name-as-directory (make-temp-file "b-ripgrep-ert-" t)))
         (project-find-functions (list (lambda (_dir) (cons 'transient root))))
         (b/ripgrep-main-target nil)
         (b/ripgrep-main-ignore-paths nil)
         searched-in)
    (unwind-protect
        (progn
          (cl-letf (((symbol-function 'compilation-start)
                     (lambda (&rest _) (setq searched-in default-directory))))
            (let ((default-directory "/"))
              (b/ripgrep-main "needle")))
          (should (equal root searched-in))
          (should-not b/ripgrep-main-target))
      (delete-directory root t))))

(ert-deftest b-org-test-wprintidle-socket-path-xdg ()
  "Socket path uses $XDG_RUNTIME_DIR when set."
  (let ((process-environment (cons "XDG_RUNTIME_DIR=/run/user/12345"
                                   process-environment)))
    (should (equal "/run/user/12345/wprintidle-c.sock"
                   (b/wprintidle-socket-path)))))

(ert-deftest b-org-test-wprintidle-socket-path-tmp-fallback ()
  "Socket path falls back to /tmp/wprintidle-c-<uid>.sock without XDG_RUNTIME_DIR."
  (let ((process-environment
         (cl-remove-if (lambda (e) (string-prefix-p "XDG_RUNTIME_DIR=" e))
                       process-environment)))
    (should (equal (format "/tmp/wprintidle-c-%d.sock" (user-uid))
                   (b/wprintidle-socket-path)))))

(ert-deftest b-org-test-parse-wprintidle-response-seconds ()
  "A numeric line parses to a float."
  (should (equal 42.0 (b/parse-wprintidle-response "42\n"))))

(ert-deftest b-org-test-parse-wprintidle-response-active ()
  "\"0\\n\" means active user -> 0.0, not nil."
  (should (equal 0.0 (b/parse-wprintidle-response "0\n"))))

(ert-deftest b-org-test-parse-wprintidle-response-garbage ()
  "Non-numeric / empty input returns nil."
  (should (equal nil (b/parse-wprintidle-response "")))
  (should (equal nil (b/parse-wprintidle-response "garbage\n"))))

(ert-deftest b-org-test-wayland-idle-seconds-fake-daemon ()
  "b/wayland-idle-seconds returns the daemon's reply.

Mimics wprintidle-c-daemon behavior: accepts a connection, replies
to QUERY_SECONDS with a single line, and immediately closes the
connection.  Regression test: the reply used to be discarded when
the connection was already closed by the time `accept-process-output'
returned, so seat-level idle was never reported."
  (skip-unless (featurep 'make-network-process '(:family local)))
  (let* ((runtime-dir (make-temp-file "wprintidle-ert-" t))
         (sock (expand-file-name "wprintidle-c.sock" runtime-dir))
         (process-environment
          (cons (concat "XDG_RUNTIME_DIR=" runtime-dir)
                process-environment))
         (queries nil)
         (server
          (make-network-process
           :name "wprintidle-ert-server"
           :server t
           :family 'local
           :service sock
           :noquery t
           :sentinel
           (lambda (proc _event)
             (when (and (process-live-p proc)
                        (not (process-contact proc :server)))
               (set-process-filter
                proc
                (lambda (p s)
                  (push s queries)
                  ;; Reply once and close the connection, like
                  ;; wprintidle-c-daemon does.
                  (process-send-string p "42\n")
                  (delete-process p))))))))
    (unwind-protect
        (progn
          (should (equal 42.0 (b/wayland-idle-seconds)))
          (should (equal "QUERY_SECONDS\n" (string-join queries))))
      (when (process-live-p server)
        (delete-process server))
      (delete-directory runtime-dir :recursive))))

(defvar runbook-mode)
(ert-deftest b-runbook-test-mode-only-where-asked ()
  "`runbook-mode' is available, turned on by a file's mode cookie only."
  (require 'b-runbook)
  (should (commandp 'runbook-mode))
  ;; *runbook* goes where *compilation* goes.
  (let ((entry (cl-find-if (lambda (entry) (and (stringp (car entry))
                                                (string-match-p (car entry) "*runbook*")))
                           display-buffer-alist)))
    (should entry)
    (should (memq 'b/display-buffer-use-dedicated-frame (cadr entry)))
    (should (equal (alist-get 'reusable-frames (cddr entry)) 'visible)))
  (let* ((dir (make-temp-file "b-runbook-ert-" t))
         (plain (expand-file-name "plain.org" dir))
         (book (expand-file-name "book.org" dir)))
    (unwind-protect
        (progn
          (with-temp-file plain (insert "* TODO Plain\n"))
          (with-temp-file book
            (insert "# -*- mode: org; mode: runbook -*-\n* TODO Step\n"))
          (with-current-buffer (find-file-noselect plain)
            (unwind-protect (should-not (bound-and-true-p runbook-mode))
              (kill-buffer)))
          (with-current-buffer (find-file-noselect book)
            (unwind-protect (should runbook-mode)
              (kill-buffer))))
      (delete-directory dir t))))

(defvar direnv--active-directory)
(defvar direnv-mode)
(declare-function direnv--maybe-update-environment "direnv")
(declare-function direnv-mode "direnv")
(declare-function binarin/direnv--window-changed "b-direnv")
(ert-deftest b-direnv-test-checks-on-window-change-and-save ()
  "direnv checks on window buffer changes and saves, not on every command."
  (require 'b-direnv)
  (direnv-mode -1)
  (unwind-protect
      (b-direnv-test--checks)
    ;; Later tests save files and have no direnv executable.
    (direnv-mode -1)))

(defun b-direnv-test--checks ()
  (should-not (memq #'binarin/direnv--window-changed
                    (default-value 'window-buffer-change-functions)))
  (direnv-mode 1)
  (should (memq #'binarin/direnv--window-changed
                (default-value 'window-buffer-change-functions)))
  (should (memq #'binarin/direnv--window-changed
                (default-value 'window-selection-change-functions)))
  (should-not (memq #'direnv--maybe-update-environment
                    (default-value 'post-command-hook)))
  (let* ((dir (file-name-as-directory (make-temp-file "b-direnv-ert-" t)))
         (other (file-name-as-directory (make-temp-file "b-direnv-ert-" t)))
         (new-dir (file-name-as-directory (expand-file-name "new" other)))
         (exported nil)
         (direnv--active-directory nil)
         ;; Batch Emacs skips redisplay, and with it window change functions.
         (redisplay-skip-initial-frame nil)
         (create-lockfiles nil)
         (show (lambda (file)
                 (setq buffer-file-name file)
                 (set-window-buffer (selected-window) (current-buffer))
                 (redisplay))))
    (unwind-protect
        (save-window-excursion
          (cl-letf (((symbol-function 'direnv--export)
                     (lambda (directory) (push directory exported) nil))
                    ((symbol-function 'y-or-n-p) (lambda (&rest _) t)))
            (with-temp-buffer
              (funcall show "/ssh:b-direnv-ert:/src/main.rs")
              (should-not exported)
              (setq buffer-file-name nil))
            (with-temp-buffer
              (funcall show (expand-file-name "a.txt" dir))
              (should (equal (list dir) exported))
              (setq buffer-file-name (expand-file-name "b.txt" other))
              (run-hooks 'post-command-hook)
              (redisplay)
              (should (equal (list dir) exported))
              (should-not (file-directory-p new-dir))
              (write-file (expand-file-name "c.txt" new-dir))
              (should (equal (list new-dir dir) exported))
              (set-buffer-modified-p nil))))
      (delete-directory dir t)
      (delete-directory other t))))
