;;; vtermrs-scrollback-test.el --- ERT regression tests for 4-backend scrollback & rendering -*- lexical-binding: t; -*-

(require 'ert)
(require 'cl-lib)
(require 'vtermrs)

(defconst vtermrs-test--all-backends '(libvtermrs wezterm ghostty alacritty)
  "All 4 VT backends tested for scrollback and rendering conformance in Emacs.")

(defun vtermrs-test--run-with-backend (backend fn)
  "Create a temporary vtermrs buffer with BACKEND and call FN with the term handle."
  (with-temp-buffer
    (let* ((vtermrs-backend backend)
           (term (vtermrs--new 10 40 1000 nil nil nil nil nil)))
      (funcall fn term))))

(ert-deftest vtermrs-scrollback-4backends-multiline-refresh ()
  "Multi-line scroll must render both scrollback lines and updated visible screen rows."
  (dolist (backend vtermrs-test--all-backends)
    (vtermrs-test--run-with-backend
     backend
     (lambda (term)
       (let ((lines (mapconcat (lambda (i) (format "SB-LINE-%03d\r\n" i))
                               (number-sequence 0 39)
                               "")))
         (vtermrs--write-input term (concat lines "VISIBLE-END\r\n"))
         (vtermrs--redraw-force term)
         (let ((txt (buffer-substring-no-properties (point-min) (point-max))))
           (should (string-match-p "SB-LINE-000" txt))
           (should (string-match-p "SB-LINE-039" txt))
           (should (string-match-p "VISIBLE-END" txt))
           (should (> (count-lines (point-min) (point-max)) 35))))))))

(ert-deftest vtermrs-scrollback-4backends-resize-grow-past-old-height ()
  "Growing terminal height after scrollback must render rows past the old height."
  (dolist (backend vtermrs-test--all-backends)
    (vtermrs-test--run-with-backend
     backend
     (lambda (term)
       (let ((lines (mapconcat (lambda (i) (format "PRE-%02d\r\n" i))
                               (number-sequence 0 24)
                               "")))
         (vtermrs--write-input term lines)
         (vtermrs--redraw-force term)
         ;; Grow from 10x40 to 25x80 and write on row 21 (past old height 10)
         (vtermrs--set-size term 25 80)
         (vtermrs--write-input term "\x1b[21;1HROW20_EMACS_OK\r\n")
         (vtermrs--redraw-force term)
         (let ((txt (buffer-substring-no-properties (point-min) (point-max))))
           (should (string-match-p "ROW20_EMACS_OK" txt))))))))

(ert-deftest vtermrs-scrollback-4backends-alt-screen-no-duplication ()
  "Alt-screen enter/exit must not duplicate primary scrollback lines in Emacs buffer."
  (dolist (backend vtermrs-test--all-backends)
    (vtermrs-test--run-with-backend
     backend
     (lambda (term)
       (let ((lines (mapconcat (lambda (i) (format "PRI-%02d\r\n" i))
                               (number-sequence 0 19)
                               "")))
         (vtermrs--write-input term lines)
         (vtermrs--redraw-force term)
         (let ((lines-before (count-lines (point-min) (point-max))))
           (vtermrs--write-input term "\x1b[?1049hALT-CONTENT\r\n\x1b[?1049l")
           (vtermrs--redraw-force term)
           (let ((lines-after (count-lines (point-min) (point-max))))
             (should (<= lines-after (+ lines-before 2))))))))))

(ert-deftest vtermrs-scrollback-4backends-korean-color-face-alignment ()
  "Colored Korean UTF-8 text must have Emacs face applied at exact character positions."
  (dolist (backend vtermrs-test--all-backends)
    (vtermrs-test--run-with-backend
     backend
     (lambda (term)
       (vtermrs--write-input term "한글앞 \x1b[32m초록색\x1b[0m 뒤\r\n")
       (vtermrs--redraw-force term)
       (goto-char (point-min))
       (should (search-forward "초록색" nil t))
       (let* ((start (match-beginning 0))
              (end (match-end 0))
              (ovs (overlays-at start))
              (tp (get-text-property start 'face)))
         (should (or tp (cl-some (lambda (o) (overlay-get o 'face)) ovs)))
         ;; Character after "초록색" (" 뒤") should NOT carry the green face
         (let ((after-ovs (overlays-at end))
               (after-tp (get-text-property end 'face)))
           (should-not (or after-tp (cl-some (lambda (o) (overlay-get o 'face)) after-ovs)))))))))

(defun vtermrs-test--pump-until (buf pred timeout)
  "Pump PTY output and render BUF until PRED returns non-nil or TIMEOUT expires."
  (let ((deadline (+ (float-time) timeout))
        (ok nil))
    (while (and (not ok) (< (float-time) deadline))
      (accept-process-output nil 0.05)
      (with-current-buffer buf
        (when vtermrs--term
          (vtermrs--do-render))
        (when (funcall pred)
          (setq ok t))))
    ok))

(defun vtermrs-test--shows (buf predicate timeout)
  "Wait until PREDICATE is non-nil in BUF, or fail after TIMEOUT with its text."
  (or (vtermrs-test--pump-until buf predicate timeout)
      (with-current-buffer buf
        (ert-fail (list vtermrs-backend (process-status vtermrs--process)
                        (buffer-substring-no-properties
                         (max (point-min) (- (point-max) 1500)) (point-max)))))))

(ert-deftest vtermrs-scrollback-4backends-live-pty-ls-find-htop ()
  "Live PTY workload across all 4 backends: ls, find streaming scrollback, and htop alt-screen."
  ;; Emacs 27 has a frame of 10 columns in batch mode.
  (skip-unless (>= (frame-width) 40))
  (let ((htop-bin (executable-find "htop"))
        (root (file-name-directory (locate-library "vtermrs"))))
    (dolist (backend vtermrs-test--all-backends)
      (let* ((vtermrs-backend backend)
             (vtermrs-shell "/bin/sh")
             (vtermrs-use-async-channel nil)
             (buf (vtermrs-direct)))
        (unwind-protect
            (with-current-buffer buf
              (accept-process-output nil 0.15)
              ;; 1. ls command
              (vtermrs-send-string (format "ls -la %s; echo LS_ERT_DONE\n" root))
              (should (vtermrs-test--shows
                       buf
                       (lambda ()
                         (string-match-p "^LS_ERT_DONE"
                                         (buffer-substring-no-properties (point-min) (point-max))))
                       20.0))
              (should (string-match-p "Cargo\\.toml"
                                      (buffer-substring-no-properties (point-min) (point-max))))
              ;; 2. find streaming scrollback
              (vtermrs-send-string (format "find %ssrc -maxdepth 2; echo FIND_ERT_DONE\n" root))
              (should (vtermrs-test--shows
                       buf
                       (lambda ()
                         (string-match-p "^FIND_ERT_DONE"
                                         (buffer-substring-no-properties (point-min) (point-max))))
                       20.0))
              (let ((lines-after-find (count-lines (point-min) (point-max))))
                (should (> lines-after-find 30))
                ;; 3. htop full-screen TUI (if installed)
                (when htop-bin
                  (vtermrs-send-string (format "TERM=xterm-256color %s\n" htop-bin))
                  (should (vtermrs-test--shows
                           buf
                           (lambda ()
                             (let ((s (buffer-substring-no-properties (point-min) (point-max))))
                               (and (string-match-p "PID" s) (string-match-p "USER" s))))
                           20.0))
                  ;; Alt-screen buffer must not leak prior scrollback
                  (should (<= (count-lines (point-min) (point-max)) 30))
                  (vtermrs-send-key "<down>" nil nil nil)
                  (accept-process-output nil 0.1)
                  (vtermrs--do-render)
                  (vtermrs-send-string "q")
                  (accept-process-output nil 0.2)
                  (vtermrs--do-render)
                  (vtermrs-send-string "echo HTOP_ERT_DONE\n")
                  (should (vtermrs-test--shows
                           buf
                           (lambda ()
                             (string-match-p "^HTOP_ERT_DONE"
                                             (buffer-substring-no-properties (point-min) (point-max))))
                           20.0))
                  (let ((txt-after (buffer-substring-no-properties (point-min) (point-max))))
                    (should (string-match-p "FIND_ERT_DONE" txt-after))
                    (should-not (string-match-p "F10Quit" txt-after)))))
              (vtermrs-send-string "exit\n")
              (accept-process-output nil 0.1))
          (when (buffer-live-p buf)
            (let ((kill-buffer-query-functions nil))
              (kill-buffer buf))))))))

(ert-deftest vtermrs-scrollback-4backends-partial-update-colored-prompt-typing ()
  "After full redraw with colored Unicode prompt, partial-row typing must not leave stale overlays or shift colors."
  (dolist (backend vtermrs-test--all-backends)
    (vtermrs-test--run-with-backend
     backend
     (lambda (term)
       ;; 1. Full redraw with scrollback + colored Unicode prompt on the last row (row 9)
       (let ((prefix (mapconcat (lambda (i) (format "OUT-%02d\r\n" i))
                                (number-sequence 0 14)
                                "")))
         (vtermrs--write-input term (concat prefix "\x1b[36m❯\x1b[0m 한글 "))
         (vtermrs--redraw-force term))

       ;; 2. Now type colored text incrementally using partial-row `vtermrs--redraw`
       (vtermrs--write-input term "\x1b[32m테스트\x1b[0m 끝")
       (vtermrs--redraw term)

       ;; 3. Verify exact text, exact face alignment (no UTF-8 byte shift, no stale overlays)
       (goto-char (point-min))
       (should (search-forward "❯ 한글 테스트 끝" nil t))
       (let* ((line-start (line-beginning-position))
              (line-end (line-end-position))
              (green-start (save-excursion
                             (goto-char line-start)
                             (search-forward "테스트" line-end)
                             (match-beginning 0)))
              (green-end (+ green-start (length "테스트"))))
         ;; "한글" (between prompt icon and "테스트") must NOT have any face
         (let* ((kr-pos (save-excursion
                          (goto-char line-start)
                          (search-forward "한글" line-end)
                          (match-beginning 0)))
                (kr-ovs (overlays-at kr-pos))
                (kr-tp (get-text-property kr-pos 'face)))
           (should-not (or kr-tp (cl-some (lambda (o) (overlay-get o 'face)) kr-ovs))))
         ;; "테스트" must have face at its exact start AND NOT bleed onto " 끝"
         (should (or (get-text-property green-start 'face)
                     (cl-some (lambda (o) (overlay-get o 'face)) (overlays-at green-start))))
         (should-not (or (get-text-property green-end 'face)
                         (cl-some (lambda (o) (overlay-get o 'face)) (overlays-at green-end)))))))))

(ert-deftest vtermrs-release-download-urls-match-ci-assets ()
  "Verify download URLs for macOS, Linux, and Windows match GitHub Actions release asset names."
  (let ((vtermrs-github-repo "hwiorn/Emacs-VTermRS")
        (vtermrs-version "0.1.0"))
    ;; macOS aarch64
    (let ((system-type 'darwin)
          (system-configuration "aarch64-apple-darwin"))
      (should (string= (vtermrs--download-url "vtermrs-module")
                       "https://github.com/hwiorn/Emacs-VTermRS/releases/download/v0.1.0/vtermrs-module-macos-aarch64.dylib"))
      (should (string= (vtermrs--server-download-url)
                       "https://github.com/hwiorn/Emacs-VTermRS/releases/download/v0.1.0/vtermrs-macos-aarch64")))
    ;; Linux x86_64
    (let ((system-type 'gnu/linux)
          (system-configuration "x86_64-pc-linux-gnu"))
      (should (string= (vtermrs--download-url "vtermrs-module")
                       "https://github.com/hwiorn/Emacs-VTermRS/releases/download/v0.1.0/vtermrs-module-linux-x86_64.so"))
      (should (string= (vtermrs--server-download-url)
                       "https://github.com/hwiorn/Emacs-VTermRS/releases/download/v0.1.0/vtermrs-linux-x86_64")))
    ;; Linux aarch64 (ARM64)
    (let ((system-type 'gnu/linux)
          (system-configuration "aarch64-unknown-linux-gnu"))
      (should (string= (vtermrs--download-url "vtermrs-module")
                       "https://github.com/hwiorn/Emacs-VTermRS/releases/download/v0.1.0/vtermrs-module-linux-aarch64.so"))
      (should (string= (vtermrs--server-download-url)
                       "https://github.com/hwiorn/Emacs-VTermRS/releases/download/v0.1.0/vtermrs-linux-aarch64")))
    ;; Linux armv7 (32-bit ARM)
    (let ((system-type 'gnu/linux)
          (system-configuration "armv7l-unknown-linux-gnueabihf"))
      (should (string= (vtermrs--download-url "vtermrs-module")
                       "https://github.com/hwiorn/Emacs-VTermRS/releases/download/v0.1.0/vtermrs-module-linux-armv7.so"))
      (should (string= (vtermrs--server-download-url)
                       "https://github.com/hwiorn/Emacs-VTermRS/releases/download/v0.1.0/vtermrs-linux-armv7")))
    ;; Windows x86_64 (module .dll + server .exe)
    (let ((system-type 'windows-nt)
          (system-configuration "x86_64-w64-mingw32"))
      (should (string= (vtermrs--download-url "vtermrs-module")
                       "https://github.com/hwiorn/Emacs-VTermRS/releases/download/v0.1.0/vtermrs-module-windows-x86_64.dll"))
      (should (string= (vtermrs--server-download-url)
                       "https://github.com/hwiorn/Emacs-VTermRS/releases/download/v0.1.0/vtermrs-windows-x86_64.exe")))
    ;; Windows aarch64 (ARM64 module .dll + server .exe)
    (let ((system-type 'windows-nt)
          (system-configuration "aarch64-pc-windows-msvc"))
      (should (string= (vtermrs--download-url "vtermrs-module")
                       "https://github.com/hwiorn/Emacs-VTermRS/releases/download/v0.1.0/vtermrs-module-windows-aarch64.dll"))
      (should (string= (vtermrs--server-download-url)
                       "https://github.com/hwiorn/Emacs-VTermRS/releases/download/v0.1.0/vtermrs-windows-aarch64.exe")))
    ;; "latest" version uses releases/latest/download
    (let ((vtermrs-version "latest")
          (system-type 'darwin)
          (system-configuration "x86_64-apple-darwin"))
      (should (string= (vtermrs--download-url "vtermrs-module")
                       "https://github.com/hwiorn/Emacs-VTermRS/releases/latest/download/vtermrs-module-macos-x86_64.dylib")))))

(provide 'vtermrs-scrollback-test)
;;; vtermrs-scrollback-test.el ends here
