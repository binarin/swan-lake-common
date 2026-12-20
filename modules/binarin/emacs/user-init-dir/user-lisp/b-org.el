;; -*- lexical-binding: t; -*-
(cl-eval-when (compile load eval)
  (provide 'org-mouse))

(require 'org)
(require 'org-capture)
(require 'org-tempo)
(require 'cl-lib)
(require 'org-protocol)
(require 'org-clock)
(require 'org-archive)
(require 'org-agenda)
(require 'l-lib)
(require 'b-visual)
(require 'ox)
(require 'b-wprintidle)
(require 'zwanenzang)


(setf org-startup-folded 'show2levels
      org-startup-shrink-all-tables t
      org-cycle-separator-lines 0
      org-fold-catch-invisible-edits 'smart
      org-hide-block-startup t
      org-log-into-drawer "LOGBOOK")

(setf org-todo-keywords
      '((sequence "TODO(t)" "NEXT(n!)" "|" "DONE(d!)")
	(sequence "|" "CNCL(c@)")
	(sequence "WAIT(w!/!)" "|")
	;; zwanenzang tickets: an agent works on it / it awaits my review.
	(sequence "AGNT(a!)" "REVW(r!)" "|")))

;; A parent cannot be marked done while a child heading is still open.
(setf org-enforce-todo-dependencies t)

(b/with-zenburn
  (setf org-todo-keyword-faces
	`(("TODO" . ,zenburn-red)
	  ("NEXT" . ,zenburn-cyan)
	  ("DONE" . ,zenburn-green-3)
	  ("WAIT" . ,zenburn-orange)
	  ("AGNT" . ,zenburn-blue)
	  ("REVW" . ,zenburn-magenta)
	  ("CNCL" . ,zenburn-fg-05)
	  ;; Runbook steps (swan-lake-common tools/runbook) that failed: red
	  ;; like TODO, but inverted, so a failure is told apart at a glance.
	  ("FAIL" . (:foreground ,zenburn-bg :background ,zenburn-red+1 :weight bold)))))

;; Runbook steps the agent added late carry :new: until their first run.
(b/with-zenburn
  (setf (alist-get "new" org-tag-faces nil nil #'equal)
	`(:foreground ,zenburn-bg :background ,zenburn-yellow :weight bold)))

(setf org-fast-tag-selection-single-key t
      org-tag-alist '(("PROJ" . ?p)))

(setf org-clock-in-switch-to-state "NEXT")

(setf org-refile-use-outline-path 'file
      org-outline-path-complete-in-steps nil
      org-refile-allow-creating-parent-nodes 'confirm)


(setf org-archive-location "~/org/archive.org::* From %s"
      org-archive-subtree-save-file-p t)

(setf org-default-notes-file (concat org-directory "/notes.org"))

(require 'notifications)



(defvar b/anki-capture-note-type "Basic")
(defvar b/anki-capture-note-target nil)

;;;###autoload
(defun b/anki-capture-location (&optional select)
  (interactive "P")
  (if (or (equal select '(4))
          (not (markerp b/anki-capture-note-target)))
      (let ((org-agenda-files nil)
            (org-refile-targets '((("~/org/anki.org") . (:maxlevel . 2)))))
        (org-refile '(4))
        (org-fold-reveal '(4))
        (setf b/anki-capture-note-target (point-marker)))
    (org-goto-marker-or-bmk b/anki-capture-note-target)
    (org-fold-reveal '(4))))

(defmacro b/pipe (expr &rest forms)
  (declare (indent 1))
  `(let ((it ,expr))
     ,@(cl-loop
        for form in forms
        if (functionp form)
        collect `(setf it (funcall ,form it))
        collect `(setf it ,form))
     it))

(defun b/org-capture-init-indent-stripped (&optional new-prefix)
  (when-let* ((init (org-capture-get :initial))
              (stripped (b/strip-indentation (concat "\n" init))))
    (when new-prefix
      (setf
       stripped
       (b/pipe stripped
         (string-split it "\n")
         (mapcar (lambda (ln) (concat new-prefix ln)) it)
         (string-join it "\n"))))
    stripped))

(defvar b/anki-basic-card-template
  `("anki-editor card" entry (function b/anki-capture-location)
    ,(b/strip-indentation "
        * %?
          :PROPERTIES:
          :ANKI_NOTE_TYPE: %(progn b/anki-capture-note-type)
          :capture-location: %a
          :capture-timestamp: %U
          :END:

        %(b/org-capture-init-indent-stripped \"  \")
      ")
    :hook org-fold-hide-drawer-all
    :prepare-finalize b/org-remove-empty-properties-from-capture
    :after-finalize b/org-capture-fold-after))

;;;###autoload
(defun b/org-capture-to-ripgrep-elisp-form (arg)
  "Capture a `b/ripgrep-main' form as a clock note.
Without prefix: pre-fill from region/symbol at point.
With \\[universal-argument] (C-u): edit just the query string.
With \\[universal-argument] \\[universal-argument] (C-u C-u): edit the full s-expression."
  (interactive "P")
  (let* ((default-str (or (b/active-region-or-symbol-at-point) ""))
         (default-form (format "(b/ripgrep-main %s)" (prin1-to-string default-str)))
         (captured
          (cond
           ((equal arg '(16))  ;; C-u C-u — edit the whole form
            (read-from-minibuffer "Form: " default-form))
           ((equal arg '(4))   ;; C-u — edit just the query
            (let ((query (read-from-minibuffer "Query: " default-str)))
              (format "(b/ripgrep-main %s)" (prin1-to-string query))))
           (t                  ;; no prefix — use default as-is
            default-form))))
    (org-capture-string captured "bZ")))

(defvar b/murmur-asset-tag-regexp nil
  "Regexp matching the other host name that murmur's home is local on.
nil: only the host named \"murmur\".")

(defvar b/work-org-file nil
  "Work org file, relative to `b/murmur-home-path'.
The \"bl\" and \"bls\" capture templates file into it; nil: no such templates.")

;;; Voice corpus: voxtype's recordings and whisper's raw text, which
;;; voice-corpus-proxy (swan-lake) keeps as raw/ID.wav and raw/ID.json in
;;; `b/voice-corpus-directory', with `latest' linking to the newest JSON.
;;; Only the latest transcription can be flagged.  A flagged entry in
;;; review.org goes TODO -> DONE once its corrected block is right, or CNCL
;;; when the recording is unusable; the export takes DONE entries only.

(defvar b/voice-corpus-directory "~/.local/share/voice-corpus"
  "The voice corpus voice-corpus-proxy writes.
Without its `latest' the flag commands do nothing, so the niri binds that
call them are harmless on machines without a corpus.")

(defun b/voice-corpus-file (name)
  (expand-file-name name b/voice-corpus-directory))

(defun b/voice-corpus-review-file ()
  "The corpus's review.org, created with its header when missing."
  (let ((file (b/voice-corpus-file "review.org")))
    (unless (file-exists-p file)
      (make-directory (file-name-directory file) t)
      (with-temp-file file
        ;; The configuration folds blocks on visit; here the blocks are the
        ;; content.
        (insert "#+TITLE: Voice corpus review\n#+STARTUP: showblocks\n\n")))
    file))

(defun b/voice-corpus-read-json (file)
  (with-temp-buffer
    (insert-file-contents file)
    (json-parse-buffer :object-type 'plist :null-object nil)))

(defun b/voice-corpus-latest ()
  "The latest transcription's metadata as a plist, or nil without one."
  (let ((latest (b/voice-corpus-file "latest")))
    (when (file-exists-p latest)
      (b/voice-corpus-read-json latest))))

(defun b/voice-corpus-flagged-p (id)
  (let ((file (b/voice-corpus-file "review.org")))
    (and (file-exists-p file)
         (with-current-buffer (find-file-noselect file)
           (org-with-wide-buffer
            (org-find-property "VOICE_ID" id))))))

;; Whisper's text goes in by `b/voice-corpus-capture-fill', not through the
;; template: org-capture would expand %-escapes in it.
(defun b/voice-corpus-capture-template ()
  (let ((id (plist-get (or (b/voice-corpus-latest)
                           (user-error "No voice corpus transcription to flag"))
                       :id)))
    (b/strip-indentation (format "
        * TODO
        :PROPERTIES:
        :VOICE_ID: %s
        :END:
        [[file:raw/%s.wav][%s.wav]] [[file:raw/%s.json][%s.json]]

        #+begin_original
        #+end_original

        #+begin_corrected
        #+end_corrected
      " id id id id id))))

(defun b/voice-corpus-capture-fill ()
  "Fill the captured entry from its raw JSON; leave point in the corrected block."
  (goto-char (point-min))
  (let* ((id (org-entry-get nil "VOICE_ID"))
         (meta (b/voice-corpus-read-json (b/voice-corpus-file (format "raw/%s.json" id))))
         (text (string-trim (or (plist-get meta :text) "")))
         (block (if (string-empty-p text) "" (concat (org-escape-code-in-string text) "\n")))
         (summary (string-trim (replace-regexp-in-string "[ \t\n]+" " " text))))
    (org-edit-headline (if (string-empty-p summary)
                           id
                         (truncate-string-to-width summary 60 nil nil "…")))
    (re-search-forward "^#\\+end_original$")
    (goto-char (match-beginning 0))
    (insert block)
    (re-search-forward "^#\\+end_corrected$")
    (goto-char (match-beginning 0))
    (save-excursion (insert block))))

(defun b/voice-corpus-notify (body)
  (message "Voice corpus: %s" body)
  (ignore-errors (notifications-notify :title "Voice corpus" :body body)))

;;;###autoload
(defun b/voice-corpus-flag ()
  "File the latest transcription in review.org, without showing it."
  (interactive)
  (when-let* ((meta (b/voice-corpus-latest))
              (id (plist-get meta :id)))
    (if (b/voice-corpus-flagged-p id)
        (b/voice-corpus-notify (format "%s is flagged already" id))
      (save-window-excursion
        (org-capture nil "vf"))
      (b/voice-corpus-notify (format "flagged %s" id)))))

;;;###autoload
(defun b/voice-corpus-flag-edit (&optional frame)
  "Capture the latest transcription with point in its corrected block.
With FRAME, in a capture frame of its own (for a key bind outside Emacs)."
  (interactive)
  (when-let* ((meta (b/voice-corpus-latest))
              (id (plist-get meta :id)))
    (cond
     ((b/voice-corpus-flagged-p id)
      (b/voice-corpus-notify (format "%s is flagged already" id)))
     (frame (b/full-frame-org-capture "ve"))
     (t (org-capture nil "ve")))))

(defun b/voice-corpus-corrected-text ()
  "The corrected block of the entry at point, whitespace collapsed, or nil."
  (save-excursion
    (org-back-to-heading t)
    (let ((end (org-entry-end-position))
          (case-fold-search t))
      (when (re-search-forward "^[ \t]*#\\+begin_corrected[ \t]*\n" end t)
        (let ((beg (point)))
          (when (re-search-forward "^[ \t]*#\\+end_corrected[ \t]*$" end t)
            (let ((text (string-trim
                         (replace-regexp-in-string
                          "[ \t\n]+" " "
                          (org-unescape-code-in-string
                           (buffer-substring-no-properties beg (match-beginning 0)))))))
              (unless (string-empty-p text) text))))))))

;;;###autoload
(defun b/voice-corpus-export (directory)
  "Write review.org's DONE entries to DIRECTORY as an audiofolder dataset.
DIRECTORY gets metadata.jsonl (file_name, transcription) and the wavs
beside it.  What was there before is replaced, and DIRECTORY must hold
nothing but such an export.  Returns the number of entries written."
  (interactive
   (list (read-directory-name "Export the voice corpus to: "
                              (file-name-as-directory b/voice-corpus-directory)
                              nil nil "dataset")))
  (let ((directory (file-name-as-directory (expand-file-name directory)))
        rows skipped)
    (with-current-buffer (find-file-noselect (b/voice-corpus-review-file))
      (org-with-wide-buffer
       (org-map-entries
        (lambda ()
          (let* ((id (org-entry-get nil "VOICE_ID"))
                 (wav (and id (b/voice-corpus-file (format "raw/%s.wav" id))))
                 (text (b/voice-corpus-corrected-text)))
            (cond
             ((not id) (push (format "%s: no VOICE_ID" (org-get-heading t t t t)) skipped))
             ((not (file-exists-p wav)) (push (format "%s: no %s" id wav) skipped))
             ((not text) (push (format "%s: empty corrected block" id) skipped))
             (t (push (list id wav text) rows)))))
        "TODO=\"DONE\"" 'file)))
    (when (file-exists-p directory)
      (let ((foreign (cl-remove-if
                      (lambda (f) (or (equal f "metadata.jsonl") (string-suffix-p ".wav" f)))
                      (directory-files directory nil directory-files-no-dot-files-regexp))))
        (when foreign
          (user-error "%s holds more than an export: %s" directory (string-join foreign ", ")))
        (dolist (f (directory-files directory t directory-files-no-dot-files-regexp))
          (delete-file f))))
    (make-directory directory t)
    (let ((coding-system-for-write 'utf-8-unix))
      (with-temp-file (expand-file-name "metadata.jsonl" directory)
        (pcase-dolist (`(,id ,wav ,text) (reverse rows))
          (let ((name (concat id ".wav")))
            (copy-file wav (expand-file-name name directory) t)
            (insert (json-serialize `((file_name . ,name) (transcription . ,text))) "\n")))))
    (message "Voice corpus: exported %d to %s%s" (length rows) directory
             (if skipped
                 (format "; skipped %d: %s" (length skipped) (string-join (nreverse skipped) "; "))
               ""))
    (length rows)))

(defvar b/org-audio-process nil)

(defun b/org-play-audio-file (file &optional _link)
  "Play FILE in the background, stopping what the last link started.
pw-play where PipeWire is, else the desktop's default application."
  (when (process-live-p b/org-audio-process)
    (delete-process b/org-audio-process))
  (setf b/org-audio-process
        (start-process "org-audio" nil
                       (if (executable-find "pw-play") "pw-play" "xdg-open")
                       (expand-file-name file))))

(add-to-list 'org-file-apps '("\\.wav\\'" . b/org-play-audio-file))

(defvar b/murmur-home-path (if (and b/murmur-asset-tag-regexp
                                    (string-match-p b/murmur-asset-tag-regexp (system-name)))
                               (expand-file-name "~")
                             (pcase (system-name)
                               ("murmur" (expand-file-name "~"))
                               (_ "/rpc:murmur:~"))))

(setf org-capture-templates
      `(("a" ,@b/anki-basic-card-template)
        ("t" "TODO" entry (file "~/org/refile.org")
	 ,(b/strip-indentation "
           * %?
             :PROPERTIES:
             :ID: %(org-id-new)
             :capture-clocked: %K
             :capture-location: %a
             :capture-timestamp: %U
             :END:

             %i
          ")
	 :hook org-fold-hide-drawer-all
	 :prepare-finalize b/org-remove-empty-properties-from-capture
	 :after-finalize b/org-capture-fold-after
	 )
	("s" "Start working on a task" entry (file "~/org/refile.org")
	 ,(b/strip-indentation "
           * NEXT %?
             :PROPERTIES:
             :ID: %(org-id-new)
             :capture-clocked: %K
             :capture-location: %a
             :capture-timestamp: %U
             :END:

             %i
          ")
	 :clock-in t
	 :clock-keep t
         :clock-resume t ;; only for cancel case
	 :hook org-fold-hide-drawer-all
	 :prepare-finalize b/org-remove-empty-properties-from-capture
	 :after-finalize b/org-capture-fold-after
	 )
	("z" "Add note to a running clock" plain (clock)
	 "  - %U %?")
	("Z" "Add note to a running clock (pre-fill/immediate finish)" plain (clock)
	 "  - %U %i"
	 :immediate-finish t)
	("bZ" "Add note to a running clock, list with checkbox, as start (pre-fill/immediate finish)" checkitem (function b/org-bZ-capture-target)
	 "  - [ ] %U %i"
	 :immediate-finish t)
	("r" "Add note to an interactively selected task"
         plain (function b/org-goto-heading-and-go-inside)
	 "  - %U %?")
	("l" "Capture link" entry (file "~/org/refile.org")
	 ,(b/strip-indentation "
           * %a
             :PROPERTIES:
             :ID: %(org-id-new)
             :capture-clocked: %K
             :capture-timestamp: %U
             :END:

             %i
          ")
	 :immediate-finish t
	 :prepare-finalize
	 (lambda ()
	   (b/org-remove-empty-properties-from-capture)
	   (ignore-errors
	     (notifications-notify :title "Link captured"
				   :body (caar org-stored-links)))))
        ("cl" "capture link to a clocked task" plain (clock)
         "%a %U\n%i"
         :immediate-finish t
         :prepare-finalize
         (lambda ()
           (ignore-errors
             (notifications-notify :title "Link captured"
                                   :body (format "for task: %s\n%s"
                                                 org-clock-heading
                                                 (caar org-stored-links))))))
        ("cp" "capture clipboard to a clocked task" plain (clock)
         "%(progn (shell-command-to-string \"wl-paste -p\")) %U"
         :immediate-finish t
         :prepare-finalize
         (lambda ()
           (ignore-errors
             (notifications-notify :title "Note captured"
                                   :body (format "for task: %s" org-clock-heading)))))
        ,@(when b/work-org-file
            `(("bl" "b.capture link" entry (file+headline ,(file-name-concat b/murmur-home-path b/work-org-file) "Refile")
	 ,(b/strip-indentation "
           * %a
             :PROPERTIES:
             :ID: %(org-id-new)
             :capture-clocked: %K
             :capture-timestamp: %U
             :END:

             %i
          ")
	 :immediate-finish t
	 :prepare-finalize
	 (lambda ()
	   (b/org-remove-empty-properties-from-capture)
	   (ignore-errors
	     (notifications-notify :title "Link captured"
				   :body (caar org-stored-links)))))
	("bls" "b.start working on a task from capture" entry
         (file+headline ,(file-name-concat b/murmur-home-path b/work-org-file) "Refile")
	 ,(b/strip-indentation "
           * NEXT %a
             :PROPERTIES:
             :ID: %(org-id-new)
             :capture-clocked: %K
             :capture-timestamp: %U
             :END:

             %i
          ")
	 :immediate-finish t
	 :clock-in t
	 :clock-keep t
         :clock-resume t ;; only for cancel case
	 :hook org-fold-hide-drawer-all
	 :prepare-finalize (lambda ()
	   (b/org-remove-empty-properties-from-capture)
	   (ignore-errors
	     (notifications-notify :title "Link captured"
				   :body (caar org-stored-links))))
	 :after-finalize b/org-capture-fold-after)))
        ("v" "Voice corpus: flag the latest transcription")
        ("vf" "Flag it for correction" entry (file b/voice-corpus-review-file)
         (function b/voice-corpus-capture-template)
         :hook b/voice-corpus-capture-fill
         :empty-lines-before 1
         :immediate-finish t)
        ("ve" "Flag and correct it now" entry (file b/voice-corpus-review-file)
         (function b/voice-corpus-capture-template)
         :hook b/voice-corpus-capture-fill
         :empty-lines-before 1)
        ("P" "Capture clipboard contents" entry (file "~/org/refile.org")
         ,(b/strip-indentation "
           * %i
             :PROPERTIES:
             :ID: %(org-id-new)
             :capture-clocked: %K
             :capture-timestamp: %U
             :END:

             %(progn b/org-capture-gui-selection--body)
          ")
         :immediate-finish t
         :prepare-finalize
         (lambda ()
           (b/org-remove-empty-properties-from-capture)
           (ignore-errors
             (notifications-notify :title "Clipboard captured"
			           :body (org-get-heading)))))))

(defun b/org-capture-fold-after ()
  (unless org-note-abort
    (with-current-buffer (org-capture-get :buffer)
      (let ((pt (org-capture-get :insertion-point)))
	(when pt
	  (org-with-point-at pt
	    (pcase (org-get-property-block pt)
	      (`(,_ . ,_)
     	       (save-restriction
		 (when (re-search-forward org-property-drawer-re)
		   (goto-char (match-beginning 0))
		   (org-fold-hide-drawer-toggle t)))))
	    (org-fold-hide-entry)))))))

(setf org-agenda-files
      (when (file-exists-p "~/org")
	(cl-loop for file in '("personal.org" "refile.org" "ference.org" "maybe.org" "caldav.org" "swan-lake.org")
		 for full = (file-name-concat "~/org" file)
		 if (file-exists-p full)
		 collect full)))
(setf org-refile-targets '((org-agenda-files . (:maxlevel . 5))))

(setf org-agenda-window-setup 'other-tab
      org-agenda-restore-windows-after-quit t
      org-agenda-todo-ignore-with-date t)

(setf org-agenda-custom-commands
      `(("w" agenda ""
	 ((org-agenda-start-day "-1d")
	  (org-agenda-start-on-weekday nil)))
        ("a"
         ((agenda ""
                  ((org-agenda-span 'day)))
          (tags-todo "-agenda_hide-REFILE+TODO=\"NEXT\""
                     ((b/agenda-prepend-parent t)
                      (org-agenda-overriding-header "Tasks:")
                      (org-agenda-hide-tags-regexp ,(rx (or "PROJ")))
                      (org-agenda-sorting-strategy '(priority-down category-keep))))
          (stuck "")
          (tags "REFILE/-DONE-CNCL"
                ((org-agenda-overriding-header "Items to refile:"))))
         ((org-agenda-compact-blocks t)))))

(setf org-stuck-projects '("+PROJ-agenda_hide/+TODO" ("NEXT")))
(setf org-tags-exclude-from-inheritance '("PROJ"))
(setf org-tags-column -118)
(setf org-ellipsis "…")

(setf org-export-with-sub-superscripts '{}
      org-pretty-entities t
      org-pretty-entities-include-sub-superscripts nil)


(setf org-lowest-priority ?D
      org-highest-priority ?A
      org-default-priority ?C)

(setf org-src-window-setup 'current-window
      org-src-ask-before-returning-to-edit-buffer nil)

(add-to-list 'org-structure-template-alist '("m" . "SRC emacs-lisp"))

(require 'org-keys)
(setf org-use-speed-commands t)

(defun b/set-org-speed-command (key form)
  (setf (alist-get key org-speed-commands) form))

(defmacro b/set-org-speed-commands (&rest pairs)
  (declare (indent 0))
  `(progn
     ,@(cl-loop for (key form) on pairs by #'cddr
		collect `(b/set-org-speed-command ,key ',form))))

(b/set-org-speed-commands
  "a" (org-archive-subtree-default)
  "d" (org-todo 'done)
  "c" (org-todo "CNCL")
  "J" (org-refile '(4))
  "i" (org-clock-in)
  "k" (progn)
  "o" (b/org-open-first-link-at-point)
  "m" (b/org-roam-refile-without-id)
  "M" (org-roam-extract-subtree))

(setf org-protocol-default-template-key "l")

(require 'org-roam)
(require 'org-roam-dailies)

(defun b/org-roam-format (node)
  (if (eql 0 (org-roam-node-level node))
      (org-roam-node-title node)
    (format "%s %s"
            (propertize (format "[%s]" (org-roam-node-file-title node))
                        'face 'org-agenda-dimmed-todo-face)
            (org-roam-node-title node))))
(setf org-roam-node-display-template 'b/org-roam-format)

(defun b/org-roam-refile-without-id ()
  (interactive)
  (when-let* ((target (org-roam-node-read nil nil nil 'require-match)))
    (org-delete-property "ID")
    (org-roam-refile target)))

(setq org-roam-dailies-capture-templates
      '(("d" "default" entry
         "* %<%H:%M:%S>: %?"
         :target (file+head "%<%Y-%m-%d>.org"
                            "#+title: %<%Y-%m-%d>\n"))))


(setf org-roam-directory (file-truename "~/org/roam"))
(setf org-roam-dailies-directory "daily/")

(defun b/org-remove-empty-properties-from-capture ()
  (interactive)
  (cl-loop for property in '("capture-clocked" "capture-location")
	   for val = (org-entry-get (point) property)
	   when (equal "" val)
	   do (org-entry-delete nil property)))

(defun b/clock-out-on-screen-lock ()
  (when (org-clocking-p)
    (org-clock-out)
    (org-save-all-org-buffers)))

;;;###autoload
(defun b/org-goto-last-capture ()
  (interactive)
  (org-goto-marker-or-bmk org-capture-last-stored-marker))

;;;###autoload
(defun b/org-save-and-push-files ()
  (interactive)
  (save-some-buffers t)
  (let* ((default-directory "~/org")
	 (buffer-name "*Pushing org changes*")
	 (display-buffer-alist `((,(rx bol (literal buffer-name) eol)
				  (display-buffer-no-window)))))
    (message "Syncing org mode changes.")
    (async-shell-command "./push.sh" buffer-name)))

(defun b/full-frame-org-capture--handle-delete-frame (frame)
  (when-let* ((buffer (frame-parameter frame 'b/full-frame-org-capture-buffer)))
    (when (buffer-live-p buffer)
      (with-current-buffer buffer
        (message "Killing capture %s" buffer)
        (org-capture-kill)))))

(add-hook 'delete-frame-functions #'b/full-frame-org-capture--handle-delete-frame)

;;;###autoload
(defun b/full-frame-clock-in-select ()
  (let ((frame (make-frame '((name . "*org-clock-in - Emacs(float)*")
                             (width . 119)
                             (height . 30)))))
    (unwind-protect
        (with-selected-frame frame
          (let ((display-buffer-alist `((,(rx "*Clock Task Select*")
                                         (display-buffer-full-frame)))))
            (b/org-clock-in-select)))
      (delete-frame frame))))

(defmacro b/with-org-capture-frame (&rest body)
  "BODY should leave org-capture buffer as current"
  (declare (indent 0))
  (let ((frame-var (gensym)))
    `(let  ((,frame-var (make-frame '((name . "*org-capture - Emacs(float)*"))))
	    (display-buffer-alist (cons (list (rx bol "CAPTURE-")
					      '(display-buffer-full-frame))
					display-buffer-alist)))
       (with-selected-frame ,frame-var
	 ,@body
         (modify-frame-parameters ,frame-var (list (cons 'b/full-frame-org-capture-buffer (current-buffer))))
	 (add-hook 'kill-buffer-hook
	           #'(lambda ()
                       (modify-frame-parameters ,frame-var '((b/full-frame-org-capture-buffer . nil)))
	               (delete-frame ,frame-var t))
	           99 t)))))

;;;###autoload
(defun b/full-frame-org-capture (&optional keys)
  (b/with-org-capture-frame
    (when (symbolp keys)
      (setf keys (symbol-name keys))) ;; easier quoting in niri config, doesn't support raw strings in KDL
    (org-capture nil keys)))

;;;###autoload
(defun b/full-frame-org-roam-dailes-capture-today ()
  (b/with-org-capture-frame
    (org-roam-dailies-capture-today)))

;;;###autoload
(defun b/full-frame-org-note-on-running-clock ()
  (when (org-clocking-p)
    (b/with-org-capture-frame
      (org-capture nil "z"))))

;;;###autoload
(defun b/new-emacs-frame ()
  (make-frame))

;;;###autoload
(defun b/full-frame-org-agenda ()
  (let ((org-agenda-window-setup 'other-frame))
    (org-agenda nil "a")
    (setq-local org-agenda-window-setup 'other-frame)))

(defun b/org-open-first-link-at-point ()
  (interactive)
  (save-excursion
    (if-let*  ((_ (re-search-forward org-link-any-re (pos-eol) t))
               (_ (org-element-type-p
                   (save-match-data (org-element-context))
                   '(link comment comment-block node-property keyword)))
               (link (match-string 0)))
        (org-link-open-from-string link)
      (message "No link in heading."))))

(defvar b/org-capture-gui-selection--body)

;;;###autoload
(defun b/org-capture-gui-selection ()
  ;; (gui-selection-value) doesn't work on wayland, when emacs doesn't have focus
  ;; XXX it's kinda interesting that `wl-paste` hangs when emacs HAS focus.
  (let* ((selection (shell-command-to-string "wl-paste -p")) 
	 (lines (string-split (string-trim selection) "\n"))
	 (heading (string-trim-left (car lines))))

    (setf b/org-capture-gui-selection--body
	  (when (cdr lines)
	    (string-join
	     (mapcar (lambda (s) (concat "  " s)) lines) ; repeat the first line in the body too
	     "\n")))
    
    (org-capture-string heading "P")))

;;;###autoload
(defun b/org-add-note-to-clocked ()
  (interactive)
  (if  (not (org-clocking-p))
      (error "No running clock to comment on")
    (org-capture-string (read-from-minibuffer "Note for clocked task: ") "Z")))

(require 'org-caldav)
(setf org-caldav-url "https://nextcloud.lynx-lizard.ts.net/remote.php/dav/calendars/binarin"
      org-caldav-calendar-id "binarin"
      org-caldav-inbox "~/org/caldav.org"
      org-icalendar-timezone "Europe/Amsterdam"
      org-caldav-backup-file (locate-user-emacs-file "org-caldav-backup.org")
      org-caldav-files (cl-set-difference org-agenda-files '("~/org/archive.org" "~/org/caldav.org") :test #'equal)
      org-caldav-save-directory "~/org")

;;;###autoload
(defun b/org-clock-in-select ()
  (interactive)
  (org-clock-in '(4)))


(autoload 'consult-org-agenda "consult-org")

;;;###autoload
(defun b/org-goto-heading ()
  (interactive)
  (consult-org-agenda))

;;;###autoload
(defun b/org-add-note-to-selected ()
  (interactive)
  (org-capture nil "r"))

(defun b/full-frame-add-note-to-selected ()
  (b/with-org-capture-frame
    (b/org-add-note-to-selected)))

(defun b/org-goto-heading-and-go-inside ()
  (b/org-goto-heading)
  (forward-line 1))

;;;###autoload
(defun b/org-clock-out ()
  (interactive)
  (org-clock-out)
  (force-mode-line-update t))



(defvar b/agenda-prepend-parent nil)

(defun b/agenda-item-prepend-parent (item)
  (let ((marker (org-find-text-property-in-string 'org-marker item)))
    (when (markerp marker)
      (org-with-point-at marker
        (when-let* ((parent (and (= 3 (org-current-level))
                                 (org-up-heading-safe)
                                 (org-entry-get nil "ITEM")))
                    (project-text (propertize (concat "[" parent "] ")
                                              'face 'org-agenda-dimmed-todo-face)))
          (setf item (replace-regexp-in-string
                      (rx (or "NEXT" "WAIT") " " (? (regexp org-priority-regexp)) (group-n 10) (* anychar) eos)
                      project-text
                      item nil nil 10)))))
    item))

(defun b/org-agenda-finalize-prepend-parent (string)
  (if (not b/agenda-prepend-parent)
      string
    (string-join
     (mapcar 'b/agenda-item-prepend-parent
             (split-string string "\n" 'omit-nulls))
     "\n")))

(advice-add 'org-agenda-finalize-entries :filter-return 'b/org-agenda-finalize-prepend-parent)

(defvar b/org-clock-heading-file
  (file-name-concat (or (getenv "XDG_RUNTIME_DIR") "/tmp")
                    "org-mode/org-mode-clock.txt"))

(defun b/org-clock-write-heading-to-file (val)
  (with-temp-buffer
    (insert val)
    (let ((inhibit-message t))
      (write-region (point-min) (point-max) b/org-clock-heading-file))))

(defun b/org-clock-remove-heading-file ()
  (when (file-exists-p b/org-clock-heading-file)
    (delete-file b/org-clock-heading-file)))

(defun b/force-mode-line-update-all ()
  (force-mode-line-update t))

(defun b/org-clock-heading-watcher (sym newval operation where)
  (ignore sym where)
  (when (eq operation 'set)
    (b/org-clock-write-heading-to-file newval)))

(add-variable-watcher 'org-mode-line-string 'b/org-clock-heading-watcher)


(add-hook 'org-clock-out-hook 'b/org-clock-remove-heading-file)
(add-hook 'org-clock-out-hook 'b/force-mode-line-update-all)
(add-hook 'org-clock-in-hook 'b/force-mode-line-update-all)

(setf org-clock-persist 'history)
(org-clock-persistence-insinuate)
(add-hook 'org-clock-out-hook 'org-clock-save)


(setf org-clock-auto-clockout-timer 600)
(org-clock-auto-clockout-insinuate)

(defun b/org-user-idle-seconds-around (orig &rest args)
  "Advice around `org-user-idle-seconds': prefer wprintidle-c idle.
Calls ORIG with ARGS when Wayland idle is unavailable (returns nil)."
  (or (b/wayland-idle-seconds)
      (apply orig args)))

(advice-add #'org-user-idle-seconds :around
            #'b/org-user-idle-seconds-around)

(defun b/org-bZ-capture-target ()
  "Target for `bZ' capture: go to clocked task, find insertion point.
Searches for an existing plain list outside of drawers;
if found, positions at its start for prepending.
Otherwise, positions after planning info and all drawers."
  (if (not (and (markerp org-clock-hd-marker)
                (marker-buffer org-clock-hd-marker)))
      (user-error "No running clock that could be used as capture target")
    (set-buffer (marker-buffer org-clock-hd-marker))
    (widen)
    (goto-char org-clock-hd-marker)
    (let ((body-beg (line-beginning-position 2))
          (body-end (org-entry-end-position)))
      (goto-char body-beg)
      (catch 'found-list
        (while (re-search-forward (org-item-beginning-re) body-end t)
          (when-let* ((plain-list (org-element-lineage
                                   (org-element-at-point) 'plain-list t))
                      ;; Skip plain lists that are inside a drawer
                      ;; (e.g., clock notes in :LOGBOOK:).
                      ((not (org-element-lineage plain-list '(drawer) t))))
            ;; Position at start of list for prepending.
            (goto-char (org-element-property :post-affiliated plain-list))
            (save-excursion
              (goto-char (org-element-property :end plain-list))
              (unless (eobp)
                (let ((nl-count 0))
                  (save-excursion
                    (while (and (not (bobp))
                                (eq (char-before) ?\n)
                                (< nl-count 2))
                      (backward-char)
                      (setq nl-count (1+ nl-count))))
                  (insert (make-string (- 2 nl-count) ?\n)))))
            (throw 'found-list t)))
        ;; No list found outside drawers:
        ;; move past planning info, properties, logbook, and all drawers.
        (goto-char body-beg)
        (org-end-of-meta-data t)))))

(provide 'b-org)
