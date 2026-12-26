;;; vtermrs-detached-test.el --- ERT tests for vtermrs-detached -*- lexical-binding: t; -*-

(require 'ert)
(require 'cl-lib)
(require 'vtermrs-detached)

(defmacro vtermrs-detached-test--with-sandbox (&rest body)
  "Run BODY with isolated temporary DB file, log directory, and session table."
  (declare (indent 0))
  `(let* ((tmp-root (make-temp-file "vtermrs-detached-test-" t))
          (vtermrs-detached-db-file (expand-file-name "sessions.eld" tmp-root))
          (vtermrs-detached-log-directory (expand-file-name "logs" tmp-root))
          (vtermrs-detached-use-server nil)
          (vtermrs-detached-notification-function nil)
          (vtermrs-detached-session-finish-hook nil)
          (vtermrs-detached-list-auto-refresh nil)
          (vtermrs-detached--sessions (make-hash-table :test 'equal))
          (vtermrs-detached--db-loaded nil))
     (unwind-protect
         (progn ,@body)
       ;; Clean up any still-running local processes
       (maphash (lambda (_id s)
                  (let ((p (vtermrs-detached-session-process s)))
                    (when (and (processp p) (process-live-p p))
                      (delete-process p))))
                vtermrs-detached--sessions)
       (when (get-buffer vtermrs-detached-list-buffer-name)
         (kill-buffer vtermrs-detached-list-buffer-name))
       (ignore-errors (delete-directory tmp-root t)))))

(defun vtermrs-detached-test--wait-inactive (session &optional timeout)
  "Wait up to TIMEOUT seconds for SESSION to transition to inactive."
  (let ((deadline (+ (float-time) (or timeout 5.0))))
    (while (and (vtermrs-detached-session-active-p session)
                (< (float-time) deadline))
      (accept-process-output (vtermrs-detached-session-process session) 0.05)
      (sleep-for 0.02))
    (not (vtermrs-detached-session-active-p session))))

(ert-deftest vtermrs-detached-test-db-roundtrip-and-corrupt-recovery ()
  "DB save/load roundtrip preserves metadata and recovers cleanly from corrupt files."
  (vtermrs-detached-test--with-sandbox
    (let ((s (vtermrs-detached-session--create
              :id "sess-1"
              :command "echo ok"
              :working-directory "/tmp/"
              :host "localhost"
              :origin 'compile
              :state 'inactive
              :status 'success
              :exit-code 0
              :started-at 1000.0
              :ended-at 1003.5
              :log-file (expand-file-name "sess-1.log" vtermrs-detached-log-directory)
              :annotation "nightly"
              :backend 'local
              :server-session-id nil
              :process nil)))
      (puthash "sess-1" s vtermrs-detached--sessions)
      (vtermrs-detached--save-db)
      (should (file-exists-p vtermrs-detached-db-file))

      ;; Reload from disk
      (setq vtermrs-detached--db-loaded nil)
      (vtermrs-detached-initialize t)
      (let ((loaded (vtermrs-detached-get-session "sess-1")))
        (should loaded)
        (should (equal (vtermrs-detached-session-command loaded) "echo ok"))
        (should (eq (vtermrs-detached-session-origin loaded) 'compile))
        (should (eq (vtermrs-detached-session-status loaded) 'success))
        (should (= (vtermrs-detached-session-exit-code loaded) 0))
        (should (equal (vtermrs-detached-session-annotation loaded) "nightly"))
        (should (= (vtermrs-detached-session-duration loaded) 3.5)))

      ;; Corrupt DB must not crash initialization
      (with-temp-file vtermrs-detached-db-file
        (insert "((:id \"broken\" ::: invalid-lisp"))
      (setq vtermrs-detached--db-loaded nil)
      (vtermrs-detached-initialize t)
      (should (= (hash-table-count vtermrs-detached--sessions) 0)))))

(ert-deftest vtermrs-detached-test-run-success-failure-and-notification ()
  "Running detached commands captures stdout/stderr, exit codes, and triggers hooks/notifications."
  (vtermrs-detached-test--with-sandbox
    (let ((notified nil)
          (hook-seen nil))
      (setq vtermrs-detached-notification-function
            (lambda (s) (push (list (vtermrs-detached-session-id s)
                                    (vtermrs-detached-session-status s)
                                    (vtermrs-detached-session-exit-code s))
                              notified)))
      (setq vtermrs-detached-session-finish-hook
            (list (lambda (s) (push (vtermrs-detached-session-id s) hook-seen))))

      ;; Success command with ANSI color output
      (let ((s-ok (vtermrs-detached-start-session
                   "printf '\\033[32mGREEN_OK\\033[0m\\n'"
                   'shell-command "/tmp/")))
        (should (vtermrs-detached-test--wait-inactive s-ok 5.0))
        (should (vtermrs-detached-session-succeeded-p s-ok))
        (should (= (vtermrs-detached-session-exit-code s-ok) 0))
        (should (string-match-p "GREEN_OK" (vtermrs-detached-session-output s-ok t)))
        (should-not (string-match-p "\033\\[" (vtermrs-detached-session-output s-ok t)))
        (should (member (vtermrs-detached-session-id s-ok) hook-seen)))

      ;; Failure command (exit 42)
      (let ((s-fail (vtermrs-detached-start-session
                     "echo FAIL_MSG && exit 42"
                     'compile "/tmp/")))
        (should (vtermrs-detached-test--wait-inactive s-fail 5.0))
        (should (vtermrs-detached-session-failed-p s-fail))
        (should (= (vtermrs-detached-session-exit-code s-fail) 42))
        (should (string-match-p "FAIL_MSG" (vtermrs-detached-session-output s-fail t)))
        (should (= (length notified) 2))))))

(ert-deftest vtermrs-detached-test-server-gets-the-environment ()
  "A command on the server has the environment of Emacs, as one without it."
  (vtermrs-detached-test--with-sandbox
    (let ((process-environment
           (append (list "VT_PLAIN=a=b c" "VT_LANG=한글" "VT_EMPTY=" "VT_BYTES=a\377b"
                         "VT_TWICE=first" "VT_UNSET" "TERM=dumb" "INSIDE_EMACS=x")
                   '("VT_TWICE=second" "VT_UNSET=old")
                   process-environment))
          (sent nil))
      (cl-letf (((symbol-function 'vtermrs--session-server-send-message)
                 (lambda (message &rest _)
                   (setq sent message)
                   '((type . "Created") (session_id . "one")))))
        (should (equal (vtermrs-detached--server-create "true" tmp-root "log") "one")))
      ;; What cannot be sent must not keep the command from running.
      (should (json-encode sent))
      (let ((env (cdr (assq 'env sent))))
        (should (equal (mapcar (lambda (name) (gethash name env))
                               '("VT_PLAIN" "VT_LANG" "VT_EMPTY" "VT_BYTES" "VT_TWICE"
                                 "VT_UNSET" "TERM" "INSIDE_EMACS" "PATH"))
                       (list "a=b c" "한글" "" nil "first" nil nil nil
                             (getenv "PATH"))))))))

(ert-deftest vtermrs-detached-test-missing-directory ()
  "A command does not start when its directory is gone, with a server or without."
  (vtermrs-detached-test--with-sandbox
    (let ((file (expand-file-name "file" tmp-root)))
      (write-region "" nil file nil 'silent)
      (dolist (on-server '(nil t))
        (dolist (dir (list (expand-file-name "gone" tmp-root) file))
          (cl-letf (((symbol-function 'vtermrs-detached--server-available-p)
                     (lambda (_) on-server))
                    ((symbol-function 'vtermrs--session-server-send-message)
                     (lambda (&rest _) (ert-fail "Sent to the server"))))
            (should-error (vtermrs-detached-start-session "pwd" nil dir)
                          :type 'user-error))))
      (should (zerop (hash-table-count vtermrs-detached--sessions))))))

(ert-deftest vtermrs-detached-test-quoted-directory ()
  "The server gets a directory without the quote of Emacs, which it does not know."
  (vtermrs-detached-test--with-sandbox
    (let ((sent nil))
      (cl-letf (((symbol-function 'vtermrs-detached--server-available-p) (lambda (_) t))
                ((symbol-function 'vtermrs-detached--ensure-poll-timer) #'ignore)
                ((symbol-function 'vtermrs--session-server-send-message)
                 (lambda (message &rest _)
                   (setq sent message)
                   '((type . "Created") (session_id . "one")))))
        (vtermrs-detached-start-session "pwd" nil (concat "/:" tmp-root)))
      (should (equal (cdr (assq 'cwd sent)) (file-name-as-directory tmp-root))))))

(ert-deftest vtermrs-detached-test-command-with-bytes-runs-here ()
  "A command that is no text cannot be sent to the server, and runs without it."
  (vtermrs-detached-test--with-sandbox
    (cl-letf (((symbol-function 'vtermrs-detached--server-available-p) (lambda (_) t))
              ((symbol-function 'vtermrs--session-server-send-message)
               (lambda (&rest _) (ert-fail "Sent to the server"))))
      (let ((session (vtermrs-detached-start-session
                      (concat "printf caf" (string-to-multibyte "\303\251")))))
        (should (vtermrs-detached-test--wait-inactive session))
        (should (equal (vtermrs-detached-session-output session) "café"))))))

(ert-deftest vtermrs-detached-test-files-are-private ()
  "Others cannot read the output of commands, nor their list."
  (skip-unless (not (eq system-type 'windows-nt)))
  (vtermrs-detached-test--with-sandbox
    (with-file-modes #o755
      (let ((session (vtermrs-detached-start-session "echo secret")))
        (should (vtermrs-detached-test--wait-inactive session))
        (dolist (file (list (vtermrs-detached-session-log-file session)
                            vtermrs-detached-db-file))
          (should (equal (list file (logand (file-modes file) #o077)) (list file 0))))))))

(ert-deftest vtermrs-detached-test-org-block-has-its-shell ()
  "A detached Org block runs in the shell of its language, also when run again."
  (skip-unless (executable-find "bash"))
  (vtermrs-detached-test--with-sandbox
    (cl-flet ((block (body params &rest rest)
                (let ((shell-file-name "bash"))
                  (apply #'vtermrs-detached--org-babel-sh-advice #'ignore nil body
                         (cons '(:detached . "t") params) rest)
                  (car (vtermrs-detached-get-sessions))))
              (output (session)
                (should (vtermrs-detached-test--wait-inactive session))
                (string-trim (vtermrs-detached-session-output session))))
      ;; Another shell than that of the block.
      (let* ((vtermrs-detached-shell "/usr/bin/false")
             (session (block "echo ${BASH_VERSION:+bash}" nil)))
        (should (equal (output session) "bash"))
        (setq session (vtermrs-detached--plist-to-session
                       (vtermrs-detached--session-to-plist session)))
        (should (equal (output (vtermrs-detached-rerun-session session t)) "bash"))
        (should (equal (output (block "echo \"$1|$2\"" nil nil "'a b' c")) "a b|c")))
      ;; These would wait forever, or do something else.
      (let ((count (hash-table-count vtermrs-detached--sessions)))
        (should-error (block "cat" nil "input" nil) :type 'user-error)
        (should-error (block "x" '((:shebang . "#!/usr/bin/perl"))) :type 'user-error)
        (should (= count (hash-table-count vtermrs-detached--sessions)))))))

(ert-deftest vtermrs-detached-test-server-gets-the-shell-of-a-block ()
  "The server starts the shell that a session asks for."
  (vtermrs-detached-test--with-sandbox
    (let ((sent nil))
      (cl-letf (((symbol-function 'vtermrs--session-server-send-message)
                 (lambda (message &rest _)
                   (setq sent message)
                   '((type . "Created") (session_id . "one")))))
        (vtermrs-detached--server-create "true" tmp-root "log" nil "zsh")
        (should (equal (cdr (assq 'shell sent)) "zsh"))))))

(ert-deftest vtermrs-detached-test-commands-of-several-lines-in-the-list ()
  "A command has one row in the list, and one line to choose from."
  (vtermrs-detached-test--with-sandbox
    (let ((session (vtermrs-detached-start-session "echo a\n\n  echo b\n")))
      (setf (vtermrs-detached-session-annotation session) "x\ny")
      (should (vtermrs-detached-test--wait-inactive session))
      (dolist (text (append (cadr (car (vtermrs-detached--list-entries)))
                            (list (vtermrs-detached--format-candidate session))))
        (should-not (string-match-p "\n" text)))
      (should (equal (aref (cadr (car (vtermrs-detached--list-entries))) 5)
                     "echo a ↵ echo b")))))

(ert-deftest vtermrs-detached-test-arguments-of-an-org-block ()
  "Arguments of a block do what they do in Org, and never run a part of its body."
  (vtermrs-detached-test--with-sandbox
    (dolist (shell (seq-filter #'executable-find '("sh" "bash" "zsh" "dash" "fish")))
      (let ((body (if (equal shell "fish")
                      "# it's\necho \"$argv[1]|$argv[2]\"\necho 'x y'"
                    "# it's\necho \"$1|$2\"\necho 'x y'")))
        (pcase-dolist (`(,args ,output)
                       '(("'a b' -x" "a b|-x\nx y")
                         ("a b | tr a-z A-Z" "A|B\nX Y")
                         ;; Not closed, so that nothing may run.
                         ("it's me" nil)))
          (let* ((shell-file-name shell)
                 (_ (vtermrs-detached--org-babel-sh-advice
                     #'ignore nil body '((:detached . "t")) nil args))
                 (session (car (vtermrs-detached-get-sessions))))
            ;; Two shells read their configuration, which takes seconds with some.
            (should (vtermrs-detached-test--wait-inactive session 30))
            (let ((shown (string-trim (vtermrs-detached-session-output session))))
              (if output
                  ;; The output was empty once in many runs; the rest helps to see why.
                  (ert-info ((format "exit code %S after %.3f seconds"
                                     (vtermrs-detached-session-exit-code session)
                                     (vtermrs-detached-session-duration session)))
                    (should (equal (list shell args shown) (list shell args output))))
                (should (vtermrs-detached-session-failed-p session))
                (should-not (string-match-p "^x y" shown))))))))))

