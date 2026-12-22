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

(ert-deftest vtermrs-detached-test-short-command-output-is-not-lost ()
  "Short commands keep their output and exit code even when they exit at once."
  (vtermrs-detached-test--with-sandbox
    (dotimes (i 15)
      (let ((s (vtermrs-detached-start-session
                (format "echo \"RUN '%d'\"; exit 7" i) 'shell-command "/tmp/")))
        (should (vtermrs-detached-test--wait-inactive s 5.0))
        (should (equal (vtermrs-detached-session-output s t) (format "RUN '%d'\n" i)))
        (should (= (vtermrs-detached-session-exit-code s) 7))))))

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
