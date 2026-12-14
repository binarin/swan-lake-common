;;; runbook-cli-tests.el --- Review points and the runbook command -*- lexical-binding: t; -*-

;;; Commentary:

;; Review points (:REVIEW: agent) in the runner, and the batch command
;; of runbook-cli.el: status, preview, check and review.  The command runs on
;; the file the test book saved, away from the Emacs host, as it would on
;; the agent's host.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'runbook-tests)
(require 'runbook-cli)

(defconst runbook-cli-test-book "\
#+TODO: TODO NEXT FAIL AGNT | DONE CNCL
* Look around
:PROPERTIES:
:REVIEW: agent
:END:
** TODO Look
:PROPERTIES:
:ID: look
:END:
#+begin_src sh :expect contains \"seen\"
echo seen
#+end_src
* Act
** TODO Act on it
:PROPERTIES:
:ID: act
:END:
#+begin_src sh
echo acted
#+end_src
")

(defconst runbook-cli-test-matrix "\
#+TODO: TODO NEXT FAIL AGNT | DONE CNCL
* Keys
:PROPERTIES:
:MATRIX: t
:END:
#+begin: runbook-grid
#+end:
** Key a
:PROPERTIES:
:ID: a
:VAR-key: key-a
:END:
*** TODO Inspect
:PROPERTIES:
:ID: a-inspect
:REVIEW: agent
:END:
#+begin_src sh
echo \"inspect $key\"
#+end_src
*** TODO Record
:PROPERTIES:
:ID: a-record
:END:
#+begin_src sh
echo \"record $key\"
#+end_src
** Key b
:PROPERTIES:
:ID: b
:VAR-key: key-b
:END:
*** TODO Inspect
:PROPERTIES:
:ID: b-inspect
:REVIEW: agent
:END:
#+begin_src sh
echo \"inspect $key\"
#+end_src
*** TODO Record
:PROPERTIES:
:ID: b-record
:END:
#+begin_src sh
echo \"record $key\"
#+end_src
* Wrap up
** TODO Finish
:PROPERTIES:
:ID: finish
:END:
#+begin_src sh
echo done
#+end_src
")

(defun runbook-cli-test-json (&rest args)
  "Run the runbook command on ARGS and parse its JSON output."
  (json-parse-string (runbook-cli-run args) :object-type 'alist :array-type 'list
                     :null-object nil :false-object nil))

(defun runbook-cli-test-step (status target)
  "Return the step TARGET, ID or ID@ROW, of the parsed STATUS."
  (cl-loop for entry in (alist-get 'steps status)
           append (if (alist-get 'matrix entry)
                      (cl-loop for row in (alist-get 'rows entry) append (alist-get 'steps row))
                    (list entry))
           into steps
           finally return (cl-find target steps :key (lambda (step) (alist-get 'target step))
                                   :test #'equal)))

(defun runbook-cli-test-variable (variables name)
  "Return the variable NAME among the parsed VARIABLES."
  (cl-find name variables :key (lambda (variable) (alist-get 'name variable)) :test #'equal))

(defun runbook-cli-test-revert ()
  "Revert the runbook buffer as `auto-revert-mode' does after an outside write."
  (should (runbook--file-changed-p))
  (should-not (buffer-modified-p))
  (auto-revert-handler)
  (should-not (runbook--file-changed-p)))


;;; Review points

(ert-deftest runbook-cli-test-review-point-waits-on-the-agent ()
  (runbook-test-with-book runbook-cli-test-book
    ;; :REVIEW: on the phase is inherited by its step.
    (should (equal (plist-get (runbook-resolve-step "look") :review) "agent"))
    (should-not (plist-get (runbook-resolve-step "act" nil t) :review))
    (runbook-test-run "look" "seen\n" 0)
    (should (equal (runbook-test-status "look") "AGNT"))
    (should (equal (runbook-run-step-status (car runbook-test-runs)) "AGNT"))
    (should (equal (runbook-test-property "look" "VERDICT") "pass"))
    (should (string-match-p "^\\*\\* AGNT Look$" (runbook-test-disk-text file)))
    ;; AGNT blocks the next step, which can still run out of order.
    (should (member "blocked by step look (AGNT): it waits on the agent; C-u C-c C-c runs out of order"
                    (plist-get (runbook-resolve-step "act") :problems)))
    (let ((ahead (runbook-resolve-step "act" nil t)))
      (should-not (plist-get ahead :problems))
      (should (plist-get ahead :out-of-order)))
    (let ((runbook-run-function (runbook-test-runner (cons "acted\n" 0))))
      (runbook--start (current-buffer) (runbook-resolve-step "act" nil t)))
    (should (equal (runbook-test-status "act") "DONE"))))

(ert-deftest runbook-cli-test-failing-review-point-fails ()
  (runbook-test-with-book runbook-cli-test-book
    (runbook-test-run "look" "nothing\n" 0)
    (should (equal (runbook-test-status "look") "FAIL"))
    (runbook-test-run "look" "seen\n" 0)
    (should (equal (runbook-test-status "look") "AGNT"))))

(ert-deftest runbook-cli-test-review-point-in-a-matrix-row ()
  (runbook-test-with-book runbook-cli-test-matrix
    (runbook-test-run "a-inspect" "inspect key-a\n" 0)
    (runbook-test-run "b-inspect" "inspect key-b\n" 1)
    (should (equal (runbook-test-status "a-inspect") "AGNT"))
    (should (equal (runbook-test-status "b-inspect") "FAIL"))
    ;; Only its own row waits; the grid shows it.
    (should (plist-get (runbook-resolve-step "a-record") :blocked-by))
    (should (string-match-p "\\[\\[runbook-step:a-inspect\\]\\[AGNT\\]\\]" (runbook-test-disk-text file)))))

(ert-deftest runbook-cli-test-unknown-reviewer-is-refused ()
  (runbook-test-with-book (string-replace ":REVIEW: agent" ":REVIEW: human" runbook-cli-test-book)
    (should (member ":REVIEW: human: only agent reviews a step"
                    (plist-get (runbook-resolve-step "look") :problems)))))

(ert-deftest runbook-cli-test-a-new-run-clears-the-review ()
  (runbook-test-with-book runbook-cli-test-book
    (runbook-test-run "look" "seen\n" 0)
    (runbook-cli-run (list "review" file "look" "--accept"))
    (runbook-cli-test-revert)
    (should (equal (runbook-test-property "look" "REVIEWED_BY") "agent"))
    (runbook-test-run "look" "seen\n" 0)
    (should (equal (runbook-test-status "look") "AGNT"))
    (should-not (runbook-test-property "look" "REVIEWED_BY"))
    (should-not (runbook-test-property "look" "REVIEWED_AT"))))


;;; status

(ert-deftest runbook-cli-test-status-json ()
  (runbook-test-with-book runbook-cli-test-matrix
    (runbook-test-run "a-inspect" "inspect key-a\n" 0)
    (runbook-test-run "b-inspect" "first\n" 1)
    (runbook-test-run "b-inspect" "inspect key-b\n" 2)
    (let* ((status (runbook-cli-test-json "status" file "--json"))
           (counts (alist-get 'counts status))
           (matrix (car (alist-get 'steps status)))
           (row-b (cadr (alist-get 'rows matrix)))
           (b-inspect (runbook-cli-test-step status "b-inspect@b"))
           (a-inspect (runbook-cli-test-step status "a-inspect@a"))
           (finish (runbook-cli-test-step status "finish")))
      (should (equal (alist-get 'file status) file))
      (should (equal (alist-get 'total counts) 5))
      (should (equal (alist-get 'AGNT counts) 1))
      (should (equal (alist-get 'FAIL counts) 1))
      (should (equal (alist-get 'TODO counts) 3))
      ;; Neither row has a cell next: one waits on the agent, one failed.
      (should-not (alist-get 'next status))
      (should (alist-get 'matrix matrix))
      (should (equal (alist-get 'phase matrix) "Keys"))
      (should (equal (alist-get 'row row-b) "b"))
      (should (equal (alist-get 'vars row-b) '((key . "key-b"))))
      (should (equal (mapcar (lambda (cell) (alist-get 'id cell)) (alist-get 'steps row-b))
                     '("b-inspect" "b-record")))
      (should (equal (alist-get 'status a-inspect) "AGNT"))
      (should (equal (alist-get 'review a-inspect) "agent"))
      (should (equal (alist-get 'exit a-inspect) 0))
      (should (equal (alist-get 'status b-inspect) "FAIL"))
      (should (equal (alist-get 'row b-inspect) "b"))
      (should (equal (alist-get 'phase b-inspect) "Keys"))
      (should (equal (alist-get 'attempts b-inspect) 2))
      (should (equal (alist-get 'exit b-inspect) 2))
      (should (equal (alist-get 'result_tail b-inspect) "inspect key-b"))
      (should (equal (alist-get 'log b-inspect)
                     (expand-file-name "book.d/b-inspect@b.log" dir)))
      (should (equal (alist-get 'logs_previous b-inspect)
                     (list (expand-file-name "book.d/b-inspect@b.1.log" dir))))
      (should (equal (alist-get 'blocked_by (runbook-cli-test-step status "b-record@b"))
                     '("b-inspect (FAIL)")))
      (should (equal (alist-get 'phase finish) "Wrap up"))
      (should (= (length (alist-get 'blocked_by finish)) 4))
      ;; Where a step without :WHERE: runs is for the Emacs host to say.
      (should (equal (alist-get 'host (alist-get 'where finish)) "emacs-host"))
      (should-not (alist-get 'resolvable_here (alist-get 'where finish)))
      (should (equal (alist-get 'variables status)
                     '(((name . "key") (value . "key-a") (sensitive) (masked) (resolvable_here . t)
                        (empty) (source . ":VAR-key: on \"Key a\"") (set_by))
                       ((name . "key") (value . "key-b") (sensitive) (masked) (resolvable_here . t)
                        (empty) (source . ":VAR-key: on \"Key b\"") (set_by)))))
      (should-not (alist-get 'problems status)))))

(ert-deftest runbook-cli-test-status-text ()
  (runbook-test-with-book runbook-cli-test-matrix
    (runbook-test-run "a-inspect" "inspect key-a\n" 0)
    (runbook-test-run "b-inspect" "inspect key-b\n" 1)
    (should (equal (runbook-cli-run (list "status" file))
                   (concat file ": 0/5 done
Keys (matrix)
  row  Inspect  Record
  a    AGNT     TODO
  b    FAIL     TODO
  AGNT a-inspect@a  attempts 1, exit 0, review agent
  FAIL b-inspect@b  attempts 1, exit 1, review agent
Wrap up
  TODO finish  blocked by a-inspect (AGNT) (+3 more)
")))))

(ert-deftest runbook-cli-test-next-leaves-out-agnt-and-fail ()
  (runbook-test-with-book runbook-cli-test-matrix
    (should (equal (alist-get 'next (runbook-cli-test-json "status" file "--json"))
                   '("a-inspect@a" "b-inspect@b")))
    (runbook-test-run "a-inspect" "inspect key-a\n" 0)
    (should (equal (alist-get 'next (runbook-cli-test-json "status" file "--json"))
                   '("b-inspect@b")))
    (runbook-test-run "b-inspect" "inspect key-b\n" 1)
    (should-not (alist-get 'next (runbook-cli-test-json "status" file "--json")))
    (should (equal (cadr (should-error (runbook-cli-run (list "preview" file))))
                   "No step is next: the unfinished ones are FAIL, AGNT or blocked; name one"))
    ;; Once the agent accepts the cell, the one after it in its row is next.
    (runbook-cli-run (list "review" file "a-inspect@a" "--accept"))
    (should (equal (alist-get 'next (runbook-cli-test-json "status" file "--json"))
                   '("a-record@a")))
    (should (string-prefix-p (concat file ": 1/5 done, next: a-record@a\n")
                             (runbook-cli-run (list "status" file))))
    (should (equal (alist-get 'id (runbook-cli-test-json "preview" file)) "a-record"))))

(ert-deftest runbook-cli-test-status-reports-problems ()
  (runbook-test-with-book (concat runbook-cli-test-book "* Later\n:PROPERTIES:\n:VAR-Bad: x\n:END:\n")
    (let ((status (runbook-cli-test-json "status" file "--json")))
      (should (equal (alist-get 'problems status)
                     '(":VAR-Bad: on \"Later\": runbook variables are lowercase shell names"))))))


;;; preview

(ert-deftest runbook-cli-test-preview-json ()
  (runbook-test-with-book (concat runbook-cli-test-book "* Library :library:
#+name: greet
#+begin_src sh
echo hi
#+end_src
")
    (runbook-test-replace-in-book "echo acted" "<<greet>>\necho acted")
    ;; Without a step: the first one next.
    (let ((preview (runbook-cli-test-json "preview" file)))
      (should (equal (alist-get 'id preview) "look"))
      (should (equal (alist-get 'review preview) "agent"))
      (should (equal (alist-get 'blocked_by preview) nil))
      (should-not (alist-get 'problems preview)))
    (let* ((preview (runbook-cli-test-json "preview" file "act"))
           (block (car (alist-get 'blocks preview))))
      (should (equal (alist-get 'command block) "echo hi\necho acted"))
      (should (equal (alist-get 'noweb block) '("greet")))
      (should (equal (alist-get 'errexit block) "set -eu"))
      ;; Its hash is the one the Emacs host computes: no host-only value.
      (should (equal (alist-get 'hash block)
                     (plist-get (car (plist-get (runbook-resolve-step "act" nil t) :blocks)) :hash)))
      (should (equal (alist-get 'blocked_by preview) '("look (TODO)")))
      (should (equal (alist-get 'problems preview)
                     '("blocked by step look (TODO): run it first, mark it CNCL, or C-u C-c C-c to run out of order"))))))

(ert-deftest runbook-cli-test-preview-names-a-cell ()
  (runbook-test-with-book runbook-cli-test-matrix
    (let ((preview (runbook-cli-test-json "preview" file "b-record@b")))
      (should (equal (alist-get 'row preview) "b"))
      (should (equal (alist-get 'command (car (alist-get 'blocks preview))) "echo \"record $key\""))
      (should (equal (alist-get 'blocked_by preview) '("b-inspect (TODO)"))))
    (should (equal (cadr (should-error (runbook-cli-run (list "preview" file "b-record@a"))))
                   "Step b-record is in row b, not in row a"))
    (should-error (runbook-cli-run (list "preview" file "missing")) :type 'user-error)))


;;; Values only the Emacs host has

(defconst runbook-cli-test-sensitive-book "\
#+TODO: TODO NEXT FAIL AGNT | DONE CNCL
* Keys
:PROPERTIES:
:VAR-pin+sensitive:
:VAR-name+sensitive: alice-the-admin
:END:
** TODO Enter the PIN
:PROPERTIES:
:ID: enter-pin
:INPUT: pin+sensitive
:END:
** TODO Use it
:PROPERTIES:
:ID: use
:END:
#+begin_src sh
echo \"$pin $name\" > \"$sl_tmp/x\"
#+end_src
** TODO Elsewhere
:PROPERTIES:
:ID: elsewhere
:WHERE: /ssh:other-host:/srv/
:END:
#+begin_src sh
ls \"$sl_tmp\"
#+end_src
")

(ert-deftest runbook-cli-test-host-only-values-are-masked ()
  (runbook-test-with-book runbook-cli-test-sensitive-book
    (runbook--write-step (current-buffer) "enter-pin"
                         (lambda ()
                           (runbook--fill-slot (point) "pin" "123456" "enter-pin")
                           (runbook--set-status "DONE")))
    (should (string-match-p "^:VAR-pin\\+sensitive: ••••$" (runbook-test-disk-text file)))
    ;; On the Emacs host it resolves, with a hash.
    (should (plist-get (car (plist-get (runbook-resolve-step "use") :blocks)) :hash))
    (should-not (plist-get (runbook-resolve-step "use") :problems))
    (let* ((output (runbook-cli-run (list "preview" file "use")))
           (preview (json-parse-string output :object-type 'alist :array-type 'list
                                       :null-object nil :false-object nil))
           (block (car (alist-get 'blocks preview)))
           (pin (runbook-cli-test-variable (alist-get 'variables preview) "pin"))
           (name (runbook-cli-test-variable (alist-get 'variables preview) "name"))
           (tmp (runbook-cli-test-variable (alist-get 'variables preview) "sl_tmp")))
      (should-not (string-search "123456" output))
      (should-not (string-search "alice-the-admin" output))
      ;; Kept on the Emacs host: masked there, not resolvable here, no problem.
      (should (equal (alist-get 'value pin) "••••"))
      (should (alist-get 'masked pin))
      (should-not (alist-get 'resolvable_here pin))
      (should (equal (alist-get 'set_by pin) "enter-pin"))
      (should-not (alist-get 'problem pin))
      ;; Written into the file: masked, though it could be read here.
      (should (equal (alist-get 'value name) "••••"))
      (should (alist-get 'resolvable_here name))
      (should-not (alist-get 'value tmp))
      (should (equal (alist-get 'generated tmp) "emacs-host"))
      (should-not (alist-get 'resolvable_here tmp))
      (should-not (alist-get 'problem tmp))
      ;; The hash would differ from the Emacs host's: it is left out.
      (should-not (alist-get 'hash block))
      (should-not (alist-get 'problems preview)))
    (let ((status (runbook-cli-run (list "status" file "--json"))))
      (should-not (string-search "123456" status))
      (should-not (string-search "alice-the-admin" status))
      (let ((pin (runbook-cli-test-variable
                  (alist-get 'variables (json-parse-string status :object-type 'alist :array-type 'list
                                                           :null-object nil :false-object nil))
                  "pin")))
        (should (equal (alist-get 'value pin) "••••"))
        (should-not (alist-get 'resolvable_here pin))))
    ;; sl_tmp on another host is still a problem of the runbook.
    (should (member "sl_tmp is on the Emacs host; not available on other-host"
                    (alist-get 'problems (runbook-cli-test-json "preview" file "elsewhere"))))))

(ert-deftest runbook-cli-test-host-only-block-state-is-unverified ()
  (runbook-test-with-book runbook-cli-test-sensitive-book
    (runbook--write-step (current-buffer) "enter-pin"
                         (lambda ()
                           (runbook--fill-slot (point) "pin" "123456" "enter-pin")
                           (runbook--set-status "DONE")))
    (runbook-test-run "use" "" 0)
    (let* ((preview (runbook-cli-test-json "preview" file "use"))
           (block (car (alist-get 'blocks preview))))
      ;; The recorded keyword still controls pacing; no positional block
      ;; status proves what would run with host-only values.
      (should (equal (alist-get 'status preview) "DONE"))
      (should-not (alist-get 'hash block))
      (should (equal (alist-get 'state block) "UNKNOWN")))))


;;; check

(defun runbook-cli-test-check-book (command)
  "Return a minimal runbook with one sh block containing COMMAND."
  (concat "* TODO Check\n:PROPERTIES:\n:ID: check\n:END:\n#+begin_src sh\n"
          command "\n#+end_src\n"))

(defun runbook-cli-test-check-error (file)
  "Return the sanitized report of a failing check of FILE."
  (cadr (should-error (runbook-cli-run (list "check" file)) :type 'runbook-cli-check-failed)))

(ert-deftest runbook-cli-test-check-placeholders-and-unsourced-variables ()
  (dolist (command '("echo <...>" "echo <target-host>" "echo XXX" "echo ready # ← finish"))
    (runbook-test-with-book (runbook-cli-test-check-book command)
      (should (string-match-p "^5: error placeholder:" (runbook-cli-test-check-error file)))))
  (runbook-test-with-book (runbook-cli-test-check-book
                          "echo <...>\necho <target-host>\necho XXX\necho ready # ← finish\necho \"$missing\"")
    (let ((report (runbook-cli-test-check-error file)))
      (should (string-match-p "^5: error placeholder:" report))
      (should (string-match-p "^5: error unsourced-variable:" report))
      (should (string-match-p "^5: warning multiple-commands:" report))
      (dolist (text '("missing" "target-host" "echo" "XXX" "←"))
        (should-not (string-search text report))))))

(ert-deftest runbook-cli-test-check-recognizes-only-definite-shell-cases ()
  (dolist (command '("echo 'XXX' \"<...>\" 'literal $missing' \\$escaped XXXsuffix"
                     "echo file <INPUT> OUTPUT"
                     "echo \"# ← not a comment\" # later XXX is only prose"
                     "echo \"${missing:-fallback}\""
                     "echo \"$UPPER $1 $?\""
                     "echo \"$(first; second)\""
                     "echo first | second"
                     "if true; then echo \"$missing\"; fi"
                     "cat <<EOF\nXXX # ← $missing\nEOF"))
    (runbook-test-with-book (runbook-cli-test-check-book command)
      (should (equal (runbook-cli-run (list "check" file)) "No authoring issues found.\n"))))
  (dolist (command '("local_value=ready; echo \"${local_value}\""
                     "first=ready second=$first; echo \"$second\"" "read -r name\necho \"$name\""
                     "source setup.sh\necho \"$from_setup\"" "first && second"))
    (runbook-test-with-book (runbook-cli-test-check-book command)
      (should (string-match-p "^5: warning multiple-commands:" (runbook-cli-run (list "check" file))))))
  (runbook-test-with-book (runbook-cli-test-check-book "echo \"${#too_early}\"; too_early=later")
    (should (string-match-p "^5: error unsourced-variable:" (runbook-cli-test-check-error file)))))

(ert-deftest runbook-cli-test-check-empty-slot-shell-assignment ()
  (runbook-test-with-book "* Phase
:PROPERTIES:
:VAR-temporal_ip:
:END:
** TODO Inspect the fixture
:PROPERTIES:
:ID: inspect
:END:
#+begin_src bash
temporal_ip=$(printf %s private-fixture)
printf '%s\\n' \"$temporal_ip\"
#+end_src
"
    (let* ((before (runbook-cli--file-bytes file))
           (report (runbook-cli-run (list "check" file))))
      (should (string-prefix-p "9: warning empty-slot-shell-assignment:" report))
      (should (= (length (split-string report "\n" t)) 1))
      (dolist (text '("temporal_ip" "printf" "private-fixture" "••••"))
        (should-not (string-search text report)))
      (should (equal before (runbook-cli--file-bytes file))))
    (runbook-test-replace-in-book "$(printf %s private-fixture)" "\"$(printf '%s' private-fixture)\"")
    (should (string-prefix-p "9: warning empty-slot-shell-assignment:" (runbook-cli-run (list "check" file))))
    (runbook-test-replace-in-book ":VAR-temporal_ip:\n" "")
    (should (equal (runbook-cli-run (list "check" file)) "No authoring issues found.\n"))))

(ert-deftest runbook-cli-test-check-empty-slot-assignment-needs-standalone-assignment-and-read ()
  (dolist (command '("printf '%s' 'slot=$(printf %s literal)'\nprintf '%s' \"$slot\""
                     "echo slot=argument\necho \"$slot\""
                     "slot=only_for_true true\necho \"$slot\""
                     "slot=pipe | echo \"$slot\""
                     "echo \"$slot\"\nslot=too_late"
                     "slot=first\necho '$slot' \\$slot"
                     "# slot=comment\necho \"$slot\""
                     "cat <<EOF\nslot=heredoc\nEOF\necho \"$slot\""))
    (runbook-test-with-book (concat "#+PROPERTY: VAR-slot\n" (runbook-cli-test-check-book command))
      (should-not (string-search "empty-slot-shell-assignment" (runbook-cli-run (list "check" file))))))
  (runbook-test-with-book (concat "#+PROPERTY: VAR-slot\n"
                                 (runbook-cli-test-check-book "slot=ready; echo \"${slot}\""))
    (should (string-match-p "^6: warning empty-slot-shell-assignment:" (runbook-cli-run (list "check" file))))))

(ert-deftest runbook-cli-test-check-empty-slot-shell-assignment-allows-staged-slot ()
  (runbook-test-with-book "#+PROPERTY: VAR-temporal_ip
* TODO Stage value
:PROPERTIES:
:ID: stage
:END:
#+begin_src bash :extract (temporal_ip \"^sample$\")
printf '%s\\n' sample
#+end_src
* TODO Consume value
:PROPERTIES:
:ID: consume
:END:
#+begin_src bash
printf '%s\\n' \"$temporal_ip\"
#+end_src
"
    (should (equal (runbook-cli-run (list "check" file)) "No authoring issues found.\n"))
    (runbook-test-run "stage" "sample\n" 0)
    (should-not (plist-get (runbook-resolve-step "consume") :problems))
    ;; Even an assignment and read are not this issue once the slot is filled.
    (runbook-test-replace-in-book "printf '%s\\n' \"$temporal_ip\""
                                 "temporal_ip=$(printf %s local)\nprintf '%s\\n' \"$temporal_ip\"")
    (should (equal (runbook-cli-run (list "check" file)) "No authoring issues found.\n"))))

(ert-deftest runbook-cli-test-check-expanded-call-and-noweb-style ()
  (runbook-test-with-book "* TODO Call it
:PROPERTIES:
:ID: call
:END:
#+CALL: show(label=\"fixture\")
* Library :library:
#+name: show
#+begin_src sh :var label=default
<<long>>
echo \"$label\"
#+end_src
#+name: long
#+begin_src sh
echo one
echo two
echo three
echo four
echo five
#+end_src
"
    (let ((report (runbook-cli-run (list "check" file))))
      (should (string-match-p "^5: warning long-command:" report))
      (should (string-match-p "^5: warning multiple-commands:" report))
      (should-not (string-search "fixture" report)))))

(ert-deftest runbook-cli-test-check-honors-slots-and-host-only-bindings ()
  (runbook-test-with-book "#+PROPERTY: VAR-future
#+PROPERTY: VAR-kept+sensitive ••••
* TODO Fill the slot later
:PROPERTIES:
:ID: input
:INPUT: future
:END:
* TODO Use the values
:PROPERTIES:
:ID: use
:VAR-empty:
:END:
#+CALL: show(label=$future)
#+begin_src sh
printf '%s' \"$empty $kept $sl_tmp\"
#+end_src
* Library :library:
#+name: show
#+begin_src sh :var label=default
printf '%s' \"$label\"
#+end_src
"
    (cl-letf (((symbol-function 'runbook--read-store)
               (lambda (&rest _) (ert-fail "Check tried to read the Emacs host's store"))))
      (should (equal (runbook-cli-run (list "check" file)) "No authoring issues found.\n")))
    ;; A call argument that is not backed by a slot is actually refused.
    (runbook-test-replace-in-book "label=$future" "label=$absent")
    (should (string-match-p "^8: error step-resolution:" (runbook-cli-test-check-error file)))))

(ert-deftest runbook-cli-test-check-displaced-step-regression ()
  (runbook-test-with-book "* Phase
** TODO Previous step
:PROPERTIES:
:ID: previous
:END:
This mentions ** TODO without an attached drawer.
Previous prose was fused.** TODO The lost step
:PROPERTIES:
:ID: lost
:WHERE: fixture:/srv
:END:
#+begin_src sh
echo ready
#+end_src
"
    (should (string-match-p "^7: error displaced-step:" (runbook-cli-test-check-error file)))
    (runbook-test-replace-in-book "fused.** TODO" "fused.\n** TODO")
    ;; The prose example doesn't trigger after putting the real heading back.
    (runbook-test-replace-in-book "Previous prose was fused." "#+begin_src sh\necho previous\n#+end_src")
    (should (equal (runbook-cli-run (list "check" file)) "No authoring issues found.\n"))))

(ert-deftest runbook-cli-test-check-source-and-resolver-data-stay-private ()
  (runbook-test-with-book "* TODO private-title-marker
:PROPERTIES:
:ID: private-id-marker
:VAR-Bad: private-property-value
:WHERE: $private-host-marker
:END:
#+begin_src sh
printf '%s' private-command-marker
#+end_src
#+RESULTS:
: private-result-marker
"
    (let ((before (runbook-cli--file-bytes file)))
      (cl-letf (((symbol-function 'runbook--read-store) (lambda (&rest _) (ert-fail "Read sensitive store")))
                ((symbol-function 'runbook-cli--result-tail) (lambda (&rest _) (ert-fail "Read results")))
                ((symbol-function 'runbook-cli--logs) (lambda (&rest _) (ert-fail "Read logs"))))
        (let ((report (runbook-cli-test-check-error file)))
          (should (string-match-p "^1: error invalid-declaration:" report))
          (should (string-match-p "^1: error step-resolution:" report))
          (should-not (string-search "private-" report))))
      (should (equal before (runbook-cli--file-bytes file))))))

(ert-deftest runbook-cli-test-check-results-after-block-removal ()
  (runbook-test-with-book "* TODO First
:PROPERTIES:
:ID: first
:END:
#+begin_src sh
echo unchanged
#+end_src

#+RESULTS:
: historical output, not proof of freshness
* Notes
#+begin_src sh
echo now removed
#+end_src

#+RESULTS[abcdef]:
: private-orphan-payload
"
    (should (equal (runbook-cli-run (list "check" file)) "No authoring issues found.\n"))
    (runbook-test-replace-in-book "#+begin_src sh\necho now removed\n#+end_src\n\n" "")
    (let ((before (runbook-cli--file-bytes file)))
      (cl-letf (((symbol-function 'org-babel-read-result)
                 (lambda (&rest _) (ert-fail "Check tried to read result payload"))))
        (let ((report (runbook-cli-run (list "check" file))))
          (should (string-prefix-p "12: warning orphan-result:" report))
          (should-not (string-search "private-orphan-payload" report))
          (should (= (length (split-string report "\n" t)) 1))))
      (should (equal before (runbook-cli--file-bytes file))))))

(ert-deftest runbook-cli-test-check-results-use-org-names-and-positions ()
  (runbook-test-with-book "* Sources in a separate section
#+name: named-source
#+begin_src sh
echo named
#+end_src
#+name: named-call
#+CALL: named-source()
* Results and a call
#+RESULTS[abc]: NAMED-SOURCE
: named at a distance
#+RESULTS[def]: named-source
: duplicate name could belong to the surviving block
#+RESULTS: named-call
: named call at a distance

#+CALL: named-source()

#+RESULTS:
: anonymous call result

#+begin_example
#+RESULTS: literal-not-a-marker
#+end_example

#+RESULTS[abc]: deleted-name
: a named orphan

#+RESULTS:

Final prose.
"
    (let ((report (runbook-cli-run (list "check" file))))
      (should (string-match-p "^25: warning orphan-result:" report))
      (should (string-match-p "^28: warning orphan-result:" report))
      (should (= (length (split-string report "\n" t)) 2)))))

(ert-deftest runbook-cli-test-check-batch-exit-status ()
  (runbook-test-with-book (runbook-cli-test-check-book "echo first; echo second")
    (cl-letf (((symbol-function 'kill-emacs) (lambda (status &rest _) (throw 'exit status))))
      (dolist (case `((("check" ,file) 0 "warning multiple-commands")
                      (("check") 2 "wrong arguments for check")))
        (pcase-let* ((`(,args ,expected ,text) case)
                     (command-line-args-left (cons "--" args))
                     (standard-output (generate-new-buffer " *check output*"))
                     (message-text nil))
          (unwind-protect
              (cl-letf (((symbol-function 'message)
                         (lambda (pattern &rest fmt-args) (setq message-text (apply #'format pattern fmt-args)))))
                (should (= (catch 'exit (runbook-cli-batch)) expected))
                (should (string-search text (or message-text (with-current-buffer standard-output (buffer-string))))))
            (kill-buffer standard-output))))
      (runbook-test-replace-in-book "echo first; echo second" "echo XXX")
      (let ((command-line-args-left (list "--" "check" file)))
        (should (string-search "error placeholder"
                               (with-output-to-string (should (= (catch 'exit (runbook-cli-batch)) 1))))))
      (let ((command-line-args-left (list "--" "check" "private-nonexistent-file-name")))
        (should (equal (with-output-to-string (should (= (catch 'exit (runbook-cli-batch)) 1)))
                       "1: error check-unavailable: Could not read or check the runbook.\n"))))))


;;; review

(ert-deftest runbook-cli-test-review-accept ()
  (runbook-test-with-book runbook-cli-test-book
    (runbook-test-run "look" "seen\n" 0)
    (set-file-modes file #o640)
    (let ((inode (file-attribute-inode-number (file-attributes file))))
      (should (equal (runbook-cli-run (list "review" file "look" "--accept")) "look: AGNT -> DONE\n"))
      ;; Replaced by a rename: a new file, with the old one's mode, and no
      ;; temporary file left behind.
      (should-not (equal (file-attribute-inode-number (file-attributes file)) inode))
      (should (= (file-modes file) #o640))
      (should (equal (directory-files dir nil "\\`[^.]") '("book.d" "book.org"))))
    (should-not (directory-files dir nil "\\.tmp\\'"))
    ;; The runbook's buffer reverts to it, and the next step can run.
    (runbook-cli-test-revert)
    (should (equal (runbook-test-status "look") "DONE"))
    (should (equal (runbook-test-property "look" "REVIEWED_BY") "agent"))
    (should (string-match-p "\\`\\[[0-9]\\{4\\}-[0-9]\\{2\\}-[0-9]\\{2\\} .* [0-9]\\{2\\}:[0-9]\\{2\\}\\]\\'"
                            (runbook-test-property "look" "REVIEWED_AT")))
    (should-not (plist-get (runbook-resolve-step "act") :problems))))

(ert-deftest runbook-cli-test-review-reject ()
  (runbook-test-with-book runbook-cli-test-book
    (runbook-test-run "look" "seen\n" 0)
    (should (equal (runbook-cli-run (list "review" file "look" "--reject" "saw the wrong\nthing"))
                   "look: AGNT -> FAIL\n"))
    (runbook-cli-test-revert)
    (should (equal (runbook-test-status "look") "FAIL"))
    (should (equal (runbook-test-property "look" "REVIEWED_BY") "agent"))
    (should (string-match-p ":END:\nRejected in review by the agent \\[[^]]+\\]: saw the wrong thing\n#\\+begin_src"
                            (runbook-test-disk-text file)))
    (should (should-error (runbook-cli-run (list "review" file "look" "--reject" "  "))
                          :type 'runbook-cli-usage))))

(ert-deftest runbook-cli-test-review-a-cell-updates-the-grid ()
  (runbook-test-with-book runbook-cli-test-matrix
    (runbook-test-run "a-inspect" "inspect key-a\n" 0)
    (runbook-cli-run (list "review" file "a-inspect@a" "--accept"))
    (should (string-match-p "\\[\\[runbook-step:a-inspect\\]\\[DONE\\]\\]" (runbook-test-disk-text file)))
    (runbook-cli-test-revert)
    (should-not (plist-get (runbook-resolve-step "a-record") :problems))))

(ert-deftest runbook-cli-test-review-refuses-a-step-not-waiting ()
  (runbook-test-with-book runbook-cli-test-book
    (runbook-test-run "look" "nothing\n" 0)
    (let ((before (runbook-test-disk-text file))
          (inode (file-attribute-inode-number (file-attributes file))))
      (should (equal (cadr (should-error (runbook-cli-run (list "review" file "look" "--accept"))))
                     "Step look is FAIL, not AGNT: only a step waiting on the agent is reviewed"))
      (should-error (runbook-cli-run (list "review" file "act" "--accept")))
      (should (equal (runbook-test-disk-text file) before))
      (should (equal (file-attribute-inode-number (file-attributes file)) inode)))))

(ert-deftest runbook-cli-test-review-refuses-an-agnt-step-not-a-review-point ()
  (runbook-test-with-book "\
#+TODO: TODO NEXT FAIL AGNT | DONE CNCL
* Point the app at db2
** AGNT Fill in this phase once db2's address is known
:PROPERTIES:
:ID: point-app-stub
:END:
The agent replaces this step with the real ones.
* Wrap up
** TODO Finish
:PROPERTIES:
:ID: finish
:END:
#+begin_src sh
echo done
#+end_src
"
    (let ((before (runbook-test-disk-text file))
          (inode (file-attribute-inode-number (file-attributes file))))
      (should-not (alist-get 'next (runbook-cli-test-json "status" file "--json")))
      (should (equal (cadr (should-error (runbook-cli-run (list "review" file "point-app-stub" "--accept"))))
                     "Step point-app-stub has no :REVIEW: agent: it is not a review point, so it is not reviewed"))
      (should-error (runbook-cli-run (list "review" file "point-app-stub" "--reject" "not yet")))
      (should (equal (runbook-test-disk-text file) before))
      (should (equal (file-attribute-inode-number (file-attributes file)) inode)))))

(ert-deftest runbook-cli-test-review-refuses-when-the-file-changes-meanwhile ()
  (runbook-test-with-book runbook-cli-test-book
    (runbook-test-run "look" "seen\n" 0)
    (let ((meanwhile (concat (runbook-test-disk-text file) "* Added meanwhile\n")))
      (advice-add 'runbook--refresh-grids :before
                  (lambda () (with-temp-file file (insert meanwhile)))
                  '((name . runbook-cli-test-meanwhile)))
      (unwind-protect
          (should (string-match-p "changed while it was being reviewed"
                                  (cadr (should-error (runbook-cli-run (list "review" file "look" "--accept"))))))
        (advice-remove 'runbook--refresh-grids 'runbook-cli-test-meanwhile))
      (should (equal (runbook-test-disk-text file) meanwhile))
      (should-not (directory-files dir nil "\\.tmp\\'")))))


;;; The command line

(ert-deftest runbook-cli-test-usage-errors ()
  (dolist (args '(() ("frobnicate") ("status") ("status" "a" "b") ("preview" "f" "a" "b")
                  ("review" "f" "id") ("review" "f" "id" "--reject") ("review" "f" "id" "--maybe")))
    (should-error (runbook-cli-run args) :type 'runbook-cli-usage))
  (should (string-prefix-p "usage: runbook status" (runbook-cli-run '("--help"))))
  (should-error (runbook-cli-run '("status" "/nonexistent/book.org"))))

(provide 'runbook-cli-tests)
;;; runbook-cli-tests.el ends here