(ert-deftest vtermrs-detached-test-remote-org-block-names-no-local-shell ()
  "The command of a remote block has the same shell as its session."
  (dolist (case '(("/opt/homebrew/bin/bash" . "/bin/sh") ("bash" . "bash")))
    (let ((shell-file-name (car case))
          (started nil))
      (cl-letf (((symbol-function 'vtermrs-detached-start-session)
                 (lambda (command _origin _dir shell)
                   (setq started (list command shell))
                   (vtermrs-detached-session--create :id "x" :log-file "x"))))
        (vtermrs-detached--org-babel-sh-advice
         #'ignore nil "pwd" '((:detached . "t") (:dir . "/ssh:host:/tmp/")) nil "a"))
      (should (equal started (list (format "%s -c pwd %s a" (cdr case) (cdr case))
                                   (cdr case)))))))

(ert-deftest vtermrs-detached-test-shell-is-found-as-emacs-does ()
  "A shell that is only in `exec-path' runs a block, as in Org."
  (skip-unless (not (eq system-type 'windows-nt)))
  (vtermrs-detached-test--with-sandbox
    (let ((shell (expand-file-name "my-shell" tmp-root)))
      (write-region "#!/bin/sh\necho mine\n" nil shell nil 'silent)
      (set-file-modes shell #o755)
      (let* ((exec-path (cons tmp-root exec-path))
             (shell-file-name "my-shell")
             (_ (vtermrs-detached--org-babel-sh-advice
                 #'ignore nil "true" '((:detached . "t"))))
             (session (car (vtermrs-detached-get-sessions))))
        (should (vtermrs-detached-test--wait-inactive session))
        (should (equal (string-trim (vtermrs-detached-session-output session)) "mine"))))))

(ert-deftest vtermrs-detached-test-database-holds-every-character ()
  "The database does not depend on the language, and never asks for a coding system."
  (vtermrs-detached-test--with-sandbox
    (let ((command (concat "true 한글 😀 é " (string-to-multibyte "\377")))
          (language current-language-environment))
      (unwind-protect
          (cl-letf (((symbol-function 'select-safe-coding-system-interactively)
                     (lambda (&rest _) (ert-fail "Asked for a coding system"))))
            ;; EUC-KR, which has no emoji.
            (set-language-environment "Korean")
            (should (vtermrs-detached-test--wait-inactive
                     (vtermrs-detached-start-session command)))
            (clrhash vtermrs-detached--sessions)
            (setq vtermrs-detached--db-loaded nil)
            (vtermrs-detached-initialize)
            (should (equal (mapcar #'vtermrs-detached-session-command
                                   (vtermrs-detached-get-sessions))
                           (list command))))
        (set-language-environment language)))))

(ert-deftest vtermrs-detached-test-broken-hook ()
  "An error in a function of the hook keeps nothing else from running."
  (vtermrs-detached-test--with-sandbox
    (let* ((calls nil)
           (vtermrs-detached-notification-function (lambda (_) (push 'notified calls)))
           (vtermrs-detached-session-finish-hook
            (list (lambda (_) (error "Broken")) (lambda (_) (signal 'quit nil))
                  (lambda (_) (push 'second calls))))
           (session (vtermrs-detached-start-session "exit 0")))
      (should (vtermrs-detached-test--wait-inactive session))
      (should (equal calls '(notified second))))))

(ert-deftest vtermrs-detached-test-short-command-output-is-not-lost ()
  "Short commands keep their output and exit code even when they exit at once."
  (vtermrs-detached-test--with-sandbox
    (dotimes (i 15)
      (let ((s (vtermrs-detached-start-session
                (format "echo \"RUN '%d'\"; exit 7" i) 'shell-command "/tmp/")))
        (should (vtermrs-detached-test--wait-inactive s 5.0))
        (should (equal (vtermrs-detached-session-output s t) (format "RUN '%d'\n" i)))
        (should (= (vtermrs-detached-session-exit-code s) 7))))))

(ert-deftest vtermrs-detached-test-output-looks-as-on-a-terminal ()
  "Titles, erased lines and progress redraws leave no traces; colors stay."
  (cl-flet ((clean (text)
              (with-temp-buffer
                (insert text)
                (vtermrs-detached--clean-output (point-min) (point-max))
                (buffer-string))))
    (should (equal (clean "\e]0;T\aa\e]8;;http://x\e\\b\e]8;;\e\\\n") "ab\n"))
    (should (equal (clean "10%\r100%\ndone\n") "100%\ndone\n"))
    (should (equal (clean "one\nlong line\e[2K\rok\n") "one\nok\n"))
    (should (equal (clean "long line\r\e[Kok\n") "ok\n"))
    (should (equal (clean "\e[?25l\e[1;31mred\e[0m\e(B\e[1A\n") "\e[1;31mred\e[0m\n"))
    (should (equal (clean "cut \e]0;tit") "cut "))
    ;; A sequence without an end takes no other line, nor what follows it.
    (should (equal (clean "x\e]y\n\e[31mERROR\e[0m\n\e]0;t\aafter\n")
                   "x\n\e[31mERROR\e[0m\nafter\n"))))

(ert-deftest vtermrs-detached-test-view-appends ()
  "New output leaves the text, errors, point and mark of the view alone."
  (vtermrs-detached-test--with-sandbox
    (let* ((log (expand-file-name "x.log" tmp-root))
           (vtermrs-detached-max-log-bytes 4000)
           (session (vtermrs-detached-session--create
                     :id "x" :command "c" :working-directory "/tmp/" :host "h" :origin 'compile
                     :state 'active :started-at 1.0 :log-file log :backend 'local))
           (add (lambda (text) (let ((coding-system-for-write 'utf-8-unix))
                                 (write-region text nil log t 'quiet))))
           (buf (generate-new-buffer "view")))
      (unwind-protect
          (save-window-excursion
            (switch-to-buffer buf)
            (funcall add "one\r\n\e[31m/etc/hosts:3: error: a\r\nred 1")
            (vtermrs-detached-log-mode)
            (vtermrs-detached--render-log-buffer session)
            (goto-char (point-min))
            (search-forward "hosts")
            (push-mark (point) t)
            (let ((mark (mark t)) (kept (copy-marker (point))))
              (backward-char 2)
              (funcall add "0%\r한글\e[0m plain\r\nlast")
              (vtermrs-detached--update-view buf session)
              (should (looking-at "ts:3"))
              (should (= (mark t) mark kept))
              (should (string-suffix-p "error: a\n한글 plain\nlast" (buffer-string)))
              ;; The color goes on from the line before.
              (search-forward "한")
              (should (cl-some (lambda (o) (overlay-get o 'face)) (overlays-at (1- (point)))))
              (search-forward "plain")
              (should-not (cl-some (lambda (o) (overlay-get o 'face)) (overlays-at (1- (point))))))
            ;; What the incomplete line sets does not reach the text before it.
            (funcall add "\na \e[1mbo")
            (vtermrs-detached--update-view buf session)
            (funcall add "ld\e[0m plain")
            ;; Nor does narrowing stop the updates.
            (narrow-to-region (point) (1+ (point)))
            (vtermrs-detached--update-view buf session)
            (should (= (buffer-size) (save-restriction (widen) (- (point-max) (point-min)))))
            (widen)
            (goto-char (point-max))
            (search-backward "a bold plain")
            (should-not (cl-some (lambda (o) (overlay-get o 'face)) (overlays-at (point))))
            (should (cl-some (lambda (o) (overlay-get o 'face)) (overlays-at (+ 3 (point)))))
            (funcall add "\nlast")
            (vtermrs-detached--update-view buf session)
            ;; At the end it follows.
            (goto-char (point-max))
            (funcall add " more\nnew")
            (vtermrs-detached--update-view buf session)
            (should (eobp))
            (should (looking-back "last more\nnew" (point-min)))
            ;; Much output: the text at point stays there while the start goes.
            (funcall add (concat "\n" (mapconcat #'number-to-string (number-sequence 1000 1600) "\n") "\n"))
            (vtermrs-detached--update-view buf session)
            (goto-char (point-min))
            (search-forward "1550\n")
            (dotimes (i 3)
              (funcall add (concat (mapconcat #'number-to-string
                                              (number-sequence (+ 2000 (* i 100)) (+ 2099 (* i 100))) "\n")
                                   "\n"))
              (vtermrs-detached--update-view buf session)
              (should (looking-at "1551\n")))
            (should (< (buffer-size) 6000))
            (should (string-match-p "\\`Command: c\n" (buffer-string)))
            ;; It ends, with more output at once than is shown.
            (goto-char (point-max))
            (funcall add (concat (make-string 5000 ?x) "\n" (make-string 1500 ?한) "\nlast one\n"))
            (setf (vtermrs-detached-session-state session) 'inactive
                  (vtermrs-detached-session-status session) 'success)
            (vtermrs-detached--update-view buf session)
            (should (string-suffix-p "─\n한" (replace-regexp-in-string "\\(─\n.\\)\\(?:.\\|\n\\)*" "\\1"
                                                                    (buffer-string))))
            (should (string-suffix-p "한\nlast one\n" (buffer-string)))
            (should (string-match-p "success" (buffer-string)))
            (should-not (string-match-p "active" (buffer-string)))
            ;; A shorter log is another one.
            (write-region "NEW\n" nil log nil 'quiet)
            (vtermrs-detached--update-view buf session)
            (should (string-suffix-p "─\nNEW\n" (buffer-string))))
        (when (buffer-live-p buf)
          (with-current-buffer buf
            (when vtermrs-detached--view-timer (cancel-timer vtermrs-detached--view-timer)))
          (kill-buffer buf))))))

(ert-deftest vtermrs-detached-test-view-follows-the-session ()
  "The output of an active session appears in its buffer."
  (vtermrs-detached-test--with-sandbox
    (let* ((session (vtermrs-detached-start-session "sleep 1; echo RESULT-$((2+2))" 'shell-command "/tmp/"))
           (buf (save-window-excursion (vtermrs-detached-view-session session)))
           (deadline (+ (float-time) 30)))
      (unwind-protect
          (with-current-buffer buf
            (should (string-match-p "active" (buffer-string)))
            (goto-char (point-max))
            (while (and (not (string-match-p "success" (buffer-string))) (< (float-time) deadline))
              (accept-process-output nil 0.1))
            (should (string-match-p "success\\(?:.\\|\n\\)*RESULT-4" (buffer-string)))
            (should (eobp))
            (should-not vtermrs-detached--view-timer))
        (kill-buffer buf)))))

(ert-deftest vtermrs-detached-test-view-copy-diff-annotate-and-delete ()
  "View buffer enables compilation-minor-mode; copy, diff, annotate, and delete work end-to-end."
  (vtermrs-detached-test--with-sandbox
    (let ((s1 (vtermrs-detached-start-session "echo ALPHA" 'compile "/tmp/"))
          (s2 (vtermrs-detached-start-session "echo BETA" 'shell-command "/tmp/")))
      (should (vtermrs-detached-test--wait-inactive s1 5.0))
      (should (vtermrs-detached-test--wait-inactive s2 5.0))

      ;; View buffer
      (let ((view-buf (vtermrs-detached-view-session s1)))
        (unwind-protect
            (with-current-buffer view-buf
              (should (derived-mode-p 'vtermrs-detached-log-mode))
              (should compilation-minor-mode)
              (should (string-match-p "ALPHA" (buffer-string))))
          (when (buffer-live-p view-buf) (kill-buffer view-buf))))

      ;; Copy output
      (let ((kill-ring nil))
        (vtermrs-detached-copy-output s1)
        (should (string-match-p "ALPHA" (car kill-ring))))

      ;; Diff two sessions
      (let ((diff-buf (vtermrs-detached-diff-sessions s1 s2)))
        (unwind-protect
            (with-current-buffer diff-buf
              (should (string-match-p "ALPHA" (buffer-string)))
              (should (string-match-p "BETA" (buffer-string))))
          (when (buffer-live-p diff-buf) (kill-buffer diff-buf))))

      ;; Annotate
      (vtermrs-detached-annotate-session s1 "release-check")
      (should (equal (vtermrs-detached-session-annotation s1) "release-check"))

      ;; Delete single session removes log file and DB entry
      (let ((lf1 (vtermrs-detached-session-log-file s1)))
        (should (file-exists-p lf1))
        (vtermrs-detached-delete-session s1)
        (should-not (file-exists-p lf1))
        (should-not (vtermrs-detached-get-session (vtermrs-detached-session-id s1))))

      ;; Delete inactive sessions cleans up s2
      (should (= (vtermrs-detached-delete-inactive-sessions) 1))
      (should (= (length (vtermrs-detached-get-sessions)) 0)))))

(ert-deftest vtermrs-detached-test-list-ui-narrow-and-kill-rerun ()
  "Tabulated list UI renders, filters/clears properly, and kill/rerun operate safely."
  (vtermrs-detached-test--with-sandbox
    (let ((s-sleep (vtermrs-detached-start-session "sleep 30" 'shell-command "/tmp/"))
          (s-fast (vtermrs-detached-start-session "echo FAST_ITEM" 'compile "/tmp/")))
      (should (vtermrs-detached-test--wait-inactive s-fast 5.0))
      (should (vtermrs-detached-session-active-p s-sleep))

      ;; List UI & narrowing
      (let ((list-buf (vtermrs-detached-list-sessions)))
        (with-current-buffer list-buf
          (should (derived-mode-p 'vtermrs-detached-list-mode))
          (should (= (length tabulated-list-entries) 2))
          (vtermrs-detached-list-narrow "FAST_ITEM")
          (should (= (length tabulated-list-entries) 1))
          (vtermrs-detached-list-clear-filter)
          (should (= (length tabulated-list-entries) 2))))

      ;; Kill active session
      (vtermrs-detached-kill-session s-sleep)
      (should-not (vtermrs-detached-session-active-p s-sleep))
      (should (vtermrs-detached-session-failed-p s-sleep))

      ;; Rerun fast session in background
      (let ((s-rerun (vtermrs-detached-rerun-session s-fast t)))
        (should-not (equal (vtermrs-detached-session-id s-rerun)
                           (vtermrs-detached-session-id s-fast)))
        (should (vtermrs-detached-test--wait-inactive s-rerun 5.0))
        (should (vtermrs-detached-session-succeeded-p s-rerun))
        (should (string-match-p "FAST_ITEM" (vtermrs-detached-session-output s-rerun t)))))))

(ert-deftest vtermrs-detached-test-org-babel-and-boundary-guards ()
  "Org Babel :detached advice starts a detached session; empty commands are rejected."
  (vtermrs-detached-test--with-sandbox
    ;; Empty / whitespace-only command rejected
    (should-error (vtermrs-detached-start-session "   " 'shell-command "/tmp/")
                  :type 'user-error)

    ;; Bounded log reader truncates safely
    (let ((big-log (expand-file-name "big.log" (vtermrs-detached--ensure-log-directory))))
      (with-temp-file big-log
        (insert "0123456789ABCDEF"))
      (let ((res (vtermrs-detached--read-log-file big-log 6)))
        (should (equal (car res) "ABCDEF"))
        (should (eq (cdr res) t))))

    ;; Org Babel advice delegates when :detached is nil, intercepts when :detached t
    (let* ((called-orig nil)
           (fake-orig (lambda (_s body _p &rest _r)
                        (setq called-orig body)
                        "ORIG_RESULT")))
      (should (equal (vtermrs-detached--org-babel-sh-advice
                      fake-orig nil "echo passthrough" '((:results . "output")))
                     "ORIG_RESULT"))
      (should (equal called-orig "echo passthrough"))

      (let ((res (vtermrs-detached--org-babel-sh-advice
                  fake-orig nil "echo ORG_DETACHED" '((:detached . t) (:dir . "/tmp/")))))
        (should (string-match-p "vtermrs-detached session " res))
        (let ((sessions (vtermrs-detached-get-sessions)))
          (should (= (length sessions) 1))
          (should (vtermrs-detached-test--wait-inactive (car sessions) 5.0))
          (should (string-match-p "ORG_DETACHED"
                                  (vtermrs-detached-session-output (car sessions) t))))))))

(ert-deftest vtermrs-detached-test-command-bars-and-session-list-integration ()
  "Both `vtermrs-list-sessions' and `vtermrs-detached-list-sessions' render clickable top command bars."
  (vtermrs-detached-test--with-sandbox
    ;; 1. Server session list displays detached command metadata + top command bar
    (let ((vtermrs-enable-session-management t))
      (unwind-protect
          (cl-letf (((symbol-function 'vtermrs--session-server-send-message)
                     (lambda (_msg)
                       '((type . "Sessions")
                         (sessions . (((id . "d-9")
                                       (shell . "/bin/sh")
                                       (cwd . "/tmp")
                                       (command . "make build")
                                       (exit_code . 2)
                                       (attached_clients . 0)
                                       (alive . :json-false))))))))
            (vtermrs-list-sessions)
            (with-current-buffer "*vtermrs-sessions*"
              (should (overlayp vtermrs--command-bar-overlay))
              (let ((bar (overlay-get vtermrs--command-bar-overlay 'before-string)))
                (should (stringp bar))
                (should (string-match-p "\\[RET\\] Attach" bar))
                (should (string-match-p "\\[!\\] Detached Cmd" bar))
                (should (string-match-p "\\[D\\] Detached List" bar)))
              (should (string-match-p "\\[detached\\] make build" (buffer-string)))
              (should (string-match-p "exit:2" (buffer-string)))))
        (when (get-buffer "*vtermrs-sessions*")
          (kill-buffer "*vtermrs-sessions*"))))

    ;; 2. Detached session list displays top command bar and filter indicator
    (let ((s (vtermrs-detached-start-session "echo BAR_TEST" 'shell-command "/tmp/")))
      (should (vtermrs-detached-test--wait-inactive s 5.0))
      (let ((buf (vtermrs-detached-list-sessions)))
        (with-current-buffer buf
          (should (overlayp vtermrs--command-bar-overlay))
          (let ((bar (overlay-get vtermrs--command-bar-overlay 'before-string)))
            (should (string-match-p "\\[RET\\] Open" bar))
            (should (string-match-p "\\[S\\] Sessions" bar))
            (should (string-match-p "Detached (1)" bar)))
          (vtermrs-detached-list-narrow "BAR_TEST")
          (let ((bar2 (overlay-get vtermrs--command-bar-overlay 'before-string)))
            (should (string-match-p "/BAR_TEST/" bar2))))))))

(ert-deftest vtermrs-detached-test-utf8-korean-logs-and-tail-boundary ()
  "Local detached logs preserve multibyte Korean/emoji UTF-8 and align truncated tail reads."
  (vtermrs-detached-test--with-sandbox
    ;; 1. Local process writing Korean + emoji UTF-8 must not be corrupted by raw-text encoding
    (let ((s (vtermrs-detached-start-session
              "printf '한글 출력 테스트 🎉\\n'"
              'shell-command "/tmp/")))
      (should (vtermrs-detached-test--wait-inactive s 5.0))
      (should (vtermrs-detached-session-succeeded-p s))
      (let ((out (vtermrs-detached-session-output s t)))
        (should (string-match-p "한글 출력 테스트" out))
        (should (string-match-p "🎉" out))))

    ;; 2. Truncated tail read landing mid-UTF-8 char aligns past continuation bytes
    (let ((utf8-log (expand-file-name "utf8.log" (vtermrs-detached--ensure-log-directory))))
      (let ((coding-system-for-write 'utf-8-unix))
        (with-temp-file utf8-log
          (insert "한글테스트")))
      ;; 15 bytes total (3 bytes/char); last 7 bytes lands mid-"테"
      (let ((res (vtermrs-detached--read-log-file utf8-log 7)))
        (should (eq (cdr res) t))
        (should (equal (car res) "스트"))))))

(ert-deftest vtermrs-detached-test-command-bar-survives-sort-and-defensive-guards ()
  "Command bar survives `tabulated-list-sort'; invalid regexp, multiline cmd, and :detached no are handled."
  (vtermrs-detached-test--with-sandbox
    ;; 1. Multiline command buffer name is sanitized (no newlines)
    (let ((s (vtermrs-detached-start-session "echo LINE1\necho LINE2" 'shell-command "/tmp/")))
      (should (vtermrs-detached-test--wait-inactive s 5.0))
      (let ((view-buf (vtermrs-detached-view-session s)))
        (unwind-protect
            (should-not (string-match-p "[\r\n]" (buffer-name view-buf)))
          (when (buffer-live-p view-buf) (kill-buffer view-buf))))

      ;; 2. Command bar survives tabulated-list-sort (which calls tabulated-list-print)
      (let ((buf (vtermrs-detached-list-sessions)))
        (with-current-buffer buf
          (tabulated-list-sort 0)
          (should (overlayp vtermrs--command-bar-overlay))
          (should (string-match-p "\\[RET\\] Open"
                                  (overlay-get vtermrs--command-bar-overlay 'before-string)))
          ;; 3. Invalid filter regexp signals user-error cleanly without breaking list
          (should-error (vtermrs-detached-list-narrow "[unclosed") :type 'user-error)
          (should-not (vtermrs-detached--matches-filter-p s "[unclosed")))))

    ;; 4. Org Babel :detached "no" / "false" / "nil" must NOT detach
    (let ((called 0))
      (let ((fake-orig (lambda (_s _b _p &rest _r)
                         (setq called (1+ called))
                         "PASSTHROUGH")))
        (dolist (val '("no" "NO" "false" "nil" "0"))
          (should (equal (vtermrs-detached--org-babel-sh-advice
                          fake-orig nil "echo nope" `((:detached . ,val)))
                         "PASSTHROUGH")))
        (should (= called 5))))))

(provide 'vtermrs-detached-test)
;;; vtermrs-detached-test.el ends here
