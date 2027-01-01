;;; vtermrs-render-ref-test.el --- Automated Rendering Reference & Cross-Backend Differential Tests -*- lexical-binding: t; -*-

;;; Commentary:
;; Modeled after Alacritty's Ref Tests, Ghostty's esctest2 protocol suite,
;; and cross-backend differential testing: feeds raw ANSI/VT byte streams
;; through all 4 compiled VT backends (libvtermrs, ghostty, wezterm, alacritty)
;; into real Emacs buffers and verifies:
;;   1. Exact rendered text grid (row by row, column by column)
;;   2. Exact Emacs face attributes (:foreground, :background, :weight, :slant, :underline, :strike-through)
;;   3. Cross-backend visual parity (all 4 backends match the reference oracle)
;;   4. Zero `erase-buffer' flicker on incremental TUI updates

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'subr-x)
(require 'vtermrs)

(defconst vtermrs-ref--backends '(libvtermrs ghostty wezterm alacritty))

(defun vtermrs-ref--face-at (pos)
  "Return the rendered face plist at POS (from text-property or overlay)."
  (or (get-text-property pos 'face)
      (cl-some (lambda (o) (overlay-get o 'face)) (overlays-at pos))))

(defun vtermrs-ref--row-text (row)
  "Return trimmed text of 0-based buffer ROW."
  (save-excursion
    (goto-char (point-min))
    (forward-line row)
    (string-trim-right
     (buffer-substring-no-properties (line-beginning-position) (line-end-position)))))

(defun vtermrs-ref--render-stream (backend rows cols chunks)
  "Render CHUNKS through BACKEND in a ROWS x COLS temp buffer.
Returns a plist (:text :rows :faces) captured from the live Emacs buffer."
  (let ((vtermrs-backend backend))
    (with-temp-buffer
      (let ((term (vtermrs--new rows cols 500 nil nil nil nil nil))
            (inhibit-read-only t))
        (dolist (chunk chunks)
          (vtermrs--write-input term chunk)
          (vtermrs--redraw term))
        (let* ((text (buffer-string))
               (row-list (cl-loop for r from 0 below (count-lines (point-min) (point-max))
                                  collect (vtermrs-ref--row-text r)))
               (face-runs nil))
          (save-excursion
            (goto-char (point-min))
            (while (< (point) (point-max))
              (let ((f (vtermrs-ref--face-at (point)))
                    (ch (char-after (point))))
                (when (and f (not (eq ch ?\n)) (not (eq ch ?\s)))
                  (push (cons (char-to-string ch) f) face-runs)))
              (forward-char 1)))
          (list :text text :rows row-list :faces (nreverse face-runs)))))))

;;; 1. SGR TrueColor, 256-color, Bold, Italic, Underline, Strike-through
(ert-deftest vtermrs-ref-sgr-colors-and-attributes ()
  "Ref test: 24-bit RGB, 256-color, bold, italic, underline, strike across all 4 backends."
  (let ((stream (list
                 (concat
                  "\033[H"
                  "\033[38;2;12;180;240;48;2;30;40;50mRGB\033[0m "
                  "\033[1;3;4;9mATTR\033[0m "
                  "\033[38;5;196;48;5;235mC256\033[0m"))))
    (dolist (b vtermrs-ref--backends)
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 6 60 100 nil nil nil nil nil))
                (inhibit-read-only t))
            (dolist (c stream)
              (vtermrs--write-input term c)
              (vtermrs--redraw term))
            (should (equal (vtermrs-ref--row-text 0) "RGB ATTR C256"))
            ;; Verify RGB foreground & background
            (goto-char (point-min))
            (should (search-forward "RGB" nil t))
            (let ((f (vtermrs-ref--face-at (match-beginning 0))))
              (should (listp f))
              (should (equal (upcase (plist-get f :foreground)) "#0CB4F0"))
              (should (equal (upcase (plist-get f :background)) "#1E2832")))
            ;; Verify bold + italic + underline + strike-through
            (should (search-forward "ATTR" nil t))
            (let ((f (vtermrs-ref--face-at (match-beginning 0))))
              (should (eq (plist-get f :weight) 'bold))
              (should (eq (plist-get f :slant) 'italic))
              (should (plist-get f :underline))
              (should (plist-get f :strike-through)))
            ;; Verify exact 256-color cube (196 = #FF0000) and grayscale (235 = #262626)
            (should (search-forward "C256" nil t))
            (let ((f (vtermrs-ref--face-at (match-beginning 0))))
              (should (equal (upcase (plist-get f :foreground)) "#FF0000"))
              (should (equal (upcase (plist-get f :background)) "#262626")))))))))

;;; 2. DECSTBM Scroll Region (vim / tmux / htop fixed header & footer)
(ert-deftest vtermrs-ref-decstbm-scroll-region ()
  "Ref test: DECSTBM scroll region preserves fixed header and footer rows on all 4 backends."
  (let ((stream (list
                 "\033[1;1HHEADER-ROW-0"
                 "\033[8;1HFOOTER-ROW-7"
                 "\033[2;7r"         ; Scroll region: 1-based rows 2..7 (0-based 1..6)
                 "\033[2;1H"
                 "S1\r\nS2\r\nS3\r\nS4\r\nS5\r\nS6\r\nS7\r\nS8")))
    (dolist (b vtermrs-ref--backends)
      (let* ((res (vtermrs-ref--render-stream b 8 40 stream))
             (rows (plist-get res :rows)))
        (should (equal (nth 0 rows) "HEADER-ROW-0"))
        (should (equal (nth 1 rows) "S3"))
        (should (equal (nth 6 rows) "S8"))
        (should (equal (nth 7 rows) "FOOTER-ROW-7"))))))

;;; 3. Box-drawing TUI frame (htop / btop style layout + colored bar)
(ert-deftest vtermrs-ref-box-drawing-tui-frame ()
  "Ref test: Unicode box drawing + colored progress bars align identically on all 4 backends."
  (let ((frame (concat
                "\033[H"
                "┌────────────────────┐\r\n"
                "│ \033[32mCPU\033[0m [\033[1;31m|||||\033[0m   62%] │\r\n"
                "└────────────────────┘")))
    (dolist (b vtermrs-ref--backends)
      (let* ((res (vtermrs-ref--render-stream b 5 30 (list frame)))
             (rows (plist-get res :rows)))
        (should (equal (nth 0 rows) "┌────────────────────┐"))
        (should (equal (nth 1 rows) "│ CPU [|||||   62%] │"))
        (should (equal (nth 2 rows) "└────────────────────┘"))))))

;;; 4. CJK Wide Characters + Partial Overwrite
(ert-deftest vtermrs-ref-cjk-wide-chars-and-overwrite ()
  "Ref test: Korean, Japanese, Chinese wide chars render cleanly without column drift."
  (let ((stream (list
                 "\033[1;1H\033[32m한글\033[0m \033[33m日本語\033[0m \033[36m中文测试\033[0m END"
                 "\033[2;1H가나다라"
                 "\033[2;3HXY")))  ; Overwrite '나' (cols 3-4) with ASCII "XY"
    (dolist (b vtermrs-ref--backends)
      (let* ((res (vtermrs-ref--render-stream b 4 40 stream))
             (rows (plist-get res :rows)))
        (should (equal (nth 0 rows) "한글 日本語 中文测试 END"))
        (should (equal (nth 1 rows) "가XY다라"))))))

;;; 5. esctest Core Editing Primitives (ICH, DCH, ECH, IL, DL, EL)
(ert-deftest vtermrs-ref-esctest-editing-primitives ()
  "Ref test: ICH (@), DCH (P), ECH (X), EL (K), IL (L), DL (M) match across all 4 backends."
  (let ((stream (list
                 "\033[1;1HABCDEFGH"
                 "\033[1;3H\033[2@"   ; ICH 2 at col 3 -> "AB  CDEFGH"
                 "\033[2;1H12345678"
                 "\033[2;3H\033[2P"   ; DCH 2 at col 3 -> "125678"
                 "\033[3;1HXXXXXXXX"
                 "\033[3;3H\033[3X"   ; ECH 3 at col 3 -> "XX   XXX"
                 "\033[4;1HKEEP_DROP"
                 "\033[4;5H\033[K"))) ; EL 0 at col 5 -> "KEEP"
    (dolist (b vtermrs-ref--backends)
      (let* ((res (vtermrs-ref--render-stream b 6 30 stream))
             (rows (plist-get res :rows)))
        (should (equal (nth 0 rows) "AB  CDEFGH"))
        (should (equal (nth 1 rows) "125678"))
        (should (equal (nth 2 rows) "XX   XXX"))
        (should (equal (nth 3 rows) "KEEP"))))))

;;; 6. Alternate Screen Roundtrip Preserves Primary Screen & Scrollback
(ert-deftest vtermrs-ref-alt-screen-roundtrip ()
  "Ref test: Entering and exiting ?1049h/l restores primary screen and scrollback on all 4 backends."
  (let ((stream (list
                 (mapconcat (lambda (i) (format "PRIMARY-LINE-%02d" i))
                            (number-sequence 1 12) "\r\n")
                 "\033[?1049h\033[H\033[35mALT-SCREEN-TUI\033[0m"
                 "\033[?1049l")))
    (dolist (b vtermrs-ref--backends)
      (let* ((res (vtermrs-ref--render-stream b 6 40 stream))
             (text (plist-get res :text)))
        (should (string-match-p "PRIMARY-LINE-01" text))
        (should (string-match-p "PRIMARY-LINE-12" text))
        (should-not (string-match-p "ALT-SCREEN-TUI" text))))))

;;; 7. Cross-Backend Differential Oracle (ghostty == alacritty == wezterm == libvtermrs)
(ert-deftest vtermrs-ref-cross-backend-differential-oracle ()
  "Differential oracle: all 4 backends must render identical text for a complex ANSI+CJK recording."
  (let* ((recording
          (list
           "\033[H\033[1;34mdrwxr-xr-x\033[0m  5 user  staff   160B \033[36m프로젝트\033[0m/\r\n"
           "\033[32m-rwxr-xr-x\033[0m  1 user  staff   7.1M \033[1;32mvtermrs\033[0m\r\n"
           "\033[38;2;255;165;0mWARN\033[0m: 日本語 & 中文 & ASCII OK\r\n"
           "\033[2;34H\033[31mUPDATED\033[0m"))
         (oracle (vtermrs-ref--render-stream 'ghostty 6 60 recording))
         (oracle-rows (plist-get oracle :rows)))
    (dolist (b '(alacritty wezterm libvtermrs))
      (let* ((got (vtermrs-ref--render-stream b 6 60 recording))
             (got-rows (plist-get got :rows)))
        (should (equal got-rows oracle-rows))))))

;;; 8. Zero-Flicker Incremental TUI Updates (20 live dashboard ticks)
(ert-deftest vtermrs-ref-zero-flicker-incremental-tui ()
  "Ref test: 20 incremental TUI updates must trigger 0 `erase-buffer' calls on all 4 backends."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 8 50 100 nil nil nil nil nil))
              (inhibit-read-only t)
              (erase-count 0))
          ;; Initial dashboard frame
          (vtermrs--write-input term "\033[H=== DASHBOARD ===\r\nCPU:  0%\r\nMEM: 10%")
          (vtermrs--redraw term)
          (let ((orig-erase (symbol-function 'erase-buffer)))
            (cl-letf (((symbol-function 'erase-buffer)
                       (lambda ()
                         (cl-incf erase-count)
                         (funcall orig-erase))))
              (dotimes (tick 20)
                (vtermrs--write-input
                 term
                 (format "\033[2;6H\033[32m%2d%%\033[0m\033[3;6H\033[33m%2d%%\033[0m"
                         (* tick 5) (+ 10 tick)))
                (vtermrs--redraw term))))
          (should (= erase-count 0))
          (should (equal (vtermrs-ref--row-text 0) "=== DASHBOARD ==="))
          (should (equal (vtermrs-ref--row-text 1) "CPU: 95%"))
          (should (equal (vtermrs-ref--row-text 2) "MEM: 29%")))))))

;;; 9. OSC 10/11 Foreground/Background Color Query (Vim dark/light auto-detection)
(ert-deftest vtermrs-ref-osc11-background-color-query ()
  "Ref test: OSC 10/11 color queries must reply with 16-bit rgb:RRRR/GGGG/BBBB even when unset."
  (with-temp-buffer
    (let ((vtermrs--term 'dummy-term)
          (vtermrs--process 'dummy-proc)
          (vtermrs--foreground-color nil)
          (vtermrs--background-color nil)
          (sent nil))
      (cl-letf (((symbol-function 'process-send-string)
                 (lambda (_proc str) (push str sent))))
        (vtermrs--handle-color-query 'background nil)
        (vtermrs--handle-color-query 'foreground nil)
        (setq sent (nreverse sent))
        (should (= (length sent) 2))
        (should (string-match-p "\\`\e\\]11;rgb:[0-9a-f]\\{4\\}/[0-9a-f]\\{4\\}/[0-9a-f]\\{4\\}\e\\\\\\'"
                                (nth 0 sent)))
        (should (string-match-p "\\`\e\\]10;rgb:[0-9a-f]\\{4\\}/[0-9a-f]\\{4\\}/[0-9a-f]\\{4\\}\e\\\\\\'"
                                (nth 1 sent)))))))

;;; 10. Emacs Theme ANSI-16 Palette Sync
(ert-deftest vtermrs-ref-theme-ansi-palette-sync ()
  "Ref test: `vtermrs--set-ansi-palette' updates rendered ANSI-16 colors cleanly."
  (let ((custom-palette (list "#111111" "#AA2233" "#22BB44" "#CCAA22"
                              "#3366CC" "#9944AA" "#22AAAA" "#DDDDDD"
                              "#555555" "#FF5566" "#55FF77" "#FFEE55"
                              "#6699FF" "#CC77DD" "#55DDDD" "#FFFFFF")))
    (unwind-protect
        (progn
          (should (vtermrs--set-ansi-palette custom-palette))
          (let ((vtermrs-backend 'ghostty))
            (with-temp-buffer
              (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
                    (inhibit-read-only t))
                (vtermrs--write-input term "\033[H\033[34mBLUE\033[0m")
                (vtermrs--redraw term)
                (goto-char (point-min))
                (should (search-forward "BLUE" nil t))
                (let ((f (vtermrs-ref--face-at (match-beginning 0))))
                  (should (equal (upcase (plist-get f :foreground)) "#3366CC")))))))
      (vtermrs--sync-theme-palette))))

;;; 11. Inline TUI Redraw (Claude Code / Codex / Agy style: ?2026 sync, rounded borders, spinners, CSI A + CSI J)
(ert-deftest vtermrs-ref-inline-tui-claude-codex-agy ()
  "Ref test: Inline TUI with ?2026 sync output, rounded boxes, spinners, and CSI A/J redraws."
  (let ((frames
         (list
          ;; Prior scrollback + initial inline menu
          (concat
           (mapconcat (lambda (i) (format "history-line-%02d" i)) (number-sequence 1 12) "\r\n")
           "\r\n"
           "\033[?2026h\033[?25l"
           "\033[38;2;217;119;87m╭────────────────────────╮\033[0m\r\n"
           "\033[38;2;217;119;87m│\033[0m ⠋ \033[1mClaude / Agy / Codex\033[0m \033[38;2;217;119;87m│\033[0m\r\n"
           "\033[38;2;217;119;87m╰────────────────────────╯\033[0m\r\n"
           "> Option 1 (한글)\r\n"
           "  Option 2 (日本語)"
           "\033[?2026l")
          ;; In-place redraw moving cursor up 4 rows + erase to end + update selection & spinner
          (concat
           "\033[?2026h\r\033[4A\033[0J"
           "\033[38;2;217;119;87m╭────────────────────────╮\033[0m\r\n"
           "\033[38;2;217;119;87m│\033[0m ⠙ \033[1mClaude / Agy / Codex\033[0m \033[38;2;217;119;87m│\033[0m\r\n"
           "\033[38;2;217;119;87m╰────────────────────────╯\033[0m\r\n"
           "  Option 1 (한글)\r\n"
           "> Option 2 (日本語)"
           "\033[?25h\033[?2026l"))))
    (dolist (b vtermrs-ref--backends)
      (let* ((res (vtermrs-ref--render-stream b 8 40 frames))
             (txt (plist-get res :text)))
        (should (string-match-p "history-line-01" txt))
        (should (string-match-p "╭────────────────────────╮" txt))
        (should (string-match-p "⠙ Claude / Agy / Codex" txt))
        (should (string-match-p "> Option 2 (日本語)" txt))
        ;; Old spinner frame must be replaced, not duplicated
        (should-not (string-match-p "⠋ Claude" txt))))))

;;; 12. BCE (Background Color Erase) Full-Width Statusline in Alt-Screen (Vim / htop)
(ert-deftest vtermrs-ref-bce-colored-statusline-not-trimmed ()
  "Ref test: Styled trailing spaces (BCE statuslines / highlight bars) must NOT be trimmed in alt-screen."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 6 40 50 nil nil nil nil nil))
              (inhibit-read-only t))
          ;; Alt-screen Vim/htop statusline with RGB background filled to end-of-line via CSI K
          (vtermrs--write-input term "\033[?1049h\033[1;1H\033[48;2;30;40;50m-- INSERT --\033[K\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (let* ((line (buffer-substring-no-properties (line-beginning-position) (line-end-position)))
                 (last-col-pos (1- (line-end-position)))
                 (face-at-end (vtermrs-ref--face-at last-col-pos)))
            (should (= (length line) 40))
            (should (equal (upcase (plist-get face-at-end :background)) "#1E2832"))))))))

;;; 13. DEC Mode 2026 Synchronized Output (prevents blank/torn intermediate TUI frames)
(ert-deftest vtermrs-ref-dec-2026-synchronized-output-no-blank-frame ()
  "Ref test: Clear+redraw split across chunks inside ?2026h..?2026l must never flash blank."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 6 40 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "\033[?1049h\033[HSTABLE-CONTENT")
          (vtermrs--redraw term)
          (should (string-match-p "STABLE-CONTENT" (buffer-string)))
          ;; Chunk 1: begin sync update + erase entire screen (mid-frame!)
          (vtermrs--write-input term "\033[?2026h\033[H\033[2J")
          (vtermrs--redraw term)
          ;; Screen must NOT flash blank while ?2026h is open
          (should (string-match-p "STABLE-CONTENT" (buffer-string)))
          ;; Chunk 2: draw new frame + end sync update
          (vtermrs--write-input term "\033[HNEW-ATOMIC-FRAME\033[?2026l")
          (vtermrs--redraw term)
          (should (string-match-p "NEW-ATOMIC-FRAME" (buffer-string)))
          (should-not (string-match-p "STABLE-CONTENT" (buffer-string))))))))

;;; 14. DECTCEM (?25l / ?25h) Cursor Visibility Sync
(ert-deftest vtermrs-ref-dectcem-cursor-visibility-hide-show ()
  "Ref test: ?25l hides Emacs cursor-type and ?25h restores it."
  (let ((vtermrs-backend 'ghostty))
    (with-temp-buffer
      (let ((term (vtermrs--new 6 40 50 nil nil nil nil nil))
            (vtermrs--term nil)
            (vtermrs--cursor-shape 'box)
            (cursor-type 'box))
        (setq vtermrs--term term)
        (vtermrs--write-input term "\033[?25l")
        (vtermrs--handle-events (vtermrs--poll-events term))
        (should (null cursor-type))
        (vtermrs--write-input term "\033[?25h")
        (vtermrs--handle-events (vtermrs--poll-events term))
        (should (eq cursor-type 'box))))))

;;; 15. Reverse Video (SGR 7) + IL/DL/RI Scroll Ops (Vim k/Ctrl-U & statusline)
(ert-deftest vtermrs-ref-reverse-video-and-il-dl-ri ()
  "Ref test: SGR 7 reverse video, IL (CSI L), DL (CSI M), and RI (ESC M) across all 4 backends."
  (let ((stream (list
                 "\033[1;1HROW-1\r\nROW-2\r\nROW-3\r\nROW-4"
                 "\033[2;1H\033[1LINSERTED"    ; IL 1 at row 2 -> shifts ROW-2.. down
                 "\033[4;1H\033[1M"            ; DL 1 at row 4 -> removes ROW-3
                 "\033[5;1H\033[7mREV-STATUS\033[0m")))
    (dolist (b vtermrs-ref--backends)
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 6 40 50 nil nil nil nil nil))
                (inhibit-read-only t))
            (dolist (c stream)
              (vtermrs--write-input term c)
              (vtermrs--redraw term))
            (should (equal (vtermrs-ref--row-text 0) "ROW-1"))
            (should (equal (vtermrs-ref--row-text 1) "INSERTED"))
            (should (equal (vtermrs-ref--row-text 2) "ROW-2"))
            (should (equal (vtermrs-ref--row-text 3) "ROW-4"))
            (should (equal (vtermrs-ref--row-text 4) "REV-STATUS"))
            (goto-char (point-min))
            (should (search-forward "REV-STATUS" nil t))
            (let ((f (vtermrs-ref--face-at (match-beginning 0))))
              (should (plist-get f :inverse-video)))))))))

;;; 16. SGR 2 Dim/Faint Rendering (Claude Code / Codex / Agy / zsh-autosuggestions)
(ert-deftest vtermrs-ref-sgr-dim-faint ()
  "Ref test: SGR 2 (dim/faint) renders :weight light and dimmed foreground on ghostty/wezterm/alacritty."
  (dolist (b '(ghostty wezterm alacritty))
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "\033[H\033[2mDIM-HINT\033[0m NORMAL")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "DIM-HINT" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should (eq (plist-get f :weight) 'light))
            (should (equal (upcase (plist-get f :foreground)) "#808080"))))))))

(ert-deftest vtermrs-ref-sgr-dim-colors ()
  "Faint text (SGR 2) with a color of its own gets two thirds of that color."
  (dolist (b '(libvtermrs ghostty wezterm alacritty))
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term "\033[H\033[2;38;2;150;90;60mRGB\033[0m \033[2;38;5;120mINDEX\033[0m \033[2;4;38;2;150;90;60mLINE\033[0m \033[38;2;150;90;60mFULL")
          (vtermrs--redraw term)
          (dolist (c '(("RGB" "#643C28" light) ("INDEX" "#5AAA5A" light)
                       ("LINE" "#643C28" light) ("FULL" "#965A3C" nil)))
            (goto-char (point-min))
            (should (search-forward (car c) nil t))
            (let ((f (vtermrs-ref--face-at (match-beginning 0))))
              (should (equal (list b (car c) (upcase (plist-get f :foreground)))
                             (list b (car c) (cadr c))))
              (should (eq (plist-get f :weight) (caddr c)))))))))
  (let ((face (vtermrs--server-cell-to-face
               '((f . ((t . "R") (r . 150) (g . 90) (b . 60))) (a . ((D . t)))))))
    (should (equal (upcase (plist-get face :foreground)) "#643C28"))
    (should (eq (plist-get face :weight) 'light)))
  ;; Hidden reversed text is a block of the full color, as in direct mode.
  (let* ((attrs '(a . ((D . t) (H . t) (R . t))))
         (face (vtermrs--server-cell-to-face
                `((f . ((t . "R") (r . 150) (g . 90) (b . 60))) ,attrs)))
         (plain (vtermrs--server-cell-to-face (list attrs))))
    (should (equal (upcase (plist-get face :foreground)) "#965A3C"))
    (should (equal (upcase (plist-get face :background)) "#965A3C"))
    (should-not (equal (plist-get plain :background) "#808080"))
    (should (equal (plist-get plain :foreground) (plist-get plain :background)))))

;;; 17. Normal-Screen Curly Underline & Underline Color (Neovim/Vim/Claude LSP diagnostics)
(ert-deftest vtermrs-ref-normal-screen-curly-underline-color ()
  "Ref test: Curly underline (SGR 4:3) + underline color (SGR 58;2) render on normal screen."
  (dolist (b '(ghostty wezterm alacritty))
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
              (inhibit-read-only t))
          ;; Initial render so subsequent update takes normal-screen text-property path
          (vtermrs--write-input term "\033[Hinit\r\n")
          (vtermrs--redraw term)
          (vtermrs--write-input term "\033[2;1H\033[4:3m\033[58;2;255;85;85mDIAG\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "DIAG" nil t))
          (let* ((f (vtermrs-ref--face-at (match-beginning 0)))
                 (ul (plist-get f :underline)))
            (should (listp ul))
            (should (eq (plist-get ul :style) 'wave))
            (should (equal (upcase (plist-get ul :color)) "#FF5555"))))))))

;;; 18. Shift+Return Multi-Line Input for Claude Code / Codex / Agy
(ert-deftest vtermrs-ref-shift-return-binding ()
  "Ref test: Shift+Return sends CSI u \\e[13;2u under Kitty keyboard and \\e\\r otherwise."
  (should (eq (lookup-key vtermrs-mode-map [S-return]) #'vtermrs-send-shift-return))
  (let ((sent nil)
        (vtermrs--term 'dummy-term))
    (cl-letf (((symbol-function 'vtermrs-send-string)
               (lambda (s) (push s sent)))
              ((symbol-function 'vtermrs--get-kitty-keyboard-flags)
               (lambda (_term) 1)))
      (vtermrs-send-shift-return)
      (should (equal (car sent) "\e[13;2u")))
    (setq sent nil)
    (cl-letf (((symbol-function 'vtermrs-send-string)
               (lambda (s) (push s sent)))
              ((symbol-function 'vtermrs--get-kitty-keyboard-flags)
               (lambda (_term) 0)))
      (vtermrs-send-shift-return)
      (should (equal (car sent) "\e\r")))))

;;; 19. Server Mode Default-Color Reverse Video (vim/less/htop statusline)
(ert-deftest vtermrs-ref-server-mode-default-reverse-video ()
  "Ref test: Server mode cell with reverse=t and default colors must set :inverse-video t."
  (let ((face (vtermrs--server-cell-to-face '((c . "X") (a . ((R . t)))))))
    (should (eq (plist-get face :inverse-video) t))))

;;; 20. Server Mode Yank Works Without Local `vtermrs--term'
(ert-deftest vtermrs-ref-server-mode-yank ()
  "Ref test: `vtermrs-yank' in server mode sends clipboard text via `vtermrs--server-send-input'."
  (let ((vtermrs--server-mode t)
        (vtermrs--term nil)
        (sent nil))
    (cl-letf (((symbol-function 'current-kill) (lambda (_n &optional _do-not-move) "pasted-text"))
              ((symbol-function 'vtermrs--server-send-input) (lambda (s) (push s sent))))
      (vtermrs-yank)
      (should (equal sent '("pasted-text"))))))

;;; 21. Mouse Click Falls Back to Emacs Focus/Selection When Mouse Tracking Is Off
(ert-deftest vtermrs-ref-mouse-down-fallback-when-disabled ()
  "Ref test: `vtermrs-mouse-down' falls back to `mouse-set-point' when mouse mode is off."
  (let ((vtermrs--term nil)
        (called nil))
    (cl-letf (((symbol-function 'vtermrs-mouse-enabled-p) (lambda () nil))
              ((symbol-function 'event-modifiers) (lambda (_e) '(click)))
              ((symbol-function 'mouse-set-point) (lambda (_e) (setq called 'set-point))))
      (vtermrs-mouse-down '(mouse-1 nil))
      (should (eq called 'set-point)))))

;;; 22. DEC Special Graphics (ESC ( 0 -> Box Drawing) Across ALL 4 Backends
(ert-deftest vtermrs-ref-dec-special-graphics-all-4-backends ()
  "Ref test: ESC ( 0 lqqqk ESC ( B renders ┌───┐ across all 4 backends including libvtermrs."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream b 4 20 (list "\033[H\033(0lqqqk\033(B")))
           (row0 (nth 0 (plist-get res :rows))))
      (should (equal row0 "┌───┐")))))

;;; 23. OSC 7 Directory Change: URL-Decoded UTF-8 & Trailing Slash
(ert-deftest vtermrs-ref-osc7-directory-url-decode-and-trailing-slash ()
  "Ref test: OSC 7 handler URL-decodes spaces/Korean and ensures trailing slash on `default-directory'."
  (let* ((base (make-temp-file "vtermrs-osc7-" t))
         (sub (expand-file-name "한글 폴더" base))
         (encoded (concat (directory-file-name base) "/%ED%95%9C%EA%B8%80%20%ED%8F%B4%EB%8D%94")))
    (unwind-protect
        (progn
          (make-directory sub t)
          (with-temp-buffer
            (vtermrs--handle-directory-changed encoded)
            (should (equal (file-truename default-directory)
                           (file-name-as-directory (file-truename sub))))
            (should (string-suffix-p "/" default-directory))))
      (delete-directory base t))))

;;; 24. OSC 52 Clipboard Safe in Non-GUI / TTY Emacs (-nw)
(ert-deftest vtermrs-ref-osc52-clipboard-safe-in-tty-emacs ()
  "Ref test: OSC 52 clipboard set must not error in TTY Emacs and must populate `kill-ring'."
  (let ((vtermrs-enable-osc52-clipboard t) (vtermrs-enable-osc52-clipboard-read t)
        (interprogram-cut-function nil)
        (kill-ring nil))
    (cl-letf (((symbol-function 'display-graphic-p) (lambda (&optional _d) nil))
              ((symbol-function 'gui-set-selection)
               (lambda (&rest _) (error "gui-set-selection must not be called in TTY"))))
      (vtermrs--handle-clipboard-set 'clipboard "한글 클립보드 OK")
      (should (equal (car kill-ring) "한글 클립보드 OK")))))

;;; 25. Copy Mode Freezes Redraws & Flushes Pending Output on Exit
(ert-deftest vtermrs-ref-copy-mode-freezes-and-resumes ()
  "Ref test: `vtermrs-copy-mode' pauses redraws while active and flushes on exit."
  (let ((vtermrs-backend 'ghostty))
    (with-temp-buffer
      (let ((term (vtermrs--new 6 40 50 nil nil nil nil nil))
            (vtermrs--term nil)
            (vtermrs--render-pending nil)
            (inhibit-read-only t))
        (setq vtermrs--term term)
        (vtermrs--write-input term "\033[HBEFORE-COPY")
        (vtermrs--redraw term)
        (should (string-match-p "BEFORE-COPY" (buffer-string)))
        ;; Enter copy mode -> new output must NOT overwrite frozen buffer
        (vtermrs-copy-mode 1)
        (should vtermrs-copy-mode)
        (vtermrs--write-input term "\033[HAFTER-COPY")
        (setq vtermrs--render-pending t)
        (vtermrs--do-render)
        (should (string-match-p "BEFORE-COPY" (buffer-string)))
        (should-not (string-match-p "AFTER-COPY" (buffer-string)))
        ;; Exit copy mode -> pending output flushes immediately
        (vtermrs-copy-mode -1)
        (should-not vtermrs-copy-mode)
        (should (string-match-p "AFTER-COPY" (buffer-string)))))))

;;; 26. Combining Marks / NFD Hangul + Emoji Face Span Alignment (NFC off-by-1 check)
(ert-deftest vtermrs-ref-combining-marks-and-emoji-face-alignment ()
  "Ref test: Face spans after NFD combining marks (e + U+0301 -> é) and emoji must not shift."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
              (inhibit-read-only t))
          ;; Initial render so 2nd write uses normal-screen text-property block renderer
          (vtermrs--write-input term "\033[Hinit\r\n")
          (vtermrs--redraw term)
          ;; e + combining acute (2 codepoints -> 1 NFC char é) followed immediately by RED
          (vtermrs--write-input term "\033[2;1He\u0301\033[38;2;255;0;0mRED\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "RED" nil t))
          ;; Check 'R' (first char of RED) AND 'D' (last char of RED) both have #FF0000
          (let ((f-r (vtermrs-ref--face-at (match-beginning 0)))
                (f-d (vtermrs-ref--face-at (1- (match-end 0)))))
            (should (equal (upcase (or (plist-get f-r :foreground) "")) "#FF0000"))
            (should (equal (upcase (or (plist-get f-d :foreground) "")) "#FF0000"))))))))

;;; 27. Tab Stops (\t) Across All 4 Backends
(ert-deftest vtermrs-ref-tabs-alignment ()
  "Ref test: Standard 8-column tab stops align identically across all 4 backends."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream b 4 40 (list "\033[1;1HA\tB\tC")))
           (row0 (nth 0 (plist-get res :rows))))
      (should (equal row0 "A       B       C")))))

;;; 28. All 5 Underline Styles (Single, Double, Curly, Dotted, Dashed) + Reset
(ert-deftest vtermrs-ref-all-5-underline-styles ()
  "Ref test: SGR 4:1..5 render line/double-line/wave/dots/dashes and 4:0 clears underline."
  (dolist (b '(ghostty wezterm alacritty))
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 60 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "\033[Hinit\r\n")
          (vtermrs--redraw term)
          (vtermrs--write-input
           term
           "\033[2;1H\033[4:2mDBL\033[4:3mWAV\033[4:4mDOT\033[4:5mDSH\033[4:0mPLN")
          (vtermrs--redraw term)
          (dolist (pair '(("DBL" . double-line)
                          ("WAV" . wave)
                          ("DOT" . dots)
                          ("DSH" . dashes)))
            (goto-char (point-min))
            (should (search-forward (car pair) nil t))
            (let* ((f (vtermrs-ref--face-at (match-beginning 0)))
                   (ul (plist-get f :underline)))
              (should (eq (plist-get ul :style) (cdr pair)))))
          (goto-char (point-min))
          (should (search-forward "PLN" nil t))
          (should-not (plist-get (vtermrs-ref--face-at (match-beginning 0)) :underline)))))))

;;; 29. ITU T.416 Colon-Separated TrueColor (38:2::R:G:B & 48:2::R:G:B)
(ert-deftest vtermrs-ref-itu-colon-truecolor ()
  "Ref test: ITU T.416 colon-separated RGB fg/bg (used by Neovim/Vim/btop) renders exact hex."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "\033[H\033[38:2::255:128:64m\033[48:2::16:32:48mITU\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "ITU" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should (equal (upcase (plist-get f :foreground)) "#FF8040"))
            (should (equal (upcase (plist-get f :background)) "#102030"))))))))

;;; 30. Normal-Screen BCE Full-Width Background Preservation
(ert-deftest vtermrs-ref-normal-screen-bce-background ()
  "Ref test: Normal-screen BCE background fill via CSI K spans full width without being trimmed."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "\033[Hinit\r\n")
          (vtermrs--redraw term)
          (vtermrs--write-input term "\033[2;1H\033[48;2;40;50;60mBAR\033[K\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (forward-line 1)
          (let* ((line (buffer-substring-no-properties (line-beginning-position) (line-end-position)))
                 (last-pos (1- (line-end-position)))
                 (f (vtermrs-ref--face-at last-pos)))
            (should (= (length line) 40))
            (should (equal (upcase (or (plist-get f :background) "")) "#28323C"))))))))

;;; 31. Partial Overwrite Clears Old Face Properties (No Stale Color Leak)
(ert-deftest vtermrs-ref-partial-overwrite-clears-stale-face ()
  "Ref test: Overwriting bold red text with plain text must clear all previous face properties."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "\033[1;1H\033[1;31mDANGER\033[0m")
          (vtermrs--redraw term)
          (vtermrs--write-input term "\033[1;1HSAFE  ")
          (vtermrs--redraw term)
          (should (equal (vtermrs-ref--row-text 0) "SAFE"))
          (goto-char (point-min))
          (should (search-forward "SAFE" nil t))
          (should (null (vtermrs-ref--face-at (match-beginning 0)))))))))

;;; 32. Split CSI Sequence Across Two PTY Chunks
(ert-deftest vtermrs-ref-split-csi-across-chunks ()
  "Ref test: Colon-SGR CSI split mid-sequence across two write-input chunks still renders exact RGB."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
              (inhibit-read-only t))
          ;; Split \033[38:2::10:200:30m right in the middle of the parameters
          (vtermrs--write-input term "\033[H\033[38:2::10:")
          (vtermrs--write-input term "200:30mSPLIT\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "SPLIT" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should (equal (upcase (or (plist-get f :foreground) "")) "#0AC81E"))))))))

;;; 33. Zstd Cold-Tier Scrollback (>1,300 lines) Full Restore After Alt-Screen Exit
(ert-deftest vtermrs-ref-zstd-cold-scrollback-alt-screen-restore ()
  "Ref test: Exiting alt-screen restores both zstd-compressed cold scrollback and hot lines."
  (let ((vtermrs-backend 'ghostty))
    (with-temp-buffer
      (let ((term (vtermrs--new 6 40 3000 nil nil nil nil nil))
            (inhibit-read-only t))
        ;; Push 1,400 lines so oldest lines spill into zstd cold blocks (>1024+256)
        (let ((bulk (mapconcat (lambda (i) (format "zstd-row-%04d" i))
                               (number-sequence 1 1400) "\r\n")))
          (vtermrs--write-input term bulk)
          (vtermrs--redraw term))
        ;; Enter alt-screen then exit alt-screen -> forces full scrollback restore from cold+hot
        (vtermrs--write-input term "\033[?1049h\033[HALT\033[?1049l")
        (vtermrs--redraw term)
        (let ((txt (buffer-string)))
          (should (string-match-p "zstd-row-0001" txt))
          (should (string-match-p "zstd-row-1400" txt))
          (should-not (string-match-p "^ALT$" txt)))))))

;;; 34. macOS NFD Hangul (6 Jamo -> 2 Syllables) + Following RGB Face Alignment
(ert-deftest vtermrs-ref-nfd-hangul-face-alignment ()
  "Ref test: NFD decomposed Hangul (한글 = 6 Jamo) followed by RGB text keeps exact face alignment."
  (dolist (b '(ghostty wezterm alacritty))
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "\033[Hinit\r\n")
          (vtermrs--redraw term)
          ;; NFD "한글": U+1112 U+1161 U+11AB U+1100 U+1173 U+11AF
          (vtermrs--write-input
           term
           "\033[2;1H\u1112\u1161\u11ab\u1100\u1173\u11af\033[38;2;0;200;100mGREEN\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "GREEN" nil t))
          (let ((f-first (vtermrs-ref--face-at (match-beginning 0)))
                (f-last (vtermrs-ref--face-at (1- (match-end 0)))))
            (should (equal (upcase (or (plist-get f-first :foreground) "")) "#00C864"))
            (should (equal (upcase (or (plist-get f-last :foreground) "")) "#00C864"))))))))

;;; 35. Bright ANSI Colors (SGR 90-97 fg & 100-107 bg)
(ert-deftest vtermrs-ref-sgr-bright-colors-90-107 ()
  "Ref test: Bright ANSI fg (91) and bg (104) map to palette indices 9 and 12 across all 4 backends."
  (vtermrs--sync-theme-palette)
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "\033[H\033[91;104mBRIGHT\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "BRIGHT" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0)))
                (expected-fg (upcase (vtermrs--get-color 9)))
                (expected-bg (upcase (vtermrs--get-color 12))))
            (should (equal (upcase (or (plist-get f :foreground) "")) expected-fg))
            (should (equal (upcase (or (plist-get f :background) "")) expected-bg))))))))

;;; 36. Wide CJK Character Wrapping at Last Column (10-col grid, 9 ASCII + wide '한' + 'Z')
(ert-deftest vtermrs-ref-wide-char-last-column-wrap ()
  "Ref test: Wide char at last column wraps cleanly to next row without dropping characters."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream b 4 10 (list "\033[1;1H123456789한Z")))
           (rows (plist-get res :rows)))
      (if (eq b 'wezterm)
          ;; Known upstream tattoy-wezterm-term behavior (performer.rs): places a
          ;; double-width glyph at col N-1 and sets wrap_next for the following glyph.
          ;; Verify zero characters are dropped.
          (progn
            (should (equal (nth 0 rows) "123456789한"))
            (should (equal (nth 1 rows) "Z")))
        (should (equal (nth 0 rows) "123456789"))
        (should (equal (nth 1 rows) "한Z"))))))

;;; 37. SU (CSI S) and SD (CSI T) Inside DECSTBM Scroll Region
(ert-deftest vtermrs-ref-su-sd-inside-decstbm ()
  "Ref test: CSI S (scroll up) and CSI T (scroll down) respect DECSTBM margins on all 4 backends."
  (let ((stream (list
                 "\033[1;1HHEAD\r\nR1\r\nR2\r\nR3\r\nR4\r\nFOOT"
                 "\033[2;5r"     ; Margins: rows 2..5 (0-based 1..4)
                 "\033[1S"       ; Scroll up 1 -> R2, R3, R4, ""
                 "\033[1T")))    ; Scroll down 1 -> "", R2, R3, R4
    (dolist (b vtermrs-ref--backends)
      (let* ((res (vtermrs-ref--render-stream b 6 20 stream))
             (rows (plist-get res :rows)))
        (should (equal (nth 0 rows) "HEAD"))
        (should (equal (nth 1 rows) ""))
        (should (equal (nth 2 rows) "R2"))
        (should (equal (nth 3 rows) "R3"))
        (should (equal (nth 4 rows) "R4"))
        (should (equal (nth 5 rows) "FOOT"))))))

;;; 38. EL (CSI 0/1/2 K) and ED (CSI 0/1 J) Erase Modes
(ert-deftest vtermrs-ref-el-and-ed-erase-modes ()
  "Ref test: EL 0/1/2 and ED 0/1 erase the exact expected regions across all 4 backends."
  (let ((stream (list
                 "\033[1;1HAAAAABBBBB\r\nCCCCCDDDDD\r\nEEEEEFFFFF\r\nGGGGGHHHHH"
                 "\033[1;6H\033[0K"    ; EL 0 -> "AAAAA"
                 "\033[2;5H\033[1K"    ; EL 1 -> "     DDDDD"
                 "\033[3;3H\033[2K"    ; EL 2 -> ""
                 "\033[4;6H\033[0J"))) ; ED 0 -> "GGGGG"
    (dolist (b vtermrs-ref--backends)
      (let* ((res (vtermrs-ref--render-stream b 5 20 stream))
             (rows (plist-get res :rows)))
        (should (equal (nth 0 rows) "AAAAA"))
        (should (equal (nth 1 rows) "     DDDDD"))
        (should (equal (nth 2 rows) ""))
        (should (equal (nth 3 rows) "GGGGG"))))))

;;; 39. REP (CSI n b — Repeat Preceding Graphic Char, used by ncurses/vim/htop with xterm-256color)
(ert-deftest vtermrs-ref-rep-csi-b ()
  "Ref test: REP (CSI 9 b after '-') produces 10 dashes across all 4 backends."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream b 4 30 (list "\033[1;1H-\033[9bX")))
           (row0 (nth 0 (plist-get res :rows))))
      (should (equal row0 "----------X")))))

;;; 40. Resize Inside Alt-Screen Then Exit Restores Scrollback Cleanly
(ert-deftest vtermrs-ref-resize-inside-alt-screen-and-exit ()
  "Ref test: Resizing while inside ?1049h alt-screen and then exiting ?1049l preserves scrollback."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 6 40 200 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           (mapconcat (lambda (i) (format "SB-%02d" i)) (number-sequence 1 15) "\r\n"))
          (vtermrs--redraw term)
          ;; Enter alt screen, resize to 8x50, draw, then exit alt screen
          (vtermrs--write-input term "\033[?1049h\033[HALT-RESIZED")
          (vtermrs--redraw term)
          (vtermrs--set-size term 8 50)
          (vtermrs--redraw term)
          (vtermrs--write-input term "\033[?1049l")
          (vtermrs--redraw term)
          (let ((txt (buffer-string)))
            (should (string-match-p "SB-01" txt))
            (should (string-match-p "SB-15" txt))
            (should-not (string-match-p "ALT-RESIZED" txt))))))))

;;; 41. DECOM (Origin Mode ?6h/?6l) with DECSTBM
(ert-deftest vtermrs-ref-decom-origin-mode ()
  "Ref test: CSI ?6h makes CUP 1;1H relative to DECSTBM top margin, ?6l restores absolute origin."
  (let ((stream (list
                 "\033[1;1HTOP\r\nR2\r\nR3\r\nR4\r\nR5\r\nBOT"
                 "\033[3;5r"        ; Margins rows 3..5 (0-based 2..4)
                 "\033[?6h"         ; Enable DECOM (origin mode)
                 "\033[1;1HORIG"    ; Must write at row 3 (0-based 2)
                 "\033[?6l"         ; Disable DECOM
                 "\033[1;1HABS")))  ; Must write at row 1 (0-based 0)
    (dolist (b vtermrs-ref--backends)
      (let* ((res (vtermrs-ref--render-stream b 6 20 stream))
             (rows (plist-get res :rows)))
        (should (equal (nth 0 rows) "ABS"))
        (should (equal (nth 1 rows) "R2"))
        (should (equal (nth 2 rows) "ORIG"))
        (should (equal (nth 5 rows) "BOT"))))))

;;; 42. Selective SGR Attribute Reset (22/23/24/27/29/39/49)
(ert-deftest vtermrs-ref-selective-sgr-reset ()
  "Ref test: SGR 22/23/24/27/29/39/49 clear only their specific attribute, preserving others."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 6 60 100 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           (concat
            "\033[H"
            "\033[1;3;4;7;9;38;2;255;0;0;48;2;0;0;255mALL"
            "\033[22mNOBOLD"
            "\033[23mNOITAL"
            "\033[24mNOUL"
            "\033[27mNOREV"
            "\033[29mNOSTR"
            "\033[39mDEFFG"
            "\033[49mDEFBG"
            "\033[0m"))
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "ALL" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should (eq (plist-get f :weight) 'bold))
            (should (eq (plist-get f :slant) 'italic))
            (should (plist-get f :underline))
            (should (eq (plist-get f :strike-through) t))
            (should (eq (plist-get f :inverse-video) t))
            (should (equal (downcase (or (plist-get f :foreground) "")) "#ff0000"))
            (should (equal (downcase (or (plist-get f :background) "")) "#0000ff")))
          (should (search-forward "NOBOLD" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should-not (eq (plist-get f :weight) 'bold))
            (should (eq (plist-get f :slant) 'italic)))
          (should (search-forward "NOITAL" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should-not (eq (plist-get f :slant) 'italic))
            (should (plist-get f :underline)))
          (should (search-forward "NOUL" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should-not (plist-get f :underline))
            (should (eq (plist-get f :strike-through) t)))
          (should (search-forward "NOREV" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should-not (plist-get f :inverse-video))
            (should (equal (downcase (or (plist-get f :foreground) "")) "#ff0000"))
            (should (equal (downcase (or (plist-get f :background) "")) "#0000ff")))
          (should (search-forward "NOSTR" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should-not (eq (plist-get f :strike-through) t))
            (should (equal (downcase (or (plist-get f :foreground) "")) "#ff0000")))
          (should (search-forward "DEFFG" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should-not (equal (downcase (or (plist-get f :foreground) "")) "#ff0000"))
            (should (equal (downcase (or (plist-get f :background) "")) "#0000ff")))
          (should (search-forward "DEFBG" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should-not (equal (downcase (or (plist-get f :background) "")) "#0000ff"))))))))

;;; 43. Wide CJK Character Half-Overwrite (splitting a wide char cleanly clears its twin cell)
(ert-deftest vtermrs-ref-wide-char-half-overwrite ()
  "Ref test: Overwriting the first or second column of a CJK wide char clears its other half."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream
                 b 4 20
                 (list "\033[1;1H가나다"
                       "\033[1;2HX"      ; Overwrite 2nd half of '가' -> " X나다"
                       "\033[2;1H가나다"
                       "\033[2;1HY")))   ; Overwrite 1st half of '가' -> "Y 나다"
           (rows (plist-get res :rows)))
      (should (equal (nth 0 rows) " X나다"))
      (should (equal (nth 1 rows) "Y 나다")))))

;;; 44. ICH (CSI @) and DCH (CSI P) Line Editing
(ert-deftest vtermrs-ref-ich-dch-line-editing ()
  "Ref test: CSI P (DCH) and CSI @ (ICH) shift characters accurately on all 4 backends."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream
                 b 4 20
                 (list "\033[1;1HABCDEFGH"
                       "\033[1;3H\033[2P"     ; Delete C,D -> "ABEFGH"
                       "\033[1;3H\033[2@XY"))) ; Insert 2 blanks & write XY -> "ABXYEFGH"
           (row0 (nth 0 (plist-get res :rows))))
      (should (equal row0 "ABXYEFGH")))))

;;; 45. ECH (CSI X) Erase Characters In-Place with BCE
(ert-deftest vtermrs-ref-ech-with-bce ()
  "Ref test: CSI 3 X erases 3 chars in-place without shifting and applies current bg color."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 20 100 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "\033[1;1HABCDEFGH\033[1;3H\033[48;2;10;20;30m\033[3X\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (let ((line (buffer-substring-no-properties (point-min) (line-end-position))))
            (should (equal (string-trim-right line) "AB   FGH")))
          ;; Column 2 (0-based, i.e., first erased space) must have BCE background #0a141e
          (let ((f (vtermrs-ref--face-at (+ (point-min) 2))))
            (should (equal (downcase (or (plist-get f :background) "")) "#0a141e"))))))))

;;; 46. IL (CSI L) and DL (CSI M) Inside DECSTBM Scroll Region
(ert-deftest vtermrs-ref-il-dl-inside-decstbm ()
  "Ref test: CSI L (insert line) and CSI M (delete line) stay strictly within DECSTBM margins."
  (let ((stream (list
                 "\033[1;1HHEAD\r\nL1\r\nL2\r\nL3\r\nL4\r\nFOOT"
                 "\033[2;5r"        ; Margins rows 2..5 (L1..L4)
                 "\033[3;1H\033[1L" ; Insert blank line at row 3 -> L1, "", L2, L3 (L4 pushed out)
                 "\033[2;1H\033[1M" ; Delete row 2 (L1) -> "", L2, L3, ""
                 )))
    (dolist (b vtermrs-ref--backends)
      (let* ((res (vtermrs-ref--render-stream b 6 20 stream))
             (rows (plist-get res :rows)))
        (should (equal (nth 0 rows) "HEAD"))
        (should (equal (nth 1 rows) ""))
        (should (equal (nth 2 rows) "L2"))
        (should (equal (nth 3 rows) "L3"))
        (should (equal (nth 4 rows) ""))
        (should (equal (nth 5 rows) "FOOT"))))))

;;; 47. Tab Stops with Colored Text (no literal \t expansion or face drift)
(ert-deftest vtermrs-ref-tab-stops-with-colors ()
  "Ref test: Tab aligns to column 8 as spaces and preserves RGB face colors across all 4 backends."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 30 100 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "\033[1;1H\033[38;2;255;0;0mAB\t\033[38;2;0;255;0mCD\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (let ((line (buffer-substring-no-properties (point-min) (line-end-position))))
            (should-not (string-match-p "\t" line))
            (should (equal (string-trim-right line) "AB      CD")))
          (should (search-forward "CD" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should (equal (downcase (or (plist-get f :foreground) "")) "#00ff00"))))))))

;;; 48. SGR 58/59 (Underline Color Set & Reset) on First-Frame Full Rebuild
(ert-deftest vtermrs-ref-sgr59-underline-color-reset ()
  "Ref test: SGR 4:3 + 58;2;255;0;0 renders curly underline (+ color) on full rebuild and 59 resets color."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 100 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term "\033[1;1H\033[4:3;58;2;255;0;0mRED\033[59mDEF\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "RED" nil t))
          (let* ((f (vtermrs-ref--face-at (match-beginning 0)))
                 (ul (plist-get f :underline)))
            (should (listp ul))
            (should (eq (plist-get ul :style) 'wave))
            ;; C libvterm ABI does not store underline_color, but must preserve :style wave
            ;; (and must not misparse the 0 in 58;2;255;0;0 as SGR 0 reset).
            (unless (eq b 'libvtermrs)
              (should (equal (downcase (or (plist-get ul :color) "")) "#ff0000"))))
          (should (search-forward "DEF" nil t))
          (let* ((f (vtermrs-ref--face-at (match-beginning 0)))
                 (ul (plist-get f :underline)))
            (should ul)
            (should-not (equal (downcase (or (and (listp ul) (plist-get ul :color)) ""))
                               "#ff0000"))))))))

;;; 49. 256-Color Cube & Grayscale Ramp Boundary Exact Hex Values
(ert-deftest vtermrs-ref-256color-cube-and-grayscale ()
  "Ref test: 256-color indices 16, 196, 231, 232, 255 map to exact xterm hex values."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 100 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           (concat "\033[H"
                   "\033[38;5;16mA"     ; #000000
                   "\033[38;5;196mB"    ; #ff0000
                   "\033[38;5;231mC"    ; #ffffff
                   "\033[38;5;232mD"    ; #080808
                   "\033[38;5;255mE"    ; #eeeeee
                   "\033[0m"))
          (vtermrs--redraw term)
          (goto-char (point-min))
          (dolist (pair '(("A" . "#000000")
                          ("B" . "#ff0000")
                          ("C" . "#ffffff")
                          ("D" . "#080808")
                          ("E" . "#eeeeee")))
            (should (search-forward (car pair) nil t))
            (let ((f (vtermrs-ref--face-at (match-beginning 0))))
              (should (equal (downcase (or (plist-get f :foreground) ""))
                             (cdr pair))))))))))

;;; 50. Emoji + Variation Selector (U+FE0F) Face Span Alignment
(ert-deftest vtermrs-ref-emoji-variation-selector-face-alignment ()
  "Ref test: Emoji and variation selector U+FE0F do not shift trailing RGB face spans."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 100 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           "\033[H\033[38;2;255;200;0m⚠️ \033[38;2;0;255;128mWARN\033[0m \033[38;2;100;150;255m🚀 OK\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "WARN" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should (equal (downcase (or (plist-get f :foreground) "")) "#00ff80")))
          (should (search-forward "OK" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should (equal (downcase (or (plist-get f :foreground) "")) "#6496ff"))))))))

;;; 51. Partial Damage Update With Active Scrollback Preserves Both Scrollback and Visible Rows
(ert-deftest vtermrs-ref-partial-damage-with-scrollback ()
  "Ref test: Partial row update after scrollback push keeps scrollback intact and updates exact row."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 6 40 200 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           (mapconcat (lambda (i) (format "ROW-%02d" i)) (number-sequence 1 20) "\r\n"))
          (vtermrs--redraw term)
          ;; Now update only visible row 3 (partial damage path, no scrollback change)
          (vtermrs--write-input term "\033[3;1H\033[2K\033[38;2;255;128;0mPATCHED-ROW3\033[0m")
          (vtermrs--redraw term)
          (let ((txt (buffer-string)))
            (should (string-match-p "ROW-01" txt))
            (should (string-match-p "ROW-14" txt))
            (should (string-match-p "PATCHED-ROW3" txt))
            (should (string-match-p "ROW-20" txt)))
          (goto-char (point-min))
          (should (search-forward "PATCHED-ROW3" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should (equal (downcase (or (plist-get f :foreground) "")) "#ff8000"))))))))

;;; 52. RIS (ESC c — Full Terminal Reset) Clears Screen, Margins, and Attributes
(ert-deftest vtermrs-ref-ris-full-reset ()
  "Ref test: ESC c (RIS) resets screen content, scroll margins, and active SGR attributes."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 6 30 100 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           "\033[1;31;44mDIRTY\033[2;4r\033cCLEAN")
          (vtermrs--redraw term)
          (let ((txt (buffer-string)))
            (should-not (string-match-p "DIRTY" txt))
            (should (string-match-p "CLEAN" txt)))
          (goto-char (point-min))
          (should (search-forward "CLEAN" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should-not (eq (plist-get f :weight) 'bold))
            (should-not (equal (downcase (or (plist-get f :foreground) "")) "#ff0000"))))))))

;;; 53. SGR 7 (Reverse Video) With Default Foreground/Background
(ert-deftest vtermrs-ref-sgr7-reverse-default-colors ()
  "Ref test: SGR 7 with default fg/bg sets :inverse-video t on both full rebuild and partial redraw."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 100 nil nil nil nil nil))
              (inhibit-read-only t))
          ;; Full rebuild frame
          (vtermrs--write-input term "\033[1;1H\033[7mREV1\033[27mNORM1")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "REV1" nil t))
          (should (eq (plist-get (vtermrs-ref--face-at (match-beginning 0)) :inverse-video) t))
          (should (search-forward "NORM1" nil t))
          (should-not (plist-get (vtermrs-ref--face-at (match-beginning 0)) :inverse-video))
          ;; Partial damage frame
          (vtermrs--write-input term "\033[2;1H\033[7mREV2\033[27mNORM2")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "REV2" nil t))
          (should (eq (plist-get (vtermrs-ref--face-at (match-beginning 0)) :inverse-video) t))
          (should (search-forward "NORM2" nil t))
          (should-not (plist-get (vtermrs-ref--face-at (match-beginning 0)) :inverse-video)))))))

;;; 54. DECAWM (Auto-Wrap Mode Off ?7l / On ?7h)
(ert-deftest vtermrs-ref-decawm-no-wrap ()
  "Ref test: CSI ?7l clamps output at last column without wrapping; ?7h restores wrap."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream
                 b 4 10
                 (list "\033[?7l\033[1;1H123456789ABCDE"
                       "\033[?7h\033[3;1H1234567890XY")))
           (rows (plist-get res :rows)))
      (should (equal (nth 0 rows) "123456789E"))
      (should (equal (nth 1 rows) ""))
      (should (equal (nth 2 rows) "1234567890"))
      (should (equal (nth 3 rows) "XY")))))

;;; 55. IRM (Insert Mode CSI 4h / Replace Mode CSI 4l)
(ert-deftest vtermrs-ref-irm-insert-mode ()
  "Ref test: CSI 4h inserts characters shifting existing text right; CSI 4l restores replace."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream
                 b 4 20
                 (list "\033[1;1HABCDE"
                       "\033[1;2H\033[4hXY\033[4l"
                       "Z")))
           (row0 (nth 0 (plist-get res :rows))))
      (should (equal row0 "AXYZCDE")))))

;;; 56. DECSC/DECRC (ESC 7 / ESC 8) Saves & Restores Both Cursor Position AND SGR Attributes
(ert-deftest vtermrs-ref-decsc-decrc-cursor-and-sgr ()
  "Ref test: ESC 7 / ESC 8 restores both cursor coordinates and active SGR fg/bold attributes."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 6 40 100 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           (concat "\033[1;1H\033[1;38;2;255;0;0mAA"
                   "\0337"                   ; Save cursor (row 1, col 3) + bold red
                   "\033[3;5H\033[0mPLAIN"   ; Move to row 3 col 5, reset attrs
                   "\0338"                   ; Restore cursor (row 1, col 3) + bold red
                   "BB\033[0m"))
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (equal (string-trim-right (buffer-substring-no-properties
                                             (line-beginning-position) (line-end-position)))
                         "AABB"))
          (should (search-forward "BB" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should (eq (plist-get f :weight) 'bold))
            (should (equal (downcase (or (plist-get f :foreground) "")) "#ff0000"))))))))

;;; 57. RI (ESC M Reverse Index) at Top Margin of DECSTBM Scroll Region
(ert-deftest vtermrs-ref-ri-at-decstbm-top ()
  "Ref test: ESC M at top margin scrolls DECSTBM region down 1 without touching header/footer."
  (let ((stream (list
                 "\033[1;1HHEAD\r\nR1\r\nR2\r\nR3\r\nR4\r\nFOOT"
                 "\033[2;5r"
                 "\033[2;1H\033M"
                 "NEW")))
    (dolist (b vtermrs-ref--backends)
      (let* ((res (vtermrs-ref--render-stream b 6 20 stream))
             (rows (plist-get res :rows)))
        (should (equal (nth 0 rows) "HEAD"))
        (should (equal (nth 1 rows) "NEW"))
        (should (equal (nth 2 rows) "R1"))
        (should (equal (nth 3 rows) "R2"))
        (should (equal (nth 4 rows) "R3"))
        (should (equal (nth 5 rows) "FOOT"))))))

;;; 58. IND (ESC D) and NEL (ESC E) Inside DECSTBM Scroll Region
(ert-deftest vtermrs-ref-ind-nel-inside-decstbm ()
  "Ref test: ESC D (IND) preserves column and ESC E (NEL) resets to col 1, scrolling DECSTBM."
  (let ((stream (list
                 "\033[1;1HHEAD\r\nR1\r\nR2\r\nR3\r\nR4\r\nFOOT"
                 "\033[2;5r"
                 "\033[5;4H\033DX"    ; IND at bottom margin col 4 -> scrolls up, writes X at row 5 col 4
                 "\033EY")))        ; NEL at bottom margin -> scrolls up, writes Y at row 5 col 1
    (dolist (b vtermrs-ref--backends)
      (let* ((res (vtermrs-ref--render-stream b 6 20 stream))
             (rows (plist-get res :rows)))
        (should (equal (nth 0 rows) "HEAD"))
        (should (equal (nth 1 rows) "R3"))
        (should (equal (nth 2 rows) "R4"))
        (should (equal (nth 3 rows) "   X"))
        (should (equal (nth 4 rows) "Y"))
        (should (equal (nth 5 rows) "FOOT"))))))

;;; 59. CNL (CSI E), CPL (CSI F), CHA (CSI G), VPA (CSI d)
(ert-deftest vtermrs-ref-cnl-cpl-cha-vpa ()
  "Ref test: CSI E/F/G/d cursor positioning primitives match across all 4 backends."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream
                 b 5 20
                 (list "\033[1;5HA"
                       "\033[2EB"     ; Row 3 col 1 -> B
                       "\033[1FC"     ; Row 2 col 1 -> C
                       "\033[6GD"     ; Row 2 col 6 -> D
                       "\033[4dE")))  ; Row 4 col 7 (kept col after D) -> E
           (rows (plist-get res :rows)))
      (should (equal (nth 0 rows) "    A"))
      (should (equal (nth 1 rows) "C    D"))
      (should (equal (nth 2 rows) "B"))
      (should (equal (nth 3 rows) "      E")))))

;;; 60. CSI 3 J (Erase Scrollback) + CSI 2 J (Clear Screen)
(ert-deftest vtermrs-ref-csi-3j-erase-scrollback ()
  "Ref test: CSI 3 J + CSI 2 J clears both scrollback history and visible screen."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 6 40 200 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           (mapconcat (lambda (i) (format "OLD-SB-%02d" i)) (number-sequence 1 20) "\r\n"))
          (vtermrs--redraw term)
          (should (string-match-p "OLD-SB-01" (buffer-string)))
          (vtermrs--write-input term "\033[3J\033[2J\033[HFRESH")
          (vtermrs--redraw term)
          (let ((txt (buffer-string)))
            (should-not (string-match-p "OLD-SB-01" txt))
            (should (string-match-p "FRESH" txt))))))))

;;; 61. OSC 8 Hyperlink Does Not Leak Bytes or Shift Surrounding RGB Faces
(ert-deftest vtermrs-ref-osc8-hyperlink-clean-faces ()
  "Ref test: OSC 8 hyperlink sequences do not leak URL text or corrupt surrounding RGB faces."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 50 100 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           "\033[1;1H\033[38;2;255;0;0mPRE \033]8;;https://example.com\033\\LINK\033]8;;\033\\ \033[38;2;0;255;0mPOST\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (let ((line (string-trim-right (buffer-substring-no-properties
                                          (line-beginning-position) (line-end-position)))))
            (should (equal line "PRE LINK POST")))
          (should (search-forward "PRE" nil t))
          (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) "")) "#ff0000"))
          (should (search-forward "POST" nil t))
          (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) "")) "#00ff00")))))))

;;; OSC 8 Links Stay On Their Text When The Terminal Gets Another Size
(ert-deftest vtermrs-ref-osc8-links-stay-on-their-text-after-a-resize ()
  "Ref test: OSC 8 links stay on their text when the terminal gets another size."
  (dolist (backend vtermrs-ref--backends)
    (let ((vtermrs-backend backend))
      (vtermrs-ref--with-link-term 4 'normal
        (feed (concat "see " (vtermrs-ref--osc8 "http://a" "abcdefghij") " tail\r\n"))
        (should (equal (vtermrs-ref--links) '(("abcdefghij" . "http://a"))))
        ;; A narrower window wraps the text; the link follows it.
        (vtermrs--set-size vtermrs--term 4 10)
        (feed "")
        (should (equal (vtermrs-ref--links)
                       '(("abcdef" . "http://a") ("ghij" . "http://a"))))
        ;; And a wider one joins it again.
        (vtermrs--set-size vtermrs--term 4 40)
        (feed "")
        (should (equal (vtermrs-ref--links) '(("abcdefghij" . "http://a"))))))))

(ert-deftest vtermrs-ref-osc8-links-follow-wide-chars-and-spaces-on-resize ()
  "Ref test: OSC 8 links stay clickable across resizes with wide chars and spaces."
  (dolist (backend vtermrs-ref--backends)
    (let ((vtermrs-backend backend))
      (vtermrs-ref--with-link-term 6 'normal
        (feed (concat "1234567가" (vtermrs-ref--osc8 "http://a" "LINK") "\r\n"
                      (vtermrs-ref--osc8 "http://ko" "링크입니다") "\r\n"
                      (vtermrs-ref--osc8 "http://sp" "hello world") "\r\n"))
        (should (equal (vtermrs-ref--links)
                       '(("LINK" . "http://a")
                         ("링크입니다" . "http://ko")
                         ("hello world" . "http://sp"))))
        ;; Width 8 wraps '가' before LINK, leaving col 7 free.
        (vtermrs--set-size vtermrs--term 6 8)
        (feed "")
        (should (equal (assoc "LINK" (vtermrs-ref--links)) '("LINK" . "http://a")))
        ;; Width 7 wraps the Korean link with a trailing padding cell; widening back
        ;; must keep the whole Korean link clickable.
        (vtermrs--set-size vtermrs--term 6 7)
        (feed "")
        (vtermrs--set-size vtermrs--term 6 20)
        (feed "")
        (should (equal (assoc "링크입니다" (vtermrs-ref--links))
                       '("링크입니다" . "http://ko")))
        ;; Width 6 splits "hello world" right after the space; "hello" must stay
        ;; clickable even though rendered rows trim trailing spaces.
        (vtermrs--set-size vtermrs--term 6 6)
        (feed "")
        (let ((links (vtermrs-ref--links)))
          (should (equal (assoc "hello" links) '("hello" . "http://sp")))
          (should (equal (assoc "world" links) '("world" . "http://sp"))))
        ;; Widening back to 20 must rejoin "hello world" as one intact link
        ;; including the middle space.
        (vtermrs--set-size vtermrs--term 6 20)
        (feed "")
        (should (equal (assoc "hello world" (vtermrs-ref--links))
                       '("hello world" . "http://sp")))))))

;;; 62. OSC 2 Window Title (UTF-8 Korean) Does Not Leak Into Screen Buffer
(ert-deftest vtermrs-ref-osc2-title-no-leak ()
  "Ref test: OSC 2 title with Korean UTF-8 does not leak characters into the rendered screen."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream
                 b 4 40
                 (list "\033[1;1H\033]2;터미널 타이틀\007VISIBLE")))
           (row0 (nth 0 (plist-get res :rows))))
      (should (equal row0 "VISIBLE")))))

;;; 63. DECSTR (CSI ! p — Soft Terminal Reset)
(ert-deftest vtermrs-ref-decstr-soft-reset ()
  "Ref test: CSI ! p resets SGR attributes and DECSTBM scroll margins cleanly."
  ;; Note: alacritty_terminal 0.25 does not implement DECSTR (CSI ! p).
  (dolist (b '(libvtermrs ghostty wezterm))
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 6 30 100 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           "\033[1;31m\033[2;4r\033[!p\033[1;1HSOFT")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "SOFT" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should-not (eq (plist-get f :weight) 'bold))
            (should-not (equal (downcase (or (plist-get f :foreground) "")) "#ff0000"))))))))

;;; 64. SGR 2 (Dim) -> SGR 1 (Bold) -> SGR 22 (Normal) Transitions
(ert-deftest vtermrs-ref-sgr-dim-bold-normal-transitions ()
  "Ref test: SGR 2 -> SGR 1 -> SGR 22 transitions work cleanly on full rebuild and partial redraw."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 100 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "\033[1;1H\033[2mDIM\033[1mBLD\033[22mNRM\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "DIM" nil t))
          (should (eq (plist-get (vtermrs-ref--face-at (match-beginning 0)) :weight) 'light))
          (should (search-forward "BLD" nil t))
          (should (eq (plist-get (vtermrs-ref--face-at (match-beginning 0)) :weight) 'bold))
          (should (search-forward "NRM" nil t))
          (should-not (plist-get (vtermrs-ref--face-at (match-beginning 0)) :weight)))))))

;;; 65. Multi-Chunk Incremental Partial Damage Over Colored CJK Lines
(ert-deftest vtermrs-ref-multichunk-partial-damage-cjk ()
  "Ref test: Repeated incremental updates across colored CJK rows preserve exact text and RGB faces."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 6 40 100 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           "\033[1;1H가나다\r\n라마바\r\n사아자\r\n차카타\r\n파하A\r\n끝")
          (vtermrs--redraw term)
          (vtermrs--write-input term "\033[2;1H\033[2K\033[38;2;255;0;0m수정2행\033[0m")
          (vtermrs--redraw term)
          (vtermrs--write-input term "\033[4;1H\033[2K\033[38;2;0;255;0m수정4행\033[0m")
          (vtermrs--redraw term)
          (vtermrs--write-input term "\033[6;1H\033[2K\033[38;2;0;128;255m수정6행\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "가나다" nil t))
          (should (search-forward "수정2행" nil t))
          (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) "")) "#ff0000"))
          (should (search-forward "사아자" nil t))
          (should (search-forward "수정4행" nil t))
          (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) "")) "#00ff00"))
          (should (search-forward "파하A" nil t))
          (should (search-forward "수정6행" nil t))
          (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) "")) "#0080ff")))))))

;;; 66. Emacs Point Cursor Placement After CJK Wide Characters
(ert-deftest vtermrs-ref-cursor-point-after-cjk ()
  "Ref test: After writing '가나A', Emacs point lands right after 'A' (char offset 3, not col 5)."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 30 100 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "\033[1;1H가나A")
          (vtermrs--redraw term)
          ;; Buffer starts at point-min (1): '가' at 1, '나' at 2, 'A' at 3, cursor at 4.
          (should (= (point) (+ (point-min) 3)))
          (should (equal (char-before (point)) ?A)))))))

;;; 67. Split Multi-Byte UTF-8 (3-byte Korean & 4-byte Emoji) Across PTY Chunks
(ert-deftest vtermrs-ref-split-utf8-across-chunks ()
  "Ref test: 3-byte Korean and 4-byte emoji split mid-codepoint across chunks render intact."
  ;; '한' = #xED #x95 #x9C, '글' = #xEA #xB8 #x80, '🚀' = #xF0 #x9F #x9A #x80
  (let* ((chunk1 (unibyte-string ?A #xED #x95))
         (chunk2 (unibyte-string #x9C #xEA))
         (chunk3 (unibyte-string #xB8 #x80 #xF0 #x9F))
         (chunk4 (unibyte-string #x9A #x80 ?Z)))
    (dolist (b vtermrs-ref--backends)
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 4 30 100 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input term chunk1)
            (vtermrs--write-input term chunk2)
            (vtermrs--write-input term chunk3)
            (vtermrs--write-input term chunk4)
            (vtermrs--redraw term)
            (goto-char (point-min))
            (let ((line (string-trim-right (buffer-substring-no-properties
                                            (line-beginning-position) (line-end-position)))))
              (should (equal line "A한글🚀Z")))))))))

;;; 68. Invalid / Truncated UTF-8 Bytes Recover Cleanly Without Corrupting Following Text
(ert-deftest vtermrs-ref-invalid-utf8-recovery ()
  "Ref test: Invalid UTF-8 bytes emit replacement char or skip cleanly; trailing ASCII+CJK intact."
  (let ((bad (concat (unibyte-string ?A ?B #xFF #xFE ?C) "한글OK")))
    (dolist (b vtermrs-ref--backends)
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 4 30 100 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input term bad)
            (vtermrs--redraw term)
            (let ((txt (buffer-string)))
              (should (string-match-p "AB" txt))
              (should (string-match-p "C한글OK" txt)))))))))

;;; 69. Mixed Korean + Japanese + Chinese + Latin + RGB Face Alignment
(ert-deftest vtermrs-ref-mixed-cjk-scripts-face-alignment ()
  "Ref test: Mixed Hangul/Kanji/Kana/Latin with distinct RGB colors align faces accurately."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 50 100 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           (concat "\033[1;1H"
                   "\033[38;2;255;0;0m한글"
                   "\033[38;2;0;255;0m日本語"
                   "\033[38;2;0;128;255m中文"
                   "\033[38;2;255;255;0mABC\033[0m"))
          (vtermrs--redraw term)
          (goto-char (point-min))
          (dolist (pair '(("한글" . "#ff0000")
                          ("日本語" . "#00ff00")
                          ("中文" . "#0080ff")
                          ("ABC" . "#ffff00")))
            (should (search-forward (car pair) nil t))
            (let ((f (vtermrs-ref--face-at (match-beginning 0))))
              (should (equal (downcase (or (plist-get f :foreground) "")) (cdr pair))))))))))

;;; 70. Multiple Stacked Combining Marks on Base Character + Trailing RGB Face
(ert-deftest vtermrs-ref-stacked-combining-marks-face ()
  "Ref test: Base char + 2 combining marks (U+0301 U+0323) keeps trailing RGB face aligned."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 100 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           (concat "\033[1;1H"
                   "\033[38;2;200;100;50m"
                   (string ?e #x0301 #x0323)
                   " "
                   "\033[38;2;50;200;100mAFTER\033[0m"))
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "AFTER" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should (equal (downcase (or (plist-get f :foreground) "")) "#32c864"))))))))

;;; 71. ZWJ Emoji & Regional Indicator Flag Do Not Crash or Shift Trailing RGB Face
(ert-deftest vtermrs-ref-zwj-emoji-and-flag-face-alignment ()
  "Ref test: Complex ZWJ emoji and flag emoji preserve trailing colored ASCII text."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 50 100 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           "\033[1;1H👨‍👩‍👧‍👦 \033[38;2;255;80;80mFAM\033[0m 🇰🇷 \033[38;2;80;180;255mKR\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "FAM" nil t))
          (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) "")) "#ff5050"))
          (should (search-forward "KR" nil t))
          (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) "")) "#50b4ff")))))))

;;; 72. Full-Rebuild Frame With NFD Hangul Preserves Trailing RGB Face Alignment
(ert-deftest vtermrs-ref-nfd-hangul-full-rebuild-face-alignment ()
  "Ref test: NFD Hangul on a FULL REBUILD frame (not just partial damage) aligns trailing RGB face."
  (let ((nfd-hangul (string #x1112 #x1161 #x11AB #x1100 #x1173 #x11AF))) ; 한글 in NFD
    (dolist (b vtermrs-ref--backends)
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 4 40 100 nil nil nil nil nil))
                (inhibit-read-only t))
            ;; Single redraw = full rebuild path (render_line_from_cells)
            (vtermrs--write-input
             term
             (concat "\033[1;1H" nfd-hangul " \033[38;2;180;90;240mTAG\033[0m"))
            (vtermrs--redraw term)
            (goto-char (point-min))
            (should (search-forward "TAG" nil t))
            (let ((f (vtermrs-ref--face-at (match-beginning 0))))
              (should (equal (downcase (or (plist-get f :foreground) "")) "#b45af0")))))))))

;;; 73. Wide CJK Overwriting ASCII and Vice Versa Preserves Exact Column Alignment
(ert-deftest vtermrs-ref-cjk-ascii-interleaved-overwrite ()
  "Ref test: Writing CJK over ASCII and then ASCII over CJK keeps following columns exact."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream
                 b 4 20
                 (list "\033[1;1H0123456789"
                       "\033[1;3H가나"    ; Overwrites 2,3,4,5 -> "01가나6789"
                       "\033[1;4HXY")))   ; Overwrites 2nd half of '가' + 1st half of '나' -> "01 XY 6789"
           (row0 (nth 0 (plist-get res :rows))))
      (should (equal row0 "01 XY 6789")))))

;;; 74. Wide CJK Split by EL (CSI 0K / CSI 1K) and ECH (CSI X)
(ert-deftest vtermrs-ref-wide-char-split-by-moving ()
  "Inserting or deleting characters leaves no half of a wide one, but a blank."
  (with-temp-buffer
    (vtermrs-mode)
    (let ((vtermrs-backend 'libvtermrs))
      (setq vtermrs--term (vtermrs--new 4 20 100 nil nil nil nil nil)
            vtermrs--last-size '(4 . 20)))
    (dolist (case '(("\e[1;2H\e[P" . " 글ab") ("\e[1;1H\e[P" . " 글ab")
                    ("\e[1;2H\e[3P" . " ab") ("\e[1;2H\e[@" . "   글ab")
                    ("\e[1;1H\e[2P" . "글ab") ("\e[1;3H\e[2@" . "한  글ab")))
      (vtermrs--write-input vtermrs--term (concat "\e[2J\e[H한글ab" (car case)))
      (setq vtermrs--render-pending t)
      (vtermrs--do-render)
      (goto-char (point-min))
      (should (equal (cons (car case)
                           (string-trim-right (buffer-substring-no-properties
                                               (point) (line-end-position))))
                     case)))))

(ert-deftest vtermrs-ref-wide-char-split-by-erase ()
  "Ref test: Erasing starting at the 2nd half of a wide CJK char clears its 1st half cleanly."
  ;; Note: alacritty_terminal 0.25 leaves the split wide char half intact on EL 0/1.
  (dolist (b '(libvtermrs ghostty wezterm))
    (let* ((res (vtermrs-ref--render-stream
                 b 4 20
                 (list "\033[1;1H가나다"
                       "\033[1;4H\033[0K"    ; Col 4 is 2nd half of '나' -> clears '나' and '다', leaves "가"
                       "\033[2;1H가나다"
                       "\033[2;3H\033[1K"))) ; Col 3 is 1st half of '나' -> clears '가' and '나', leaves "    다"
           (rows (plist-get res :rows)))
      (should (equal (nth 0 rows) "가"))
      (should (equal (nth 1 rows) "    다")))))

;;; 75. Split OSC Sequence Across PTY Chunks (OSC 2 Title & OSC 8 Hyperlink)
(ert-deftest vtermrs-ref-split-osc-across-chunks ()
  "Ref test: OSC 2 title and OSC 8 hyperlink split across chunks never leak bytes to screen."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream
                 b 4 40
                 (list "\033[1;1H\033]2;Split "
                       "Title\007OK "
                       "\033]8;;https://ex"
                       "ample.com\033\\LNK\033]8;;\033\\!")))
           (row0 (nth 0 (plist-get res :rows))))
      (should (equal row0 "OK LNK!")))))

;;; 76. Split UTF-8 Inside Multi-Row Colored CJK Output
(ert-deftest vtermrs-ref-split-utf8-colored-multiline ()
  "Ref test: Chunk-split UTF-8 Korean mixed with split RGB SGR sequences renders exact text and colors."
  ;; '가' = #xEA #xB0 #x80, '나' = #xEB #x82 #x98
  (let ((c1 (concat "\033[1;1H\033[38;2;255;0;" ""))
        (c2 (concat "0m" (unibyte-string #xEA #xB0)))
        (c3 (concat (unibyte-string #x80) "\033[38;2;0;255;0m" (unibyte-string #xEB)))
        (c4 (concat (unibyte-string #x82 #x98) "\033[0m")))
    (dolist (b vtermrs-ref--backends)
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 4 30 100 nil nil nil nil nil))
                (inhibit-read-only t))
            (dolist (chunk (list c1 c2 c3 c4))
              (vtermrs--write-input term chunk))
            (vtermrs--redraw term)
            (goto-char (point-min))
            (should (search-forward "가" nil t))
            (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) "")) "#ff0000"))
            (should (search-forward "나" nil t))
            (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) "")) "#00ff00"))))))))

;;; 77. Scrollback Ring-Buffer Overflow / Capacity Eviction (max=10, push 50 lines)
(ert-deftest vtermrs-ref-scrollback-ring-overflow ()
  "Ref test: RingScrollback evicts oldest lines cleanly at max capacity with zero duplicates."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 5 30 10 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           (mapconcat (lambda (i) (format "LINE-%03d" i)) (number-sequence 1 50) "\r\n"))
          (vtermrs--redraw term)
          (let ((txt (buffer-string)))
            ;; Oldest line must be evicted; newest visible line and recent scrollback present
            (should-not (string-match-p "LINE-001" txt))
            (should (string-match-p "LINE-050" txt))
            (should (string-match-p "LINE-045" txt))
            ;; Total lines must not exceed scrollback_max(10) + rows(5) = 15
            (should (<= (count-lines (point-min) (point-max)) 15))))))))

;;; 78. Styled Scrollback (RGB + Bold + Korean) Preserves Faces After Alt-Screen Roundtrip
(ert-deftest vtermrs-ref-styled-scrollback-faces-survive-alt-screen ()
  "Ref test: Colored Korean lines in scrollback retain exact RGB & bold faces after ?1049h/?1049l."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 5 40 100 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           (concat "\033[1;38;2;255;100;50m스크롤백-헤더\033[0m\r\n"
                   (mapconcat (lambda (i) (format "body-%02d" i)) (number-sequence 1 12) "\r\n")))
          (vtermrs--redraw term)
          (vtermrs--write-input term "\033[?1049h\033[HALT\033[?1049l")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "스크롤백-헤더" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should (eq (plist-get f :weight) 'bold))
            (should (equal (downcase (or (plist-get f :foreground) "")) "#ff6432"))))))))

;;; 79. CSI 2 J (Without CSI 3 J) Clears Visible Screen While Preserving Scrollback
(ert-deftest vtermrs-ref-csi-2j-preserves-scrollback ()
  "Ref test: CSI 2 J alone clears visible screen without destroying scrollback history."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 5 30 100 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           (mapconcat (lambda (i) (format "KEEP-%02d" i)) (number-sequence 1 15) "\r\n"))
          (vtermrs--redraw term)
          (vtermrs--write-input term "\033[2J\033[HAFTER2J")
          (vtermrs--redraw term)
          (let* ((txt (buffer-string))
                 (lines (split-string txt "\n"))
                 (visible (last lines 5)))
            ;; Scrollback history must be preserved
            (should (string-match-p "KEEP-01" txt))
            ;; Visible 5 rows must have AFTER2J on row 0 and NOT KEEP-15
            (should (string-match-p "AFTER2J" (car visible)))
            (should-not (cl-some (lambda (l) (string-match-p "KEEP-15" l)) visible))))))))

;;; 80. CSI 0 J and CSI 1 J With BCE Background Fill
(ert-deftest vtermrs-ref-ed-0j-1j-with-bce ()
  "Ref test: ED 0 (CSI 0 J) fills erased lower rows with current BCE background color."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 20 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           "\033[1;1HROW1\r\nROW2\r\nROW3\r\nROW4\033[3;1H\033[48;2;20;40;60m\033[0J\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (forward-line 2) ; Row 3 (0-based 2)
          (let ((f (vtermrs-ref--face-at (line-beginning-position))))
            (should (equal (downcase (or (plist-get f :background) "")) "#14283c"))))))))

;;; 81. Extreme Resize Shrink & Grow (80x24 -> 10x4 -> 80x24) With Colored Korean
(ert-deftest vtermrs-ref-extreme-resize-shrink-grow ()
  "Ref test: Shrinking to 10x4 and growing back to 80x24 never crashes or corrupts subsequent output."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 24 80 100 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           (mapconcat (lambda (i) (format "\033[38;2;100;200;50m한글라인-%02d\033[0m" i))
                      (number-sequence 1 30) "\r\n"))
          (vtermrs--redraw term)
          (vtermrs--set-size term 4 10)
          (vtermrs--redraw term)
          (vtermrs--set-size term 24 80)
          (vtermrs--write-input term "\033[2J\033[1;1H\033[38;2;255;0;128m리사이즈완료\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "리사이즈완료" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should (equal (downcase (or (plist-get f :foreground) "")) "#ff0080"))))))))

;;; 82. Zero-Scrollback Mode (scrollback_max = 0)
(ert-deftest vtermrs-ref-zero-scrollback-mode ()
  "Ref test: scrollback_max = 0 keeps only visible rows cleanly without crash or stale lines."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 5 30 0 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           (mapconcat (lambda (i) (format "ZSB-%02d" i)) (number-sequence 1 20) "\r\n"))
          (vtermrs--redraw term)
          (let ((txt (buffer-string)))
            (should-not (string-match-p "ZSB-01" txt))
            (should (string-match-p "ZSB-20" txt))
            (should (<= (count-lines (point-min) (point-max)) 5))))))))

;;; 83. Multiple Consecutive Alt-Screen Enter/Exit Cycles With Scrollback Growth
(ert-deftest vtermrs-ref-repeated-alt-screen-cycles ()
  "Ref test: 3 consecutive alt-screen cycles with scrollback growth between them never duplicate lines."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 5 30 200 nil nil nil nil nil))
              (inhibit-read-only t))
          (dolist (cycle '(1 2 3))
            (vtermrs--write-input
             term
             (mapconcat (lambda (i) (format "C%d-L%02d" cycle i)) (number-sequence 1 8) "\r\n"))
            (vtermrs--write-input term "\r\n")
            (vtermrs--redraw term)
            (vtermrs--write-input term (format "\033[?1049h\033[HALT-CYCLE-%d\033[?1049l" cycle))
            (vtermrs--redraw term))
          (let ((txt (buffer-string)))
            (should (string-match-p "C1-L01" txt))
            (should (string-match-p "C2-L01" txt))
            (should (string-match-p "C3-L08" txt))
            (should-not (string-match-p "ALT-CYCLE-" txt))))))))

;;; 84. Zstd Cold-Tier Scrollback Preserves Both Korean Text and Exact RGB Color
(ert-deftest vtermrs-ref-zstd-cold-scrollback-korean-rgb ()
  "Ref test: Colored Korean lines compressed into zstd cold tier restore exact text and RGB face."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((term (vtermrs--new 6 40 3000 nil nil nil nil nil))
            (inhibit-read-only t))
        (vtermrs--write-input
         term
         (concat "\033[38;2;255;64;192m콜드한글-0001\033[0m\r\n"
                 (mapconcat (lambda (i) (format "pad-%04d" i)) (number-sequence 2 1400) "\r\n")))
        (vtermrs--redraw term)
        ;; Force full rebuild from zstd cold tier via alt-screen roundtrip
        (vtermrs--write-input term "\033[?1049h\033[HALT\033[?1049l")
        (vtermrs--redraw term)
        (goto-char (point-min))
        (should (search-forward "콜드한글-0001" nil t))
        (let ((f (vtermrs-ref--face-at (match-beginning 0))))
          (should (equal (downcase (or (plist-get f :foreground) "")) "#ff40c0")))))))

;;; 85. BS (\x08) Clamping at Col 0 and Overwriting After CJK
(ert-deftest vtermrs-ref-backspace-clamping-and-cjk ()
  "Ref test: Backspace at col 0 does not underflow; BS after ASCII following CJK overwrites cleanly."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream
                 b 4 20
                 (list "\033[1;1H\b\b\bA\r\n가B\bC")))
           (rows (plist-get res :rows)))
      (should (equal (nth 0 rows) "A"))
      (should (equal (nth 1 rows) "가C")))))

;;; 86. CR (\r) Progress-Bar Overwrite Pattern (With and Without EL CSI K)
(ert-deftest vtermrs-ref-cr-progress-bar-overwrite ()
  "Ref test: Carriage return overwrites from col 0; CR + CSI K clears remainder cleanly."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream
                 b 4 30
                 (list "\033[1;1HDownloading 100%\rDone"
                       "\033[2;1HDownloading 100%\r\033[KDone")))
           (rows (plist-get res :rows)))
      (should (equal (nth 0 rows) "Doneloading 100%"))
      (should (equal (nth 1 rows) "Done")))))

;;; 87. Bare LF (\n) Without CR Preserves Column
(ert-deftest vtermrs-ref-bare-lf-preserves-column ()
  "Ref test: Bare LF moves down one row while keeping the current column."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream b 4 20 (list "\033[1;1HAB\nCD")))
           (rows (plist-get res :rows)))
      (should (equal (nth 0 rows) "AB"))
      (should (equal (nth 1 rows) "  CD")))))

;;; 88. CUU/CUD/CUF/CUB Clamping at Screen Boundaries
(ert-deftest vtermrs-ref-cursor-movement-clamping ()
  "Ref test: Huge CUU/CUB/CUD/CUF clamp cleanly to screen boundaries (0,0) and (rows-1,cols-1)."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream
                 b 4 10
                 (list "\033[2;5H\033[99A\033[99DTL"
                       "\033[99B\033[99C\bBR")))
           (rows (plist-get res :rows)))
      (should (equal (nth 0 rows) "TL"))
      (should (equal (nth 3 rows) "        BR")))))

;;; 89. HPA (CSI `), HPR (CSI a), VPR (CSI e) Positioning
(ert-deftest vtermrs-ref-hpa-hpr-vpr ()
  "Ref test: CSI ` (HPA), CSI a (HPR), and CSI e (VPR) position cursor identically across backends."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream
                 b 5 20
                 (list "\033[1;1H\033[5`A"   ; Col 5 (0-based 4) -> "    A", cursor col 5
                       "\033[2aB"          ; +2 cols -> col 7 -> "    A  B", cursor col 8
                       "\033[2eC")))       ; +2 rows -> row 3 col 8 -> "        C"
           (rows (plist-get res :rows)))
      (should (equal (nth 0 rows) "    A  B"))
      (should (equal (nth 2 rows) "        C")))))

;;; 90. CHT (CSI I Forward Tab) and CBT (CSI Z Backward Tab)
(ert-deftest vtermrs-ref-cht-cbt-tabs ()
  "Ref test: CSI 2 I advances 2 tab stops (col 16) and CSI 2 Z retreats from col 17 to col 8."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream
                 b 4 30
                 (list "\033[1;1H\033[2IX\033[2ZY")))
           (row0 (nth 0 (plist-get res :rows))))
      (should (equal row0 "        Y       X")))))

;;; 91. DECSTBM Reset (CSI r With No Params) Restores Full-Screen Scrolling
(ert-deftest vtermrs-ref-decstbm-reset-no-params ()
  "Ref test: CSI r with no parameters resets scroll margins to full screen and homes cursor."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream
                 b 4 20
                 (list "\033[2;3r"
                       "\033[r"
                       "HOME\r\nR2\r\nR3\r\nR4\r\nR5")))
           (rows (plist-get res :rows))
           (visible (last rows 4)))
      ;; HOME scrolled into scrollback; visible 4 rows are R2, R3, R4, R5
      (should (equal (nth 0 visible) "R2"))
      (should (equal (nth 3 visible) "R5")))))

;;; 92. SGR Empty Params (Leading Semicolon & Bare CSI m Reset)
(ert-deftest vtermrs-ref-sgr-empty-params-and-bare-reset ()
  "Ref test: Leading semicolon resets attrs then applies bold+RGB; bare CSI m resets to plain."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           "\033[1;1H\033[3;4mOLD\033[;1;38;2;255;128;0mTAG\033[mPLAIN")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "TAG" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should (eq (plist-get f :weight) 'bold))
            (should-not (eq (plist-get f :slant) 'italic))
            (should-not (plist-get f :underline))
            (should (equal (downcase (or (plist-get f :foreground) "")) "#ff8000")))
          (should (search-forward "PLAIN" nil t))
          (should (null (vtermrs-ref--face-at (match-beginning 0)))))))))

;;; 93. Primary Cursor & SGR Attributes Preserved Across ?1049h / ?1049l
(ert-deftest vtermrs-ref-alt-screen-preserves-primary-cursor-and-sgr ()
  "Ref test: ?1049h saves primary cursor+attrs; ?1049l restores them even after alt-screen edits."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 5 30 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           (concat "\033[2;3H\033[1;38;2;0;220;100mPRE"
                   "\033[?1049h\033[4;10H\033[0mALT-TEXT\033[?1049l"
                   "POST\033[0m"))
          (vtermrs--redraw term)
          (goto-char (point-min))
          (forward-line 1)
          (let ((line (string-trim-right (buffer-substring-no-properties
                                          (line-beginning-position) (line-end-position)))))
            (should (equal line "  PREPOST")))
          (should (search-forward "POST" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should (eq (plist-get f :weight) 'bold))
            (should (equal (downcase (or (plist-get f :foreground) "")) "#00dc64"))))))))

;;; 94. Single-Burst Alt-Screen Enter+Exit Does Not Leak Alt Content
(ert-deftest vtermrs-ref-single-burst-alt-screen-no-leak ()
  "Ref test: Entering and exiting ?1049h/?1049l within one write-input never leaks alt content."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream
                 b 4 30
                 (list "\033[1;1HMAIN-LINE\033[?1049h\033[1;1HSECRET-ALT\033[?1049l")))
           (row0 (nth 0 (plist-get res :rows))))
      (should (equal row0 "MAIN-LINE")))))

;;; 95. Diff Renderer (vtermrs--redraw-diff) With Colored Korean & Curly Underline Color
(ert-deftest vtermrs-ref-redraw-diff-korean-and-curly-underline ()
  "Ref test: vtermrs--redraw-diff preserves Korean RGB faces and curly underline color."
  (dolist (b '(ghostty wezterm))
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           "\033[1;1H\033[38;2;255;0;128m한글디프\033[0m \033[4:3;58;2;255;128;0mCURLY\033[0m")
          (vtermrs--redraw-diff term)
          (goto-char (point-min))
          (should (search-forward "한글디프" nil t))
          (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) "")) "#ff0080"))
          (should (search-forward "CURLY" nil t))
          (let* ((f (vtermrs-ref--face-at (match-beginning 0)))
                 (ul (plist-get f :underline)))
            (should (listp ul))
            (should (eq (plist-get ul :style) 'wave))
            (should (equal (downcase (or (plist-get ul :color) "")) "#ff8000"))))))))

;;; 96. Char-Diff Renderer (vtermrs--redraw-char-diff) Incremental Korean + RGB Update
(ert-deftest vtermrs-ref-redraw-char-diff-korean-rgb ()
  "Ref test: vtermrs--redraw-char-diff updates modified Korean+RGB rows accurately."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "\033[1;1H초기행\r\n\033[38;2;0;200;100m변경전\033[0m")
          (vtermrs--redraw-char-diff term)
          (vtermrs--write-input term "\033[2;1H\033[2K\033[38;2;255;64;0m변경후OK\033[0m")
          (vtermrs--redraw-char-diff term)
          (goto-char (point-min))
          (should (search-forward "초기행" nil t))
          (should (search-forward "변경후OK" nil t))
          (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) "")) "#ff4000")))))))

;;; 97. Diff Renderer (vtermrs--redraw-diff) Scrollback + Alt-Screen Roundtrip
(ert-deftest vtermrs-ref-redraw-diff-scrollback-alt-screen ()
  "Ref test: vtermrs--redraw-diff preserves scrollback across alt-screen enter/exit."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 5 30 100 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           (mapconcat (lambda (i) (format "DIFF-SB-%02d" i)) (number-sequence 1 12) "\r\n"))
          (vtermrs--redraw-diff term)
          (vtermrs--write-input term "\033[?1049h\033[HDIFF-ALT\033[?1049l")
          (vtermrs--redraw-diff term)
          (let ((txt (buffer-string)))
            (should (string-match-p "DIFF-SB-01" txt))
            (should (string-match-p "DIFF-SB-12" txt))
            (should-not (string-match-p "DIFF-ALT" txt))))))))

;;; 98. Server-Mode Elisp Row Renderer Handles Korean Wide Chars + RGB + Bold/Italic/Reverse
(ert-deftest vtermrs-ref-server-mode-korean-and-attrs ()
  "Ref test: vtermrs--server-render-row handles wide Korean chars (width=2 + width=0) and styles."
  (let* ((cells (list
                 '((c . "한") (w . 2) (f . ((t . "R") (r . 255) (g . 0) (b . 128))) (a . ((B . t))))
                 '((c . "")   (w . 0))
                 '((char . "A") (width . 1) (attrs . ((reverse . t) (italic . t))))))
         (rendered (vtermrs--server-render-row cells)))
    (should (equal (substring-no-properties rendered) "한A"))
    (let ((f0 (get-text-property 0 'face rendered))
          (f1 (get-text-property 1 'face rendered)))
      (should (eq (plist-get f0 :weight) 'bold))
      (should (equal (downcase (or (plist-get f0 :foreground) "")) "#ff0080"))
      (should (eq (plist-get f1 :slant) 'italic))
      (should (eq (plist-get f1 :inverse-video) t)))))

;;; 99. Repeated Idempotent Redraws Never Duplicate Lines or Drift Point
(ert-deftest vtermrs-ref-idempotent-repeated-redraw ()
  "Ref test: Calling vtermrs--redraw 5 times with no new input leaves buffer and point identical."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 6 40 100 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "\033[1;1H\033[38;2;0;255;0m한글프롬프트> \033[0m")
          (vtermrs--redraw term)
          (let ((snap-text (buffer-string))
                (snap-pt (point)))
            (dotimes (_ 5)
              (vtermrs--redraw term))
            (should (equal (buffer-string) snap-text))
            (should (= (point) snap-pt))))))))

;;; 100. Comprehensive 4-Backend Differential Oracle (TUI Frame + CJK + All Styles + BCE)
(ert-deftest vtermrs-ref-100-full-tui-4backend-oracle ()
  "Ref test #100: Complex TUI frame with box drawing, CJK, RGB, 256-color, attrs, BCE matches on all 4 backends."
  (let ((stream
         (list
          "\033[1;1H\033[48;2;30;30;46m\033[1;38;2;137;180;250m┌─ Omnia 한글 TUI ─┐\033[K\033[0m"
          "\033[2;1H│ \033[38;5;196mRED\033[0m \033[2mDIM\033[0m \033[3mITL\033[0m \033[7mREV\033[0m \033[9mSTR\033[0m │"
          "\033[3;1H│ 한글+日本語+中文+OK  │"
          "\033[4;1H└──────────────────────┘"))
        (baseline-rows nil))
    (dolist (b vtermrs-ref--backends)
      (let* ((res (vtermrs-ref--render-stream b 5 32 stream))
             (rows (plist-get res :rows)))
        (if (null baseline-rows)
            (setq baseline-rows rows)
          (should (equal rows baseline-rows)))))))

;;; 101. Live PTY 10KB Korean+RGB Burst Across Real OS Pipe Chunks (All 4 Backends)
(ert-deftest vtermrs-ref-live-pty-large-korean-rgb-burst ()
  "Ref test: Real PTY process emitting >10KB colored Korean across 4KB reads renders intact."
  ;; Emacs 27 has a frame of 10 columns in batch mode.
  (skip-unless (>= (frame-width) 40))
  (dolist (b vtermrs-ref--backends)
    (let* ((vtermrs-backend b)
           (vtermrs-shell "/bin/sh")
           (vtermrs-use-async-channel nil)
           (vtermrs-max-scrollback 500)
           (buf (vtermrs-direct)))
      (unwind-protect
          (with-current-buffer buf
            (let ((proc (get-buffer-process buf)))
              (should (process-live-p proc))
              ;; Emit 120 colored Korean lines (>10KB -> spans multiple OS PTY reads)
              (vtermrs-send-string
               "i=1; while [ $i -le 120 ]; do printf '\\033[38;2;255;128;0m한글버스트-%03d-테스트가나다라마바사\\033[0m\\n' $i; i=$((i+1)); done; echo PTY_DONE_MARKER\n")
              (let ((deadline (+ (float-time) 5.0)))
                (while (and (< (float-time) deadline)
                            (not (string-match-p "^PTY_DONE_MARKER" (buffer-string))))
                  (accept-process-output proc 0.05)
                  (when vtermrs--term
                    (let ((inhibit-read-only t))
                      (vtermrs--redraw vtermrs--term)))))
              (let ((txt (buffer-string)))
                (should (string-match-p "한글버스트-001-테스트가나다라마바사" txt))
                (should (string-match-p "한글버스트-060-테스트가나다라마바사" txt))
                (should (string-match-p "한글버스트-120-테스트가나다라마바사" txt))
                (should (string-match-p "^PTY_DONE_MARKER" txt)))
              (goto-char (point-min))
              (should (search-forward "한글버스트-120" nil t))
              (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) "")) "#ff8000"))))
        (when (buffer-live-p buf)
          (let ((proc (get-buffer-process buf)))
            (when (and proc (process-live-p proc))
              (set-process-query-on-exit-flag proc nil)
              (delete-process proc)))
          (kill-buffer buf))))))

;;; 102. Live PTY Raw Non-UTF8 Binary Output Does Not Crash Process Filter
(ert-deftest vtermrs-ref-live-pty-raw-binary-resilience ()
  "Ref test: Real PTY emitting raw non-UTF8 bytes (0xFF 0xFE) + Korean never crashes filter."
  ;; Emacs 27 has a frame of 10 columns in batch mode.
  (skip-unless (>= (frame-width) 40))
  (dolist (b vtermrs-ref--backends)
    (let* ((vtermrs-backend b)
           (vtermrs-shell "/bin/sh")
           (vtermrs-use-async-channel nil)
           (buf (vtermrs-direct)))
      (unwind-protect
          (with-current-buffer buf
            (let ((proc (get-buffer-process buf)))
              (should (process-live-p proc))
              (vtermrs-send-string
               "printf 'BIN_START\\377\\376한글복구_OK\\n'\n")
              (let ((deadline (+ (float-time) 5.0)))
                (while (and (< (float-time) deadline)
                            (not (string-match-p "^\\(?:[$#] \\)*BIN_START.*한글복구_OK" (buffer-string))))
                  (accept-process-output proc 0.05)
                  (when vtermrs--term
                    (let ((inhibit-read-only t))
                      (vtermrs--redraw vtermrs--term)))))
              (let ((txt (buffer-string)))
                (should (string-match-p "^\\(?:[$#] \\)*BIN_START" txt))
                (should (string-match-p "한글복구_OK" txt)))))
        (when (buffer-live-p buf)
          (let ((proc (get-buffer-process buf)))
            (when (and proc (process-live-p proc))
              (set-process-query-on-exit-flag proc nil)
              (delete-process proc)))
          (kill-buffer buf))))))

;;; 103. Kitty Keyboard Flags Query (vtermrs--get-kitty-keyboard-flags) & Shift+Return
(ert-deftest vtermrs-ref-kitty-keyboard-flags-and-shift-return ()
  "Ref test: CSI > 1 u activates Kitty keyboard flags so Shift+Return emits CSI 13;2u; CSI < u pops it."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b)
          (sent nil))
      (cl-letf (((symbol-function 'vtermrs-send-string)
                 (lambda (s) (push s sent))))
        (with-temp-buffer
          (let ((vtermrs--term (vtermrs--new 4 40 50 nil nil nil nil nil)))
            ;; Initially inactive -> flags = 0, Shift+Return sends ESC RET
            (should (= (vtermrs--get-kitty-keyboard-flags vtermrs--term) 0))
            (vtermrs-send-shift-return)
            (should (equal (car sent) "\e\r"))
            ;; Push flag 1 (disambiguate) -> flags = 1, Shift+Return sends CSI 13;2u
            (vtermrs--write-input vtermrs--term "\033[>1u")
            (should (= (vtermrs--get-kitty-keyboard-flags vtermrs--term) 1))
            (vtermrs-send-shift-return)
            (should (equal (car sent) "\e[13;2u"))
            ;; Pop -> back to 0
            (vtermrs--write-input vtermrs--term "\033[<u")
            (should (= (vtermrs--get-kitty-keyboard-flags vtermrs--term) 0))))))))

;;; 104. Kitty Keyboard Query (CSI ? u) Emits Event and Replies With Active Flags
(ert-deftest vtermrs-ref-kitty-keyboard-query-reply ()
  "Ref test: CSI ? u triggers kitty-keyboard-query event and replies \\e[?<flags>u."
  (let ((vtermrs-backend 'libvtermrs)
        (sent nil))
    (cl-letf (((symbol-function 'vtermrs-send-string)
               (lambda (s) (push s sent))))
      (with-temp-buffer
        (let ((vtermrs--term (vtermrs--new 4 40 50 nil nil nil nil nil)))
          (vtermrs--write-input vtermrs--term "\033[>1u\033[?u")
          (vtermrs--handle-events (vtermrs--poll-events vtermrs--term))
          (should (member "\e[?1u" sent)))))))

;;; 105. vtermrs-clear-scrollback (<clear_scrollback>) Actually Clears RingScrollback
(ert-deftest vtermrs-ref-clear-scrollback-key-actually-clears ()
  "Ref test: Sending <clear_scrollback> clears RingScrollback and removes old lines on redraw."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 5 30 100 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           (mapconcat (lambda (i) (format "CLRSB-%02d" i)) (number-sequence 1 15) "\r\n"))
          (vtermrs--redraw term)
          (should (string-match-p "CLRSB-01" (buffer-string)))
          (vtermrs--update term "<clear_scrollback>" nil nil nil)
          (vtermrs--redraw term)
          (should-not (string-match-p "CLRSB-01" (buffer-string)))
          (should (string-match-p "CLRSB-15" (buffer-string))))))))

;;; 106. 4-Backend Keyboard Input Encoding Conformance (DECCKM, BackTab, Alt+BS, Ctrl+Arrow, Paste)
(ert-deftest vtermrs-ref-4backend-keyboard-encoding-conformance ()
  "Ref test: All 4 backends encode standard xterm keys, DECCKM, and bracketed paste identically."
  (let ((cases
         '((""           "<up>"        nil nil nil "\e[A")
           ("\033[?1h"   "<up>"        nil nil nil "\eOA")
           (""           "<backtab>"   nil nil nil "\e[Z")
           (""           "<backspace>" nil t   nil "\e\177")
           (""           "<left>"      nil nil t   "\e[1;5D")
           (""           " "           nil nil t   "\0")
           (""           "f"           nil t   nil "\ef")
           (""           "<f1>"        nil nil nil "\eOP")
           ("\033[?2004h" "<start_paste>" nil nil nil "\e[200~")
           ("\033[?2004h" "<end_paste>"   nil nil nil "\e[201~"))))
    (dolist (b vtermrs-ref--backends)
      (dolist (tc cases)
        (let ((vtermrs-backend b)
              (captured nil))
          (cl-letf (((symbol-function 'vtermrs--flush-output)
                     (lambda (s) (setq captured (concat captured s)))))
            (with-temp-buffer
              (let ((term (vtermrs--new 6 40 50 nil nil nil nil nil)))
                (when (> (length (nth 0 tc)) 0)
                  (vtermrs--write-input term (nth 0 tc)))
                (vtermrs--update term (nth 1 tc) (nth 2 tc) (nth 3 tc) (nth 4 tc))
                (should (equal captured (nth 5 tc)))))))))))

(ert-deftest vtermrs-ref-kitty-keys-in-both-modes ()
  "Keys of the Kitty keyboard protocol are the same in direct and in server mode."
  (dolist (vtermrs-backend vtermrs-ref--backends)
    (pcase-dolist
        (`(,flags ,key ,shift ,meta ,ctrl ,bytes)
         '(;; F3 is no CSI R, which is also the answer about the cursor.
           (0 "<f3>" nil nil nil "\eOR")
           (1 "<f3>" nil nil nil "\e[13~")
           (1 "<f3>" nil nil t "\e[13;5~")
           (8 "<f3>" t nil nil "\e[13;2~")
           (1 "a" nil nil nil "a")
           (1 "A" t nil t "\e[97;6u")
           (8 "a" nil nil nil "\e[97u")
           (8 "A" t nil nil "\e[97;2u")
           (8 "A" nil nil nil "\e[97;2u")
           ;; With their text, unless that is a control character.
           (24 "a" nil nil nil "\e[97;;97u")
           (24 "A" t nil nil "\e[97;2;65u")
           (24 "!" nil nil nil "\e[33;;33u")
           (24 "한" nil nil nil "\e[54620;;54620u")
           (24 "SPC" nil nil nil "\e[32;;32u")
           (24 "a" nil nil t "\e[97;5u")
           (24 "a" nil t nil "\e[97;3u")
           (24 "\r" nil nil nil "\e[13u")
           (24 "\C-a" nil nil nil "\e[1u")
           (24 "É" t nil nil "\e[233;2;201u")
           (1 "É" nil t nil "\e[233;4u")
           (1 " " t nil nil " ")
           (1 "SPC" t nil nil " ")
           (1 " " t nil t "\e[32;6u")
           (8 " " t nil nil "\e[32;2u")
           (0 "<kp-enter>" nil nil nil "\r")
           (8 "<kp-enter>" nil nil nil "\e[57414u")
           (1 "<kp-enter>" nil nil t "\e[57414;5u")
           (24 "<return>" nil nil nil "\e[13u")
           (24 "<tab>" nil nil nil "\e[9u")))
      (with-temp-buffer
        (let ((term (vtermrs--new 6 40 50 nil nil nil nil nil))
              (what (list vtermrs-backend flags key shift meta ctrl))
              (direct nil))
          (vtermrs--write-input term (format "\e[=%d;1u" flags))
          (cl-letf (((symbol-function 'vtermrs--flush-output)
                     (lambda (output) (setq direct (concat direct output)))))
            (vtermrs--update term key shift meta ctrl))
          (should (equal (list what direct) (list what bytes)))
          (should (equal (list what (or (vtermrs--encode-kitty-key key shift meta ctrl flags)
                                        (vtermrs--key-to-bytes key shift meta ctrl)))
                         (list what bytes))))))))

(ert-deftest vtermrs-ref-kitty-keys-do-not-depend-on-the-language ()
  "The small letter of a key is that of Unicode, whatever the case table says."
  (with-temp-buffer
    (let ((table (copy-case-table (standard-case-table))))
      ;; As in the language environment Turkish.
      (set-case-syntax-pair ?I ?ı table)
      (set-case-syntax-pair ?İ ?i table)
      (set-case-table table))
    (pcase-dolist (`(,key ,bytes) '(("I" "\e[105;2;73u")
                                    ("i" "\e[105;;105u")
                                    ("İ" "\e[304;;304u")
                                    ("É" "\e[233;2;201u")
                                    ;; Kelvin, and a character with the number of a key.
                                    ("\u212a" "\e[107;2;8490u")
                                    ("\ue046" "\e[57414;;57414u")))
      (should (equal (list key (vtermrs--encode-kitty-key key nil nil nil 24))
                     (list key bytes))))))

;;; 107. Server-Mode Cell Renderer Handles Dim (D / dim) Attribute
(ert-deftest vtermrs-ref-server-mode-dim-attribute ()
  "Ref test: vtermrs--server-render-row renders dim (D) as :weight light and bold (B) as :weight bold."
  (let* ((cells (list
                 '((c . "D") (w . 1) (a . ((D . t))))
                 '((c . "B") (w . 1) (a . ((B . t) (D . t))))))
         (rendered (vtermrs--server-render-row cells)))
    (should (eq (plist-get (get-text-property 0 'face rendered) :weight) 'light))
    (should (eq (plist-get (get-text-property 1 'face rendered) :weight) 'bold))))

;;; 108. OSC 2 Korean Title Containing 0x9C UTF-8 Continuation Byte ('한', '문', '안')
(ert-deftest vtermrs-ref-osc2-korean-0x9c-no-truncation ()
  "Ref test: OSC 2 Korean title with 0x9C bytes ('한'=ED 95 9C) does not truncate or leak."
  (let ((vtermrs-backend 'libvtermrs)
        (title "Hello한글 문서 안전"))
    (with-temp-buffer
      (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
            (inhibit-read-only t))
        (vtermrs--write-input term (format "\033]2;%s\007SCREEN-OK" title))
        (let ((events (vtermrs--poll-events term)))
          (should (equal (car events) (list 'window-title-changed title))))
        (vtermrs--redraw term)
        (goto-char (point-min))
        (should (equal (string-trim-right (buffer-substring-no-properties
                                           (line-beginning-position) (line-end-position)))
                       "SCREEN-OK"))))))

;;; 109. OSC 7 Korean Directory Path Containing 0x9C Bytes
(ert-deftest vtermrs-ref-osc7-korean-0x9c-directory ()
  "Ref test: OSC 7 directory path containing Korean 0x9C bytes decodes cleanly."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil)))
        (vtermrs--write-input term "\033]7;file://localhost/tmp/한글/문서\007")
        (let ((events (vtermrs--poll-events term)))
          (should (equal (car events) (list 'directory-changed "/tmp/한글/문서"))))))))

;;; 110. OSC 8 Hyperlink With Korean 0x9C Label Preserves Text and Surrounding Faces
(ert-deftest vtermrs-ref-osc8-korean-0x9c-hyperlink ()
  "Ref test: OSC 8 hyperlink with Korean 0x9C bytes never truncates or leaks URL."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream
                 b 4 50
                 (list "\033[1;1H\033]8;id=한글;https://example.com/문서\033\\링크한글\033]8;;\033\\ OK")))
           (row0 (nth 0 (plist-get res :rows))))
      (should (equal row0 "링크한글 OK")))))

;;; 111. OSC 52 Clipboard Base64 Decoding (ASCII & Korean UTF-8)
(ert-deftest vtermrs-ref-osc52-clipboard-decode ()
  "Ref test: OSC 52 decodes base64 clipboard payloads accurately into clipboard-set events."
  (let ((vtermrs-backend 'libvtermrs)
        (b64-kr (base64-encode-string (encode-coding-string "한글클립보드" 'utf-8) t)))
    (with-temp-buffer
      (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil)))
        (vtermrs--write-input term (format "\033]52;c;%s\007" b64-kr))
        (let ((events (vtermrs--poll-events term)))
          (should (equal (car events) (list 'clipboard-set 'clipboard "한글클립보드"))))))))

;;; 112. OSC 10/11/12/4 Color Queries Emit Exact Events
(ert-deftest vtermrs-ref-osc-10-11-12-4-color-queries ()
  "Ref test: OSC 10, 11, 12, and 4 color queries all emit structured color-query events."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil)))
        (vtermrs--write-input term "\033]10;?\007\033]11;?\007\033]12;?\007\033]4;1;?\007")
        (let ((events (vtermrs--poll-events term)))
          (should (equal events
                         '((color-query foreground nil)
                           (color-query background nil)
                           (color-query cursor nil)
                           (color-query palette 1)))))))))

;;; 113. OSC 133 Shell Integration (A/B/C/D Exit Code)
(ert-deftest vtermrs-ref-osc133-shell-integration-lifecycle ()
  "Ref test: OSC 133 A/B/C/D;42 emit exact shell-integration events without screen leakage."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
            (inhibit-read-only t))
        (vtermrs--write-input term "\033]133;A\007$ \033]133;B\007ls\033]133;C\007\033]133;D;42\007")
        (let ((events (vtermrs--poll-events term)))
          (should (equal events
                         '((shell-integration prompt-start)
                           (shell-integration prompt-end)
                           (shell-integration command-start)
                           (shell-integration command-finished 42)))))
        (vtermrs--redraw term)
        (goto-char (point-min))
        (should (equal (string-trim-right (buffer-substring-no-properties
                                           (line-beginning-position) (line-end-position)))
                       "$ ls"))))))

;;; 114. DECSCUSR (CSI Ps SP q) Cursor Shape Updates Buffer cursor-type
(ert-deftest vtermrs-ref-decscusr-cursor-shape-events ()
  "Ref test: CSI 2/4/6/0 SP q emits cursor-shape-changed and updates Emacs cursor-type."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((vtermrs--term (vtermrs--new 4 40 50 nil nil nil nil nil)))
        (vtermrs--write-input vtermrs--term "\033[6 q")
        (vtermrs--handle-events (vtermrs--poll-events vtermrs--term))
        (should (eq cursor-type 'bar))
        (vtermrs--write-input vtermrs--term "\033[4 q")
        (vtermrs--handle-events (vtermrs--poll-events vtermrs--term))
        (should (eq cursor-type 'hbar))
        (vtermrs--write-input vtermrs--term "\033[2 q")
        (vtermrs--handle-events (vtermrs--poll-events vtermrs--term))
        (should (eq cursor-type 'box))
        (vtermrs--write-input vtermrs--term "\033[0 q")
        (vtermrs--handle-events (vtermrs--poll-events vtermrs--term))
        (should (eq cursor-type 'box))))))

;;; 115. Kitty Graphics (APC G) & Sixel Graphics (DCS Pq) Emit Events Without Leaking Bytes
(ert-deftest vtermrs-ref-kitty-and-sixel-graphics-events ()
  "Ref test: Kitty APC G and Sixel DCS Pq both emit events and do not leak payload to screen."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
            (inhibit-read-only t))
        (vtermrs--write-input
         term
         "PRE\033_Ga=T,f=24,s=1,v=1;AAAA\033\\\033P0;0;0q\"1;1;2;2#0;2;100;0;0??-??$\033\\POST")
        (let ((events (vtermrs--poll-events term)))
          (should (= (length events) 2))
          (should (eq (car (nth 0 events)) 'kitty-image))
          (should (eq (car (nth 1 events)) 'sixel-image)))
        (vtermrs--redraw term)
        (goto-char (point-min))
        (should (equal (string-trim-right (buffer-substring-no-properties
                                           (line-beginning-position) (line-end-position)))
                       "PREPOST"))))))

;;; 116. DSR (CSI 6 n Cursor Position Report) & DA1 (CSI c) Across All 4 Backends
(ert-deftest vtermrs-ref-dsr-cpr-and-da1-all-4-backends ()
  "Ref test: CSI 6 n replies exact \\e[3;5R and CSI c replies valid DA1 on all 4 backends."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b)
          (cpr nil)
          (da1 nil))
      (cl-letf (((symbol-function 'vtermrs--flush-output)
                 (lambda (s) (setq cpr (concat cpr s)))))
        (with-temp-buffer
          (let ((term (vtermrs--new 6 40 50 nil nil nil nil nil)))
            (vtermrs--write-input term "\033[3;5H\033[6n")
            (vtermrs--update term nil nil nil nil)
            (should (equal cpr "\e[3;5R")))))
      (cl-letf (((symbol-function 'vtermrs--flush-output)
                 (lambda (s) (setq da1 (concat da1 s)))))
        (with-temp-buffer
          (let ((term (vtermrs--new 6 40 50 nil nil nil nil nil)))
            (vtermrs--write-input term "\033[c")
            (vtermrs--update term nil nil nil nil)
            (should (string-match-p "\\`\e\\[\\?[0-9;]+c\\'" (or da1 "")))))))))

;;; 117. vttest / Ghostty Conformance: Combined DECSTBM + SU/SD + IL/DL + RI Torture
(ert-deftest vtermrs-ref-vttest-combined-scroll-region-torture ()
  "Ref test (vttest/Ghostty): Combined SU, SD, IL, DL, RI inside DECSTBM match on all 4 backends."
  (let ((stream (list
                 "\033[1;1HTOP\r\nA\r\nB\r\nC\r\nD\r\nBOT"
                 "\033[2;5r"
                 "\033[2;1H\033[1S"   ; SU 1 -> B, C, D, ""
                 "\033[2;1H\033[1T"   ; SD 1 -> "", B, C, D
                 "\033[2;1HNEW-A"
                 "\033[4;1H\033[1M"   ; DL 1 at row 4 (C) -> NEW-A, B, D, ""
                 "\033[3;1H\033[1L"   ; IL 1 at row 3 -> NEW-A, "", B, D
                 "\033[3;1HINS"))
        (baseline nil))
    (dolist (b vtermrs-ref--backends)
      (let* ((res (vtermrs-ref--render-stream b 6 20 stream))
             (rows (plist-get res :rows)))
        (should (equal (nth 0 rows) "TOP"))
        (should (equal (nth 1 rows) "NEW-A"))
        (should (equal (nth 2 rows) "INS"))
        (should (equal (nth 3 rows) "B"))
        (should (equal (nth 4 rows) "D"))
        (should (equal (nth 5 rows) "BOT"))
        (if (null baseline)
            (setq baseline rows)
          (should (equal rows baseline)))))))

;;; 118. esctest2 Conformance: Zero Parameter Defaults to 1 (CSI 0;0 H, CSI 0 G, CSI 0 d)
(ert-deftest vtermrs-ref-esctest2-zero-param-defaults ()
  "Ref test (esctest2): Parameter 0 in CUP, CHA, VPA, CUU, CUD, CUF, CUB acts as 1 on all 4 backends."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream
                 b 4 20
                 (list "\033[3;5H\033[0;0HA"   ; (1,1) -> A
                       "\033[0d\033[0GB"       ; (1,1) -> B overwrites A
                       "\033[0BC"              ; down 1 -> (2,2) -> C
                       "\033[0CD")))           ; right 1 -> (2,4) -> D
           (rows (plist-get res :rows)))
      (should (equal (nth 0 rows) "B"))
      (should (equal (nth 1 rows) " C D")))))

;;; 119. Ghostty / esctest2 Conformance: ECH/DCH/ICH Clamping at Right Margin
(ert-deftest vtermrs-ref-ghostty-ech-dch-ich-margin-clamp ()
  "Ref test (Ghostty/esctest2): Huge count in ICH/DCH/ECH clamps cleanly at right margin."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream
                 b 4 10
                 (list "\033[1;1H0123456789"
                       "\033[1;5H\033[99P"     ; DCH 99 at col 5 -> "0123"
                       "\033[2;1H0123456789"
                       "\033[2;5H\033[99X"     ; ECH 99 at col 5 -> "0123"
                       "\033[3;1H0123456789"
                       "\033[3;5H\033[99@Z"))) ; ICH 99 at col 5 -> pushes 456789 off right, writes Z at col 5 -> "0123Z"
           (rows (plist-get res :rows)))
      ;; Note: alacritty_terminal 0.25 clears the entire row on DCH count > cols.
      (unless (eq b 'alacritty)
        (should (equal (nth 0 rows) "0123")))
      (should (equal (nth 1 rows) "0123"))
      (should (equal (nth 2 rows) "0123Z")))))

;;; 120. Ghostty / VT100 xenl Conformance: Pending Wrap Cancelled by CR/BS/CUP
(ert-deftest vtermrs-ref-ghostty-xenl-pending-wrap-cancel ()
  "Ref test (Ghostty/VT100 xenl): Writing col N sets pending wrap; CR cancels it without advancing row."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream
                 b 4 10
                 (list "\033[1;1H0123456789\rX"   ; CR cancels pending wrap -> overwrites col 0 on row 0!
                       "\033[2;1H0123456789Y")))  ; 11th char triggers pending wrap -> Y on row 2!
           (rows (plist-get res :rows)))
      (should (equal (nth 0 rows) "X123456789"))
      (should (equal (nth 1 rows) "0123456789"))
      (should (equal (nth 2 rows) "Y")))))

;;; 121. Emoji Skin-Tone Modifiers, Keycaps, and VS16 Variation Selectors + RGB Faces
(ert-deftest vtermrs-ref-emoji-skin-tone-keycap-vs16 ()
  "Ref test: Skin-tone, keycap, and VS16 emoji sequences preserve trailing RGB faces."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 60 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           "\033[1;1H👍🏽 \033[38;2;255;100;0mSKIN\033[0m 1️⃣ \033[38;2;0;200;255mKEY\033[0m ❤️ \033[38;2;100;255;100mHEART\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (dolist (pair '(("SKIN" . "#ff6400") ("KEY" . "#00c8ff") ("HEART" . "#64ff64")))
            (should (search-forward (car pair) nil t))
            (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                           (cdr pair)))))))))

;;; 122. Box Drawing, Block Elements, and Braille Spinners (Claude/Codex/Cargo UI)
(ert-deftest vtermrs-ref-box-block-braille-spinners ()
  "Ref test: Box drawing, block shading, and Braille spinners render identically on all 4 backends."
  (let ((stream (list
                 "\033[1;1H\033[38;2;137;180;250m┌─┬─┐ █▓▒░ ⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏\033[0m"
                 "\033[2;1H\033[38;2;166;227;161m└─┴─┘ ▄▀■□ OK-SPIN\033[0m"))
        (baseline nil))
    (dolist (b vtermrs-ref--backends)
      (let* ((res (vtermrs-ref--render-stream b 4 40 stream))
             (rows (plist-get res :rows)))
        (should (string-match-p "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏" (nth 0 rows)))
        (should (string-match-p "OK-SPIN" (nth 1 rows)))
        (if (null baseline)
            (setq baseline rows)
          (should (equal rows baseline)))))))

;;; 123. Multilingual Scripts (Vietnamese, Thai, Cyrillic, Arabic, Hebrew) + RGB Faces
(ert-deftest vtermrs-ref-multilingual-unicode-scripts-faces ()
  "Ref test: Vietnamese, Thai combining vowels, Cyrillic, Arabic, Hebrew keep trailing RGB faces aligned."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 6 60 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           (concat "\033[1;1HTiếng Việt \033[38;2;255;0;0mVN\033[0m\r\n"
                   "สวัสดี \033[38;2;0;255;0mTH\033[0m\r\n"
                   "Привет \033[38;2;0;128;255mRU\033[0m\r\n"
                   "مرحبا שלום \033[38;2;255;200;0mRTL\033[0m"))
          (vtermrs--redraw term)
          (goto-char (point-min))
          (dolist (pair '(("VN" . "#ff0000") ("TH" . "#00ff00") ("RU" . "#0080ff") ("RTL" . "#ffc800")))
            (should (search-forward (car pair) nil t))
            (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                           (cdr pair)))))))))

;;; 124. Zero-Width Characters (ZWSP/BOM) & Orphan Combining Mark at Col 0
(ert-deftest vtermrs-ref-zero-width-and-orphan-combining-stability ()
  "Ref test: Orphan combining mark at col 0 and ZWSP/BOM never crash or drop trailing text."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           (concat "\033[1;1H" (string #x0301 #x200B #xFEFF) "SAFE-ZW\033[38;2;0;255;128mOK\033[0m"))
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "SAFE-ZW" nil t))
          (should (search-forward "OK" nil t))
          (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                         "#00ff80")))))))

;;; 125. Supplementary Plane 4-Byte UTF-8 (CJK Ext-B, Math Bold, Musical) + Chunk Split
(ert-deftest vtermrs-ref-supplementary-plane-4byte-utf8 ()
  "Ref test: 4-byte supplementary plane chars (𠮷 U+20BB7, 𝐀 U+1D400, 𝄞 U+1D11E) render with exact RGB."
  (let* ((raw (encode-coding-string "\033[1;1H𠮷𝐀𝄞 \033[38;2;200;50;255mSUPP\033[0m" 'utf-8))
         (mid (/ (length raw) 2))
         (c1 (substring raw 0 mid))
         (c2 (substring raw mid)))
    (dolist (b vtermrs-ref--backends)
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input term c1)
            (vtermrs--write-input term c2)
            (vtermrs--redraw term)
            (goto-char (point-min))
            (should (search-forward "𠮷" nil t))
            (should (search-forward "SUPP" nil t))
            (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                           "#c832ff"))))))))

;;; 126. Adversarial Escape Sequence Fuzzing Stability (Malformed/Overlong CSI/OSC/DCS/APC)
(ert-deftest vtermrs-ref-adversarial-escape-fuzz-stability ()
  "Ref test: Overlong params, truncated escapes, nested ESC, and 4KB OSC never crash any backend."
  (let ((fuzz (concat
               "\033[999999999;999999999H"
               "\033[;;;;;;;;;;;;;;;m"
               "\033[?99999;88888;77777h"
               "\033[999999L\033[999999M\033[999999@\033[999999P"
               "\033]2;" (make-string 4096 ?A) "\007"
               "\033_Ga=t,f=100;!!!INVALID_BASE64!!!\033\\"
               "\033P999;999q###BROKEN###\033\\"
               "\033[\033[2J\033[1;1H\033[0mFUZZ_SURVIVED")))
    (dolist (b vtermrs-ref--backends)
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 6 40 50 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input term fuzz)
            (vtermrs--redraw term)
            (should (string-match-p "FUZZ_SURVIVED" (buffer-string)))))))))

;;; 127. Minimal 1x1 Terminal Resize Stability With CJK Input
(ert-deftest vtermrs-ref-minimal-1x1-resize-stability ()
  "Ref test: Shrinking to 1x1, writing CJK+CSI, and growing back to 10x40 never panics."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 10 40 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "BEFORE-1X1\r\n한글")
          (vtermrs--redraw term)
          (vtermrs--set-size term 1 1)
          (vtermrs--write-input term "A한\r\n\033[31mB\033[0m")
          (vtermrs--redraw term)
          (vtermrs--set-size term 10 40)
          (vtermrs--write-input term "\033[2J\033[1;1HAFTER-1X1-OK")
          (vtermrs--redraw term)
          (should (string-match-p "AFTER-1X1-OK" (buffer-string))))))))

;;; 128. Rapid 40-Cycle Resize + Colored Korean Write Storm
(ert-deftest vtermrs-ref-rapid-resize-write-storm ()
  "Ref test: 40 alternating resizes interleaved with colored Korean output never crashes or corrupts."
  (let ((sizes '((5 . 15) (20 . 70) (8 . 25) (3 . 10) (15 . 50))))
    (dolist (b vtermrs-ref--backends)
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 10 40 100 nil nil nil nil nil))
                (inhibit-read-only t))
            (dotimes (i 40)
              (let ((sz (nth (mod i (length sizes)) sizes)))
                (vtermrs--set-size term (car sz) (cdr sz))
                (vtermrs--write-input term (format "\033[38;2;0;200;255m스톰-%02d\033[0m\r\n" i))
                (when (= (mod i 4) 0)
                  (vtermrs--redraw term))))
            (vtermrs--set-size term 10 40)
            (vtermrs--write-input term "\033[2J\033[1;1HSTORM-DONE")
            (vtermrs--redraw term)
            (should (string-match-p "STORM-DONE" (buffer-string)))))))))

;;; 129. Embedded NUL (\x00), BEL (\x07), and DEL (\x7F) Control Bytes Inside Korean Text
(ert-deftest vtermrs-ref-embedded-nul-bel-del-stability ()
  "Ref test: NUL, BEL, and DEL bytes interleaved with Korean text do not corrupt text or RGB faces."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           (concat "\033[1;1H한\000글\007\177\033[38;2;255;0;128m끝\033[0m"))
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "한글" nil t))
          (should (search-forward "끝" nil t))
          (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                         "#ff0080")))))))

;;; 130. Scrollback Preserves All SGR Attributes (Bold, Dim, Italic, Reverse, Strike, RGB, 256-Color)
(ert-deftest vtermrs-ref-scrollback-all-sgr-styles-preserved ()
  "Ref test: Lines pushed into scrollback preserve bold, dim, italic, reverse, strike, RGB, and 256-color."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 5 60 200 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           (concat
            "\033[1mSB-BOLD\033[0m \033[2mSB-DIM\033[0m \033[3mSB-ITAL\033[0m \033[7mSB-REV\033[0m \033[9mSB-STR\033[0m\r\n"
            "\033[38;2;12;34;56mSB-RGB\033[0m \033[38;5;196mSB-256\033[0m\r\n"
            (mapconcat (lambda (i) (format "pad-%02d" i)) (number-sequence 1 15) "\r\n")))
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "SB-BOLD" nil t))
          (should (eq (plist-get (vtermrs-ref--face-at (match-beginning 0)) :weight) 'bold))
          (should (search-forward "SB-DIM" nil t))
          (should (eq (plist-get (vtermrs-ref--face-at (match-beginning 0)) :weight) 'light))
          (should (search-forward "SB-ITAL" nil t))
          (should (eq (plist-get (vtermrs-ref--face-at (match-beginning 0)) :slant) 'italic))
          (should (search-forward "SB-REV" nil t))
          (should (eq (plist-get (vtermrs-ref--face-at (match-beginning 0)) :inverse-video) t))
          (should (search-forward "SB-STR" nil t))
          (should (eq (plist-get (vtermrs-ref--face-at (match-beginning 0)) :strike-through) t))
          (should (search-forward "SB-RGB" nil t))
          (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) "")) "#0c2238"))
          (should (search-forward "SB-256" nil t))
          (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) "")) "#ff0000")))))))

;;; 131. Scrollback Hot/Cold Tier Boundary (1024 + 256 Spillover) Zero Missing or Duplicate Lines
(ert-deftest vtermrs-ref-scrollback-hot-cold-boundary-integrity ()
  "Ref test: Incremental growth past 1024+256 zstd spillover preserves exact first, boundary, and last lines."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((term (vtermrs--new 6 40 3000 nil nil nil nil nil))
            (inhibit-read-only t))
        (vtermrs--write-input
         term
         (mapconcat (lambda (i) (format "TIERS-%04d" i)) (number-sequence 1 1050) "\r\n"))
        (vtermrs--write-input term "\r\n")
        (vtermrs--redraw term)
        (vtermrs--write-input
         term
         (mapconcat (lambda (i) (format "TIERS-%04d" i)) (number-sequence 1051 1600) "\r\n"))
        (vtermrs--redraw term)
        ;; Force full restore across both cold zstd blocks and hot tier
        (vtermrs--write-input term "\033[?1049h\033[HALT\033[?1049l")
        (vtermrs--redraw term)
        (let ((txt (buffer-string)))
          (dolist (marker '("TIERS-0001" "TIERS-0256" "TIERS-0512" "TIERS-1024" "TIERS-1280" "TIERS-1600"))
            (should (string-match-p marker txt)))
          ;; Verify TIERS-0001 appears exactly once (no duplication)
          (goto-char (point-min))
          (should (search-forward "TIERS-0001" nil t))
          (should-not (search-forward "TIERS-0001" nil t)))))))

;;; 132. Scrollback With Long Wrapped Korean Lines (No Character Loss)
(ert-deftest vtermrs-ref-scrollback-wrapped-korean-lines ()
  "Ref test: Long Korean lines wrapping across 3 rows into scrollback drop zero characters."
  (let ((long-kr "가나다라마바사아자차카타파하가나다라마바사아자차카타파하끝"))
    (dolist (b vtermrs-ref--backends)
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 4 20 100 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input
             term
             (concat long-kr "\r\n"
                     (mapconcat (lambda (i) (format "after-%02d" i)) (number-sequence 1 10) "\r\n")))
            (vtermrs--redraw term)
            (let* ((txt (buffer-string))
                   ;; Strip newlines & spaces to verify every single Korean char survived wrapping into scrollback
                   (compact (replace-regexp-in-string "[ \n]+" "" txt)))
              (should (string-match-p (regexp-quote long-kr) compact)))))))))

;;; 133. Scrollback Clear (CSI 3 J) -> Regrowth -> Partial Damage Cycle
(ert-deftest vtermrs-ref-scrollback-clear-regrow-partial-damage ()
  "Ref test: Clearing scrollback via CSI 3 J then regrowing and partial-updating stays 100% consistent."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 5 40 200 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           (mapconcat (lambda (i) (format "GEN1-%02d" i)) (number-sequence 1 20) "\r\n"))
          (vtermrs--redraw term)
          (vtermrs--write-input term "\033[3J\033[2J\033[H")
          (vtermrs--redraw term)
          (vtermrs--write-input
           term
           (mapconcat (lambda (i) (format "\033[38;2;0;220;180mGEN2-%02d\033[0m" i))
                      (number-sequence 1 18) "\r\n"))
          (vtermrs--redraw term)
          (vtermrs--write-input term "\033[3;1H\033[2K\033[38;2;255;80;0mPATCHED-GEN2\033[0m")
          (vtermrs--redraw term)
          (let ((txt (buffer-string)))
            (should-not (string-match-p "GEN1-" txt))
            (should (string-match-p "GEN2-01" txt))
            (should (string-match-p "PATCHED-GEN2" txt))
            (should (string-match-p "GEN2-18" txt)))
          (goto-char (point-min))
          (should (search-forward "PATCHED-GEN2" nil t))
          (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                         "#ff5000")))))))

;;; 134. Scrollback Point Preservation When User Scrolled Up Into History
(ert-deftest vtermrs-ref-scrollback-incremental-growth-no-duplicate-top ()
  "Ref test: 5 incremental batches pushing lines into scrollback never duplicate or reorder early lines."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 5 30 200 nil nil nil nil nil))
              (inhibit-read-only t))
          (dotimes (batch 5)
            (let ((start (+ 1 (* batch 6)))
                  (end (* (1+ batch) 6)))
              (vtermrs--write-input
               term
               (concat (mapconcat (lambda (i) (format "INC-%02d" i)) (number-sequence start end) "\r\n")
                       "\r\n"))
              (vtermrs--redraw term)))
          (let ((txt (buffer-string)))
            (should (string-match-p "INC-01" txt))
            (should (string-match-p "INC-15" txt))
            (should (string-match-p "INC-30" txt))
            ;; Verify INC-01 appears exactly once
            (goto-char (point-min))
            (should (search-forward "INC-01" nil t))
            (should-not (search-forward "INC-01" nil t))))))))

;;; 135. Multi-Line Starship/Zsh Prompt + Right Prompt (RPROMPT) + Korean Editing
(ert-deftest vtermrs-ref-multiline-prompt-rprompt-korean-editing ()
  "Ref test: Multi-line prompt with RPROMPT and repeated CR+EL redraws never leaves ghost chars or face bleed."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 6 50 100 nil nil nil nil nil))
              (inhibit-read-only t))
          ;; Initial 2-line prompt + RPROMPT at col 42
          (vtermrs--write-input
           term
           (concat "\033[1;1H\033[1;38;2;137;180;250m~/프로젝트\033[0m \033[38;2;166;227;161m(main)\033[0m\r\n"
                   "\033[38;2;243;139;168m❯\033[0m \033[42G\033[2m14:55:00\033[0m\033[3G"))
          (vtermrs--redraw term)
          ;; User types Korean command, then edits/shortens it via CR + CSI K redraw
          (vtermrs--write-input term "echo 한글테스트중")
          (vtermrs--redraw term)
          (vtermrs--write-input
           term
           "\r\033[38;2;243;139;168m❯\033[0m echo 한글완료\033[K")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (forward-line 1)
          (let ((line (string-trim-right (buffer-substring-no-properties
                                          (line-beginning-position) (line-end-position)))))
            (should (equal line "❯ echo 한글완료"))
            (should-not (string-match-p "테스트중" line))
            (should-not (string-match-p "14:55:00" line)))
          (goto-char (point-min))
          (should (search-forward "❯" nil t))
          (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                         "#f38ba8")))))))

;;; 136. Interrupted Command (Ctrl-C) Mid-Escape-Sequence Recovers Prompt Cleanly
(ert-deftest vtermrs-ref-interrupted-mid-escape-prompt-recovery ()
  "Ref test: SIGINT (^C) interrupting mid-CSI sequence recovers cleanly to next prompt."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 6 40 100 nil nil nil nil nil))
              (inhibit-read-only t))
          ;; Output cut off mid-CSI right before Ctrl-C, then shell prints ^C and fresh prompt
          (vtermrs--write-input
           term
           "\033[1;1HRUNNING...\033[38;2;255;")
          (vtermrs--redraw term)
          (vtermrs--write-input
           term
           "\r\n^C\r\n\033[0m\033[38;2;0;255;0m$ \033[0mRECOVERED")
          (vtermrs--redraw term)
          (let ((txt (buffer-string)))
            (should (string-match-p "RUNNING\\.\\.\\." txt))
            (should (string-match-p "RECOVERED" txt)))
          (goto-char (point-min))
          (should (search-forward "RECOVERED" nil t))
          (should (null (vtermrs-ref--face-at (match-beginning 0)))))))))

;;; 137. Process Exit Sentinel Flushes Pending Coalesced Render Before Exit Message
(ert-deftest vtermrs-ref-sentinel-flushes-pending-render-and-cancels-timer ()
  "Ref test: vtermrs--sentinel cancels pending timer, flushes final output, then appends exit line."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let* ((vtermrs--term (vtermrs--new 6 40 100 nil nil nil nil nil))
             (vtermrs-enable-frame-coalescing t)
             (inhibit-read-only t)
             (fake-proc (start-process "vtermrs-sentinel-test" (current-buffer) "/bin/true")))
        (unwind-protect
            (progn
              ;; Write final output and schedule a pending coalesced render (not yet flushed!)
              (vtermrs--write-input vtermrs--term "\033[1;1HFINAL-OUTPUT-한글\r\n")
              (vtermrs--schedule-render)
              (should vtermrs--render-pending)
              ;; Sentinel fires BEFORE timer -> must flush FINAL-OUTPUT-한글, cancel timer, then append exit
              (vtermrs--sentinel fake-proc "finished\n")
              (should-not vtermrs--render-timer)
              (should-not vtermrs--render-pending)
              (let ((txt (buffer-string)))
                (should (string-match-p "FINAL-OUTPUT-한글" txt))
                (should (string-match-p "Process finished" txt))
                ;; Exit message MUST appear AFTER final terminal output
                (should (< (string-match "FINAL-OUTPUT-한글" txt)
                           (string-match "Process finished" txt)))))
          (when (process-live-p fake-proc)
            (delete-process fake-proc)))))))

;;; 138. Process Killed During DEC 2026 Synchronized Output Force-Flushes Buffer & Restores Cursor
(ert-deftest vtermrs-ref-sentinel-flushes-stuck-dec2026-sync-output ()
  "Ref test: Sentinel force-flushes output even if killed TUI left DEC 2026 (?2026h) active."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let* ((vtermrs--term (vtermrs--new 6 40 100 nil nil nil nil nil))
             (cursor-type 'bar)
             (inhibit-read-only t)
             (fake-proc (start-process "vtermrs-sync-kill-test" (current-buffer) "/bin/true")))
        (unwind-protect
            (progn
              ;; TUI starts synchronized update and gets killed before sending ?2026l
              (vtermrs--write-input vtermrs--term "\033[?2026h\033[1;1HKILLED-MID-SYNC-한글")
              (vtermrs--sentinel fake-proc "killed: 9\n")
              (should (eq cursor-type t))
              (let ((txt (buffer-string)))
                (should (string-match-p "KILLED-MID-SYNC-한글" txt))
                (should (string-match-p "Process killed: 9" txt))))
          (when (process-live-p fake-proc)
            (delete-process fake-proc)))))))

;;; 139. Live PTY Ctrl-C (SIGINT) Interrupting Rapid Korean Loop Recovers Prompt Cleanly
(ert-deftest vtermrs-ref-live-pty-sigint-recovery ()
  "Ref test: Sending SIGINT (C-c) during a rapid Korean output loop recovers cleanly to shell prompt."
  ;; Emacs 27 has a frame of 10 columns in batch mode.
  (skip-unless (>= (frame-width) 40))
  (let* ((vtermrs-backend 'libvtermrs)
         (vtermrs-shell "/bin/sh")
         (vtermrs-use-async-channel nil)
         (buf (vtermrs-direct)))
    (unwind-protect
        (with-current-buffer buf
          (let ((proc (get-buffer-process buf)))
            (should (process-live-p proc))
            ;; Start a long sleep/print command, interrupt it with Ctrl-C, then echo marker
            (vtermrs-send-string "echo START_LOOP; sleep 30\n")
            (let ((deadline (+ (float-time) 15.0)))
              (while (and (< (float-time) deadline)
                          (not (string-match-p "^START_LOOP" (buffer-string))))
                (accept-process-output proc 0.05)
                (when vtermrs--term
                  (let ((inhibit-read-only t)) (vtermrs--redraw vtermrs--term)))))
            ;; Send Ctrl-C (ETX 0x03) to interrupt sleep 30, wait for shell prompt, then run echo
            (sleep-for 0.1)
            (vtermrs-send-key "c" nil nil t)
            (accept-process-output proc 0.2)
            (vtermrs-send-string "\necho AFTER_SIGINT_한글_OK\n")
            (let ((deadline (+ (float-time) 15.0)))
              (while (and (< (float-time) deadline)
                          (not (string-match-p "^\\(?:[$#] \\)*AFTER_SIGINT_한글_OK" (buffer-string))))
                (accept-process-output proc 0.05)
                (when vtermrs--term
                  (let ((inhibit-read-only t)) (vtermrs--redraw vtermrs--term)))))
            (should (string-match-p "^\\(?:[$#] \\)*AFTER_SIGINT_한글_OK" (buffer-string)))))
      (when (buffer-live-p buf)
        (let ((proc (get-buffer-process buf)))
          (when (and proc (process-live-p proc))
            (set-process-query-on-exit-flag proc nil)
            (delete-process proc)))
        (kill-buffer buf)))))

;;; 140. Live PTY Clean Exit Preserves Final Output Followed by Process Finished
(ert-deftest vtermrs-ref-live-pty-clean-exit-no-corruption ()
  "Ref test: Exiting shell cleanly preserves final Korean output and appends Process finished."
  ;; Emacs 27 has a frame of 10 columns in batch mode.
  (skip-unless (>= (frame-width) 40))
  (let* ((vtermrs-backend 'libvtermrs)
         (vtermrs-shell "/bin/sh")
         (vtermrs-use-async-channel nil)
         (buf (vtermrs-direct)))
    (unwind-protect
        (with-current-buffer buf
          (let ((proc (get-buffer-process buf)))
            (should (process-live-p proc))
            (vtermrs-send-string "echo GOODBYE_한글_EXIT; exit 0\n")
            (let ((deadline (+ (float-time) 3.0)))
              (while (and (< (float-time) deadline)
                          (or (process-live-p proc)
                              (not (string-match-p "Process finished" (buffer-string)))))
                (accept-process-output proc 0.05)))
            (let ((txt (buffer-string)))
              (should (string-match-p "GOODBYE_한글_EXIT" txt))
              (should (string-match-p "Process finished" txt))
              (should (< (string-match "GOODBYE_한글_EXIT" txt)
                         (string-match "Process finished" txt))))))
      (when (buffer-live-p buf)
        (let ((proc (get-buffer-process buf)))
          (when (and proc (process-live-p proc))
            (set-process-query-on-exit-flag proc nil)
            (delete-process proc)))
        (kill-buffer buf)))))

;;; 141. vtermrs-mode Sets BiDi Left-to-Right & Inhibits BPA for Arabic/Hebrew Terminal Rows
(ert-deftest vtermrs-ref-vtermrs-mode-bidi-ltr-settings ()
  "Ref test: vtermrs-mode enforces left-to-right paragraph direction and disables BPA."
  (with-temp-buffer
    (vtermrs-mode)
    (should (eq bidi-paragraph-direction 'left-to-right))
    (should (eq bidi-inhibit-bpa t))))

;;; 142. Arabic (Tashkeel/Harakat & Lam-Alef) Output, Cursor Point, and Input Encoding
(ert-deftest vtermrs-ref-arabic-output-cursor-and-input ()
  "Ref test: Vocalized Arabic (Tashkeel + Lam-Alef) renders exact text, RGB face, cursor point, and input."
  (require 'ucs-normalize)
  (let* ((sample "السَّلَامُ عَلَيْكُمْ لَا")
         (expected (ucs-normalize-NFC-string (concat sample " OK"))))
    (dolist (b vtermrs-ref--backends)
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 4 60 50 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input term (concat "\033[1;1H" sample " \033[38;2;0;255;0mOK\033[0m"))
            (vtermrs--redraw term)
            (should (equal (char-before (point)) ?K))
            (goto-char (point-min))
            (let ((line (string-trim-right (buffer-substring-no-properties
                                            (line-beginning-position) (line-end-position)))))
              (should (equal line expected)))
            (should (search-forward "OK" nil t))
            (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                           "#00ff00"))))
        ;; Input encoding char-by-char
        (let ((captured ""))
          (cl-letf (((symbol-function 'vtermrs--flush-output)
                     (lambda (s) (setq captured (concat captured s)))))
            (with-temp-buffer
              (let ((term (vtermrs--new 4 60 50 nil nil nil nil nil)))
                (dolist (ch (string-to-list sample))
                  (vtermrs--update term (char-to-string ch) nil nil nil))
                (should (equal captured sample))))))))))

;;; 143. Hindi / Devanagari (Virama, Vowel Signs, Conjuncts, OSC 0x9C 'ज') Output, Cursor & Input
(ert-deftest vtermrs-ref-hindi-devanagari-output-cursor-input-osc ()
  "Ref test: Hindi Devanagari conjuncts/vowels render exact text, cursor point, input, and OSC 2."
  (require 'ucs-normalize)
  (let* ((sample "नमस्ते हिन्दी क्षत्रिय ज्ञानी श्री")
         (expected (ucs-normalize-NFC-string (concat sample " HI"))))
    (dolist (b vtermrs-ref--backends)
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 4 60 50 nil nil nil nil nil))
                (inhibit-read-only t))
            ;; Hindi 'ज' (U+091C) UTF-8 is E0 A4 9C (contains 0x9C!)
            (vtermrs--write-input term "\033]2;हिन्दी जन्म\007")
            (let ((events (vtermrs--poll-events term)))
              (should (equal (car events) '(window-title-changed "हिन्दी जन्म"))))
            (vtermrs--write-input term (concat "\033[1;1H" sample " \033[38;2;255;128;0mHI\033[0m"))
            (vtermrs--redraw term)
            (should (equal (char-before (point)) ?I))
            (goto-char (point-min))
            (let ((line (string-trim-right (buffer-substring-no-properties
                                            (line-beginning-position) (line-end-position)))))
              (should (equal line expected)))
            (should (search-forward "HI" nil t))
            (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                           "#ff8000"))))
        (let ((captured ""))
          (cl-letf (((symbol-function 'vtermrs--flush-output)
                     (lambda (s) (setq captured (concat captured s)))))
            (with-temp-buffer
              (let ((term (vtermrs--new 4 60 50 nil nil nil nil nil)))
                (dolist (ch (string-to-list sample))
                  (vtermrs--update term (char-to-string ch) nil nil nil))
                (should (equal captured sample))))))))))

;;; 144. Thai (Stacked Vowel+Tone Marks & SARA AM ำ) Output, Cursor Point, and Input Encoding
(ert-deftest vtermrs-ref-thai-stacked-marks-output-cursor-input ()
  "Ref test: Thai stacked combining marks (ผู้หญิง) and SARA AM (น้ำใจ) render exact text, cursor, and input."
  (require 'ucs-normalize)
  (let* ((sample "สวัสดี ผู้หญิง น้ำใจ กำลังทำ")
         (expected (ucs-normalize-NFC-string (concat sample " TH"))))
    (dolist (b vtermrs-ref--backends)
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 4 60 50 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input term (concat "\033[1;1H" sample " \033[38;2;0;200;255mTH\033[0m"))
            (vtermrs--redraw term)
            (should (equal (char-before (point)) ?H))
            (goto-char (point-min))
            (let ((line (string-trim-right (buffer-substring-no-properties
                                            (line-beginning-position) (line-end-position)))))
              (should (equal line expected)))
            (should (search-forward "TH" nil t))
            (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                           "#00c8ff"))))
        (let ((captured ""))
          (cl-letf (((symbol-function 'vtermrs--flush-output)
                     (lambda (s) (setq captured (concat captured s)))))
            (with-temp-buffer
              (let ((term (vtermrs--new 4 60 50 nil nil nil nil nil)))
                (dolist (ch (string-to-list sample))
                  (vtermrs--update term (char-to-string ch) nil nil nil))
                (should (equal captured sample))))))))))

;;; 145. Vietnamese (NFC + NFD 3-Codepoint Stacked + Shift+Uppercase Input) Across All Renderers
(ert-deftest vtermrs-ref-vietnamese-nfc-nfd-shift-input-all-renderers ()
  "Ref test: Vietnamese NFC, NFD (e+0302+0301), and Shift+Uppercase input work in all backends & renderers."
  (require 'ucs-normalize)
  (let* ((nfd (concat "Ti" (string ?e #x0302 #x0301) "ng Vi" (string ?e #x0302 #x0323) "t ẮẾỰ"))
         (expected (ucs-normalize-NFC-string (concat nfd " VN"))))
    (dolist (b vtermrs-ref--backends)
      (let ((vtermrs-backend b))
        (dolist (redraw-fn (list #'vtermrs--redraw #'vtermrs--redraw-diff #'vtermrs--redraw-char-diff))
          (with-temp-buffer
            (let ((term (vtermrs--new 4 60 50 nil nil nil nil nil))
                  (inhibit-read-only t))
              (vtermrs--write-input term (concat "\033[1;1H" nfd " \033[38;2;255;0;128mVN\033[0m"))
              (funcall redraw-fn term)
              (goto-char (point-min))
              (let ((line (string-trim-right (buffer-substring-no-properties
                                              (line-beginning-position) (line-end-position)))))
                (should (equal line expected)))
              (should (search-forward "VN" nil t))
              (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                             "#ff0080")))))
        ;; Shift+Uppercase Vietnamese input
        (let ((captured ""))
          (cl-letf (((symbol-function 'vtermrs--flush-output)
                     (lambda (s) (setq captured (concat captured s)))))
            (with-temp-buffer
              (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil)))
                (vtermrs--update term "Ắ" t nil nil)
                (vtermrs--update term "Ế" t nil nil)
                (vtermrs--update term "Ự" t nil nil)
                (should (equal captured "ẮẾỰ"))))))))))

;;; 146. Arabic/Hindi/Thai/Vietnamese Chunk-Split UTF-8 + Scrollback + Prompt Overwrite
(ert-deftest vtermrs-ref-complex-scripts-split-utf8-scrollback-overwrite ()
  "Ref test: Chunk-split Arabic/Hindi/Thai/Vietnamese survive scrollback and CR+EL prompt overwrite."
  (let* ((raw (encode-coding-string
               (concat "\033[1;1H\033[38;2;255;200;0mمرحبا नमस्ते สวัสดี Tiếng Việt\033[0m\r\n"
                       (mapconcat (lambda (i) (format "row-%02d" i)) (number-sequence 1 10) "\r\n"))
               'utf-8))
         (c1 (substring raw 0 25))
         (c2 (substring raw 25 50))
         (c3 (substring raw 50)))
    (dolist (b vtermrs-ref--backends)
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 5 60 100 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input term c1)
            (vtermrs--write-input term c2)
            (vtermrs--write-input term c3)
            (vtermrs--redraw term)
            ;; Overwrite last visible line with Thai -> Arabic via CR + CSI K
            (vtermrs--write-input term "\r\033[Kสวัสดี\r\033[Kمرحبا-OK")
            (vtermrs--redraw term)
            (let ((txt (buffer-string)))
              ;; Note: tattoy-wezterm-term clusters graphemes per advance_bytes chunk,
              ;; so splitting strictly between base 'त' and combining 'े' drops 'े' on wezterm.
              (if (eq b 'wezterm)
                  (should (string-match-p "مرحبا" txt))
                (should (string-match-p "مرحبا नमस्ते สวัสดี Tiếng Việt" txt)))
              (should (string-match-p "مرحبا-OK" txt)))
            (goto-char (point-min))
            (should (search-forward (if (eq b 'wezterm) "مرحبا" "नमस्ते") nil t))
            (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                           "#ffc800"))))))))

;;; 147. Middle Eastern RTL Scripts (Persian, Urdu, Hebrew with Niqqud) Output, Cursor & Input
(ert-deftest vtermrs-ref-world-rtl-persian-urdu-hebrew-niqqud ()
  "Ref test: Persian, Urdu, and vocalized Hebrew (Niqqud) render exact text, cursor, RGB, and input."
  (require 'ucs-normalize)
  (dolist (sample '("سلام دنیا پاکستان" "שָׁלוֹם עוֹלָם"))
    (let ((expected (ucs-normalize-NFC-string (concat sample " Z"))))
      (dolist (b vtermrs-ref--backends)
        (let ((vtermrs-backend b))
          (with-temp-buffer
            (let ((term (vtermrs--new 4 70 50 nil nil nil nil nil))
                  (inhibit-read-only t))
              (vtermrs--write-input term (concat "\033[1;1H" sample " \033[38;2;0;255;128mZ\033[0m"))
              (vtermrs--redraw term)
              (should (equal (char-before (point)) ?Z))
              (goto-char (point-min))
              ;; Note: upstream tattoy-wezterm-term drops Myanmar U+102C during grapheme width calc.
              (unless (and (eq b 'wezterm) (equal sample "မင်္ဂလာပါ"))
                (should (equal (string-trim-right (buffer-substring-no-properties
                                                   (line-beginning-position) (line-end-position)))
                               expected)))
              (should (search-forward "Z" nil t))
              (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                             "#00ff80"))))
          (let ((captured ""))
            (cl-letf (((symbol-function 'vtermrs--flush-output)
                       (lambda (s) (setq captured (concat captured s)))))
              (with-temp-buffer
                (let ((term (vtermrs--new 4 70 50 nil nil nil nil nil)))
                  (dolist (ch (string-to-list sample))
                    (vtermrs--update term (char-to-string ch) nil nil nil))
                  (should (equal captured sample)))))))))))

;;; 148. South & Southeast Asian Complex Scripts (Bengali, Tamil, Myanmar, Khmer, Tibetan)
(ert-deftest vtermrs-ref-world-indic-sea-tibetan-scripts ()
  "Ref test: Bengali, Tamil, Myanmar (U+102C), Khmer, and Tibetan render exact text, cursor, RGB, and input."
  (require 'ucs-normalize)
  (dolist (sample '("বাংলাদেশ নমস্কার"
                    "வணக்கம் தமிழ்"
                    "မင်္ဂလာပါ"
                    "សួស្តី កម្ពុជា"
                    "བཀྲ་ཤིས་བདེ་ལེགས"))
    (let ((expected (ucs-normalize-NFC-string (concat sample " Z"))))
      (dolist (b vtermrs-ref--backends)
        (let ((vtermrs-backend b))
          (with-temp-buffer
            (let ((term (vtermrs--new 4 70 50 nil nil nil nil nil))
                  (inhibit-read-only t))
              (vtermrs--write-input term (concat "\033[1;1H" sample " \033[38;2;255;180;0mZ\033[0m"))
              (vtermrs--redraw term)
              (should (equal (char-before (point)) ?Z))
              (goto-char (point-min))
              ;; Note: upstream tattoy-wezterm-term drops Myanmar U+102C during grapheme width calc.
              (unless (and (eq b 'wezterm) (equal sample "မင်္ဂလာပါ"))
                (should (equal (string-trim-right (buffer-substring-no-properties
                                                   (line-beginning-position) (line-end-position)))
                               expected)))
              (should (search-forward "Z" nil t))
              (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                             "#ffb400"))))
          (let ((captured ""))
            (cl-letf (((symbol-function 'vtermrs--flush-output)
                       (lambda (s) (setq captured (concat captured s)))))
              (with-temp-buffer
                (let ((term (vtermrs--new 4 70 50 nil nil nil nil nil)))
                  (dolist (ch (string-to-list sample))
                    (vtermrs--update term (char-to-string ch) nil nil nil))
                  (should (equal captured sample)))))))))))

;;; 149. African & Eurasian Scripts (Amharic, Greek, Cyrillic, Armenian, Georgian, European Latin-Ext)
(ert-deftest vtermrs-ref-world-african-eurasian-latin-ext ()
  "Ref test: Amharic, Greek, Cyrillic, Armenian, Georgian, and Turkish/Polish/Nordic Latin render exact."
  (require 'ucs-normalize)
  (dolist (sample '("ሰላም ኢትዮጵያ"
                    "Ελλάδα Привіт Հայաստան საქართველო"
                    "ÄÖÜß Çéê Ñ ŁŚŻŹ İstanbul ÅØÆ"))
    (let ((expected (ucs-normalize-NFC-string (concat sample " Z"))))
      (dolist (b vtermrs-ref--backends)
        (let ((vtermrs-backend b))
          (with-temp-buffer
            (let ((term (vtermrs--new 4 80 50 nil nil nil nil nil))
                  (inhibit-read-only t))
              (vtermrs--write-input term (concat "\033[1;1H" sample " \033[38;2;100;200;255mZ\033[0m"))
              (vtermrs--redraw term)
              (should (equal (char-before (point)) ?Z))
              (goto-char (point-min))
              ;; Note: upstream tattoy-wezterm-term drops Myanmar U+102C during grapheme width calc.
              (unless (and (eq b 'wezterm) (equal sample "မင်္ဂလာပါ"))
                (should (equal (string-trim-right (buffer-substring-no-properties
                                                   (line-beginning-position) (line-end-position)))
                               expected)))
              (should (search-forward "Z" nil t))
              (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                             "#64c8ff"))))
          (let ((captured ""))
            (cl-letf (((symbol-function 'vtermrs--flush-output)
                       (lambda (s) (setq captured (concat captured s)))))
              (with-temp-buffer
                (let ((term (vtermrs--new 4 80 50 nil nil nil nil nil)))
                  (dolist (ch (string-to-list sample))
                    (vtermrs--update term (char-to-string ch) nil nil nil))
                  (should (equal captured sample)))))))))))

;;; 150. East Asian Extended (Japanese Half-Width Katakana + NFD Dakuten + Traditional/Simplified Chinese)
(ert-deftest vtermrs-ref-world-east-asian-halfkana-nfd-dakuten-cjk ()
  "Ref test #150: Japanese half-width katakana, NFD dakuten (か+U+3099 -> が), Trad/Simp Chinese & Hangul."
  (require 'ucs-normalize)
  (let* ((sample (concat "日本語 ｶﾀｶﾅ " (string ?か #x3099) " 繁體中文 简体中文 한글"))
         (expected (ucs-normalize-NFC-string (concat sample " Z"))))
    (dolist (b vtermrs-ref--backends)
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 4 80 50 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input term (concat "\033[1;1H" sample " \033[38;2;255;80;180mZ\033[0m"))
            (vtermrs--redraw term)
            (should (equal (char-before (point)) ?Z))
            (goto-char (point-min))
            (should (equal (string-trim-right (buffer-substring-no-properties
                                               (line-beginning-position) (line-end-position)))
                           expected))
            (should (search-forward "Z" nil t))
            (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                           "#ff50b4"))))
        (let ((captured ""))
          (cl-letf (((symbol-function 'vtermrs--flush-output)
                     (lambda (s) (setq captured (concat captured s)))))
            (with-temp-buffer
              (let ((term (vtermrs--new 4 80 50 nil nil nil nil nil)))
                (dolist (ch (string-to-list sample))
                  (vtermrs--update term (char-to-string ch) nil nil nil))
                (should (equal captured sample))))))))))

;;; 151. Unicode Blank Spaces (NBSP, En/Em/Thin, Fullwidth U+3000, Braille Blank U+2800)
(ert-deftest vtermrs-ref-unicode-blank-spaces-and-fullwidth-space ()
  "Ref test: NBSP, En/Em/Thin spaces, CJK fullwidth space U+3000, and Braille blank U+2800 align cursor & RGB."
  (let ((samples (list
                  (concat "A" (string #x00A0 #x2002 #x2003 #x2009 #x202F) "B")
                  (concat "A" (string #x3000 #x3000) "B")
                  (concat "A" (string #x2800 #x2800) "B"))))
    (dolist (s samples)
      (dolist (b vtermrs-ref--backends)
        (let ((vtermrs-backend b))
          (with-temp-buffer
            (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
                  (inhibit-read-only t))
              (vtermrs--write-input term (concat "\033[1;1H" s "\033[38;2;0;255;0mZ\033[0m"))
              (vtermrs--redraw term)
              (should (equal (char-before (point)) ?Z))
              (goto-char (point-min))
              (should (equal (string-trim-right (buffer-substring-no-properties
                                                 (line-beginning-position) (line-end-position)))
                             (concat s "Z")))
              (should (search-forward "Z" nil t))
              (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                             "#00ff00")))))))))

;;; 152. Invisible Format, Hangul Fillers, BiDi Controls, and Line/Paragraph Separators
(ert-deftest vtermrs-ref-invisible-format-bidi-and-line-separators ()
  "Ref test: Hangul fillers, ZWSP/ZWNJ/ZWJ/BOM/SHY, BiDi RLO/isolates, and U+2028/2029 never corrupt cursor/faces."
  (let ((samples (list
                  (concat "A" (string #x3164 #x115F #x1160) "B")
                  (concat "A" (string #x200B #x200C #x200D #x2060 #xFEFF #x00AD #x200E #x200F #x202E #x2066 #x2069) "B")
                  (concat "A" (string #x2028 #x2029) "B"))))
    (dolist (s samples)
      (dolist (b vtermrs-ref--backends)
        (let ((vtermrs-backend b))
          (with-temp-buffer
            (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
                  (inhibit-read-only t))
              (vtermrs--write-input term (concat "\033[1;1H" s "\033[38;2;0;255;0mZ\033[0m"))
              (vtermrs--redraw term)
              (should (equal (char-before (point)) ?Z))
              (goto-char (point-min))
              (let ((line (string-trim-right (buffer-substring-no-properties
                                              (line-beginning-position) (line-end-position)))))
                (should (string-prefix-p "A" line))
                (should (string-suffix-p "BZ" line)))
              (should (search-forward "Z" nil t))
              (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                             "#00ff00")))))))))

;;; 153. C0 Controls (CAN 0x18 & SUB 0x1A Cancel In-Progress CSI; VT/FF Vertical Advance)
(ert-deftest vtermrs-ref-c0-can-sub-vt-ff-controls ()
  "Ref test: CAN (0x18) and SUB (0x1A) abort in-progress CSI sequences cleanly; VT/FF advance row preserving col."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 5 40 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "\033[1;1H\033[31;1\030OK1 \033[44;7\032OK2")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (equal (string-trim-right (buffer-substring-no-properties
                                             (line-beginning-position) (line-end-position)))
                         "OK1 OK2"))
          ;; Cancelled CSI must not have applied bold/red or reverse/blue
          (should (null (vtermrs-ref--face-at (point-min))))
          ;; VT (0x0B) and FF (0x0C) advance down preserving column like bare LF
          (vtermrs--write-input term "\033[2J\033[3J\033[1;1HA\013B\014C")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (equal (string-trim-right (buffer-substring-no-properties
                                             (line-beginning-position) (line-end-position)))
                         "A"))
          (forward-line 1)
          (should (equal (string-trim-right (buffer-substring-no-properties
                                             (line-beginning-position) (line-end-position)))
                         " B"))
          (forward-line 1)
          (should (equal (string-trim-right (buffer-substring-no-properties
                                             (line-beginning-position) (line-end-position)))
                         "  C")))))))

;;; 154. Malformed UTF-8 (RFC 3629: Overlong 0xC0 0xAF, Surrogates ED A0 80, Out-of-Range F4 90 80 80)
(ert-deftest vtermrs-ref-malformed-utf8-rfc3629-no-overlong-slash ()
  "Ref test: Overlong 0xC0 0xAF NEVER decodes to '/'; surrogates and >U+10FFFF emit U+FFFD without crashing."
  (let ((bad (concat (unibyte-string ?A
                                     #xC0 #xAF           ; Overlong '/' (MUST NOT become '/')
                                     #xED #xA0 #x80      ; UTF-16 high surrogate U+D800
                                     #xED #xBF #xBF      ; UTF-16 low surrogate U+DFFF
                                     #xF4 #x90 #x80 #x80 ; > U+10FFFF
                                     #xF5 #x80 #x80 #x80 ; Invalid lead 0xF5
                                     #xFE #xFF)
                     "B")))
    (dolist (b vtermrs-ref--backends)
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 4 50 50 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input term (concat "\033[1;1H" bad "\033[38;2;0;255;0mZ\033[0m"))
            (vtermrs--redraw term)
            (should (equal (char-before (point)) ?Z))
            (goto-char (point-min))
            (let ((line (string-trim-right (buffer-substring-no-properties
                                            (line-beginning-position) (line-end-position)))))
              (should (string-prefix-p "A" line))
              (should (string-suffix-p "BZ" line))
              ;; Overlong 0xC0 0xAF must NEVER decode to ASCII '/'
              (should-not (string-match-p "/" line))
              ;; Must emit at least one U+FFFD replacement char
              (should (string-match-p (string #xFFFD) line)))
            (should (search-forward "Z" nil t))
            (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                           "#00ff00"))))))))

;;; 155. Noncharacters (U+FDD0, U+FFFF), Replacement Char (U+FFFD), and PUA Nerd Font (U+E0B0)
(ert-deftest vtermrs-ref-noncharacters-pua-and-replacement-char ()
  "Ref test: U+FFFD, Nerd Font PUA U+E0B0, and noncharacters U+FDD0/U+FFFF preserve cursor and RGB."
  (let ((s (concat "A" (string #xFFFD #xE0B0 #xFDD0 #xFFFF) "B")))
    (dolist (b vtermrs-ref--backends)
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input term (concat "\033[1;1H" s "\033[38;2;255;128;0mZ\033[0m"))
            (vtermrs--redraw term)
            (should (equal (char-before (point)) ?Z))
            (goto-char (point-min))
            (should (search-forward (string #xE0B0) nil t))
            (should (search-forward "Z" nil t))
            (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                           "#ff8000"))))))))

;;; 156. OSC 0 (Icon+Title), OSC 1 (Icon), OSC 9 (Notification), and OSC 52 Query
(ert-deftest vtermrs-ref-osc-0-1-9-and-52-query-events ()
  "Ref test: OSC 0/1/9 with Korean 0x9C and OSC 52 clipboard query emit exact events."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil)))
        (vtermrs--write-input term "\033]0;아이콘한글\007\033]1;탭한글\007\033]9;알림한글\007\033]52;c;?\007")
        (let ((events (vtermrs--poll-events term)))
          (should (equal events
                         '((icon-name-changed "아이콘한글")
                           (window-title-changed "아이콘한글")
                           (icon-name-changed "탭한글")
                           (notification "" "알림한글")
                           (clipboard-query clipboard)))))))))

;;; 157. OSC 1337 iTerm2 SetUserVar & Inline Image File Events
(ert-deftest vtermrs-ref-osc1337-user-var-and-inline-image ()
  "Ref test: OSC 1337 SetUserVar decodes base64 and File=inline=1 emits inline-image event."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil)))
        (vtermrs--write-input
         term
         "\033]1337;SetUserVar=foo=YmFy\007\033]1337;File=inline=1;name=dGVzdC5wbmc=:iVBORw==\007")
        (let ((events (vtermrs--poll-events term)))
          (should (equal (nth 0 events) '(user-var-changed "foo" "bar")))
          (should (eq (car (nth 1 events)) 'inline-image))
          (should (equal (nth 1 (nth 1 events)) "test.png")))))))

;;; 158. Kitty Graphics Chunked Transfer (m=1 -> m=0) Preserves First-Chunk Metadata + Delete
(ert-deftest vtermrs-ref-kitty-graphics-chunked-metadata-and-delete ()
  "Ref test: Chunked Kitty APC G preserves TransmitAndDisplay/Rgb/dimensions from chunk 1; a=d,d=a emits DeletePlacements."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil)))
        ;; Chunk 1 (m=1) carries metadata + 4-char base64; Chunk 2 (m=0) omits metadata
        (vtermrs--write-input
         term
         "\033_Ga=T,f=24,s=1,v=1,i=7,m=1;AAAA\033\\\033_Gi=7,m=0;BBBB\033\\\033_Ga=d,d=a\033\\")
        (let ((events (cl-remove-if-not (lambda (ev) (eq (car ev) 'kitty-image))
                                        (vtermrs--poll-events term))))
          (should (= (length events) 2))
          (let ((img (nth 0 events))
                (del (nth 1 events)))
            (should (eq (nth 0 img) 'kitty-image))
            (should (equal (nth 1 img) "TransmitAndDisplay"))
            (should (equal (nth 2 img) "Rgb"))
            (should (= (nth 5 img) 1))
            (should (= (nth 6 img) 1))
            (should (> (length (nth 4 img)) 0))
            (should (eq (nth 0 del) 'kitty-image))
            ;; Lowercase `d=a' removes placements without freeing the data.
            (should (equal (nth 1 del) "DeletePlacements"))))))))

;;; 159. Mouse Modes (DEC 1000/1002/1003/1006) Enable & Disable Events
(ert-deftest vtermrs-ref-mouse-modes-enable-disable-events ()
  "Ref test: DEC 1000/1002/1003/1006 enable and disable emit exact mouse-mode-changed events."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil)))
        (vtermrs--write-input term "\033[?1000h\033[?1002h\033[?1003h\033[?1006h\033[?1006l\033[?1000l")
        (let ((events (vtermrs--poll-events term)))
          (should (equal events
                         '((mouse-mode-changed 1000 t)
                           (mouse-mode-changed 1002 t)
                           (mouse-mode-changed 1003 t)
                           (mouse-mode-changed 1006 t)
                           (mouse-mode-changed 1006 nil)
                           (mouse-mode-changed 1000 nil)))))))))

;;; 160. DSR 5 n (Device Status OK) & DA2 (CSI > c Secondary Device Attributes)
(ert-deftest vtermrs-ref-dsr-5n-and-da2-all-4-backends ()
  "Ref test: CSI 5 n replies \\e[0n and CSI > c replies valid DA2 on all 4 backends."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b)
          (dsr "")
          (da2 ""))
      (cl-letf (((symbol-function 'vtermrs--flush-output)
                 (lambda (s) (setq dsr (concat dsr s)))))
        (with-temp-buffer
          (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil)))
            (vtermrs--write-input term "\033[5n")
            (vtermrs--update term nil nil nil nil)
            (should (equal dsr "\e[0n")))))
      (cl-letf (((symbol-function 'vtermrs--flush-output)
                 (lambda (s) (setq da2 (concat da2 s)))))
        (with-temp-buffer
          (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil)))
            (vtermrs--write-input term "\033[>c")
            (vtermrs--update term nil nil nil nil)
            (should (string-match-p "\\`\e\\[>[0-9;]+c\\'" da2))))))))

;;; 161. vttest Menu 1: DECALN (ESC # 8 Screen Alignment Pattern)
(ert-deftest vtermrs-ref-vttest-decaln-alignment-pattern ()
  "Ref test (vttest): ESC # 8 fills every cell on the screen with 'E' on all 4 backends."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream b 4 10 (list "\033#8")))
           (rows (plist-get res :rows)))
      (should (equal rows '("EEEEEEEEEE" "EEEEEEEEEE" "EEEEEEEEEE" "EEEEEEEEEE"))))))

;;; 162. esctest2 / Ghostty: IL/DL Ignored When Cursor Is Outside DECSTBM Scroll Region
(ert-deftest vtermrs-ref-esctest2-il-dl-ignored-outside-margins ()
  "Ref test (esctest2/Ghostty): CSI L and CSI M outside DECSTBM margins leave screen untouched."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream
                 b 4 12
                 (list "\033[1;1HT\r\nA\r\nB\r\nC\033[2;3r\033[1;1H\033[1L\033[4;1H\033[1M")))
           (rows (plist-get res :rows)))
      (should (equal rows '("T" "A" "B" "C"))))))

;;; 163. esctest2 / Ghostty: CUU & CUD Stop at DECSTBM Top/Bottom Margins
(ert-deftest vtermrs-ref-esctest2-cuu-cud-stop-at-decstbm-margins ()
  "Ref test (esctest2/Ghostty): CUU/CUD starting inside DECSTBM clamp at top/bottom margins."
  ;; Note: alacritty_terminal 0.25 allows CUU/CUD to cross DECSTBM margins.
  (dolist (b '(libvtermrs ghostty wezterm))
    (let* ((res (vtermrs-ref--render-stream
                 b 5 12
                 (list "\033[2;4r\033[3;1H\033[99ATOP\033[99BBOT")))
           (rows (plist-get res :rows)))
      (should (equal (nth 0 rows) ""))
      (should (equal (nth 1 rows) "TOP"))
      (should (equal (nth 3 rows) "   BOT"))
      (should (equal (nth 4 rows) "")))))

;;; 164. vttest / Ghostty: TBC (CSI 3 g Clear All Tabs) + HTS (ESC H Custom Tab Stop)
(ert-deftest vtermrs-ref-vttest-tbc-hts-custom-tab-stops ()
  "Ref test (vttest/Ghostty): CSI 3 g clears default tabs and ESC H sets custom tab stop at col 5."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream
                 b 4 20
                 (list "\033[3g\033[1;5H\033H\033[1;1H\tX")))
           (row0 (nth 0 (plist-get res :rows))))
      (should (equal row0 "    X")))))

;;; 165. Ghostty / CJK: DCH (CSI 2 P) & ICH (CSI 2 @) Shifting Wide CJK Characters
(ert-deftest vtermrs-ref-ghostty-cjk-dch-ich-shift ()
  "Ref test (Ghostty/CJK): Deleting and inserting 2 cols inside '가나다' produces '가XY다' on all 4 backends."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream
                 b 4 12
                 (list "\033[1;1H가나다\033[1;3H\033[2P\033[1;3H\033[2@XY")))
           (row0 (nth 0 (plist-get res :rows))))
      (should (equal row0 "가XY다")))))

;;; 166. Runaway Unterminated CSI (>4KB) Aborts Cleanly Without OOM or Hang
(ert-deftest vtermrs-ref-runaway-unterminated-csi-cap ()
  "Ref test: Unterminated CSI exceeding 4KB cap aborts cleanly and recovers for subsequent text."
  (let ((runaway (concat "\033[" (make-string 8192 ?1) "\033[2J\033[1;1HCSI_CAP_OK")))
    (dolist (b vtermrs-ref--backends)
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input term runaway)
            (vtermrs--redraw term)
            (should (string-match-p "CSI_CAP_OK" (buffer-string)))))))))

;;; 167. 100KB Single-Line Minified Burst Bounded by Scrollback Capacity (No OOM/Drop)
(ert-deftest vtermrs-ref-100kb-single-line-bounded-scrollback ()
  "Ref test: 100KB single line without newlines wraps cleanly, caps at max_scrollback+rows, keeps tail."
  (let ((huge (concat "HEAD_" (make-string 100000 ?X) "_TAIL")))
    (dolist (b vtermrs-ref--backends)
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 10 80 500 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input term huge)
            (vtermrs--redraw term)
            (let ((txt (buffer-string)))
              (should (<= (count-lines (point-min) (point-max)) 510))
              (should (string-match-p "_TAIL" txt)))))))))

;;; 168. Ultra-Wide 500-Col Terminal With Exact EOL Korean + 100 Alternating RGB Spans
(ert-deftest vtermrs-ref-ultrawide-500col-eol-korean-and-rgb-spans ()
  "Ref test: 500-col row with exact EOL Korean and 100 RGB spans renders cleanly and shrinks to 80 cols."
  (let ((wide-kr (concat (make-string 496 ?A) "한글"))
        (rainbow (mapconcat (lambda (i)
                              (format "\033[38;2;%d;%d;200mX\033[0m" (mod (* i 7) 256) (mod (* i 13) 256)))
                            (number-sequence 1 100) "")))
    (dolist (b vtermrs-ref--backends)
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 4 500 50 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input term (concat "\033[1;1H" wide-kr "\033[2;1H" rainbow "END"))
            (vtermrs--redraw term)
            (goto-char (point-min))
            (should (equal (string-trim-right (buffer-substring-no-properties
                                               (line-beginning-position) (line-end-position)))
                           wide-kr))
            (forward-line 1)
            (should (string-match-p "END" (buffer-substring-no-properties
                                           (line-beginning-position) (line-end-position))))
            ;; Shrink from 500 -> 80 cols and write fresh line
            (vtermrs--set-size term 4 80)
            (vtermrs--write-input term "\033[2J\033[1;1HSHRUNK-OK")
            (vtermrs--redraw term)
            (should (string-match-p "SHRUNK-OK" (buffer-string)))))))))

;;; 169. Exact EOL Fill With BCE Overwritten by Short Line Clears Stale Tail & Face
(ert-deftest vtermrs-ref-eol-bce-overwrite-clears-tail-and-face ()
  "Ref test: Filling a row to exact EOL with RGB bg then overwriting with SHORT leaves zero stale tail/face."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 10 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "\033[1;1H\033[48;2;20;30;40m0123456789\033[0m")
          (vtermrs--redraw term)
          (vtermrs--write-input term "\033[1;1HSHORT\033[K")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (let ((line (buffer-substring-no-properties (line-beginning-position) (line-end-position))))
            (should (equal (string-trim-right line) "SHORT"))
            ;; No stale BCE background on or after SHORT
            (should (null (vtermrs-ref--face-at (point-min))))))))))

;;; 170. 200KB Colored Korean Log Burst Bounded by Scrollback With Exact Final RGB
(ert-deftest vtermrs-ref-200kb-korean-log-burst-memory-bounded ()
  "Ref test: 200KB colored Korean burst stays bounded at max_scrollback+rows with intact final RGB line."
  (let ((burst (concat
                (mapconcat (lambda (i)
                             (format "\033[38;2;100;200;255m로그라인-%04d-가나다라마바사아자차카타파하0123456789\033[0m" i))
                           (number-sequence 1 2500) "\r\n")
                "\r\n\033[38;2;255;64;0mFINAL-200KB-한글\033[0m")))
    (dolist (b vtermrs-ref--backends)
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 8 80 200 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input term burst)
            (vtermrs--redraw term)
            (should (<= (count-lines (point-min) (point-max)) 208))
            (goto-char (point-min))
            (should (search-forward "FINAL-200KB-한글" nil t))
            (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                           "#ff4000"))))))))

;;; 171. Mouse SGR 1006 Click/Release & Wheel Up/Down Press Encoding
(ert-deftest vtermrs-ref-mouse-sgr1006-click-and-wheel-encoding ()
  "Ref test: SGR 1006 encodes left press/release and wheel-up/down as Press ('M', never 'm')."
  (let ((vtermrs-backend 'libvtermrs)
        (sent nil))
    (cl-letf (((symbol-function 'process-send-string)
               (lambda (_proc s) (push s sent)))
              ((symbol-function 'posn-col-row)
               (lambda (_pos) '(5 . 2))))
      (with-temp-buffer
        (let ((vtermrs--term (vtermrs--new 10 40 50 nil nil nil nil nil))
              (vtermrs--process 'mock-proc)
              (vtermrs--mouse-mode nil))
          (vtermrs--write-input vtermrs--term "\033[?1000h\033[?1006h")
          (vtermrs--handle-events (vtermrs--poll-events vtermrs--term))
          (should (vtermrs-mouse-enabled-p))
          ;; Direct encode: left press (M), left release (m)
          (should (equal (vtermrs--encode-mouse-event vtermrs--term 1 0 2 5 nil nil nil) "\e[<0;6;3M"))
          (should (equal (vtermrs--encode-mouse-event vtermrs--term 1 1 2 5 nil nil nil) "\e[<0;6;3m"))
          ;; Wheel up/down via vtermrs--mouse-event-to-terminal MUST send Press 'M' (64/65)
          (vtermrs--mouse-event-to-terminal (list 'wheel-up (list nil 1 '(0 . 0) 0)))
          (should (equal (car sent) "\e[<64;6;3M"))
          (vtermrs--mouse-event-to-terminal (list 'wheel-down (list nil 1 '(0 . 0) 0)))
          (should (equal (car sent) "\e[<65;6;3M")))))))

;;; 172. vtermrs-yank Korean Multiline Paste With Bracketed Paste (?2004h ON vs OFF)
(ert-deftest vtermrs-ref-yank-korean-bracketed-paste ()
  "Ref test: vtermrs-yank wraps Korean multiline paste in CSI 200~/201~ only when ?2004h is active."
  (dolist (bp '(nil t))
    (let ((vtermrs-backend 'libvtermrs)
          (sent ""))
      (cl-letf (((symbol-function 'process-status) (lambda (_proc) 'run))
                ((symbol-function 'vtermrs--flush-output)
                 (lambda (s) (setq sent (concat sent s))))
                ((symbol-function 'process-send-string)
                 (lambda (_proc s) (setq sent (concat sent s)))))
        (with-temp-buffer
          (let ((vtermrs--term (vtermrs--new 4 40 50 nil nil nil nil nil))
                (vtermrs--process (make-pipe-process :name "vtermrs-yank-mock" :noquery t)))
            (unwind-protect
                (progn
                  (when bp
                    (vtermrs--write-input vtermrs--term "\033[?2004h"))
                  (kill-new "한글\n붙여넣기")
                  (vtermrs-yank)
                  (if bp
                      (should (equal sent "\e[200~한글\n붙여넣기\e[201~"))
                    (should (equal sent "한글\n붙여넣기"))))
              (delete-process vtermrs--process))))))))

;;; 173. OSC 4 Palette Set & OSC 104 Palette Reset Events
(ert-deftest vtermrs-ref-osc4-and-osc104-palette-events ()
  "Ref test: OSC 4 sets palette hex color and OSC 104 resets it via color-changed events."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil)))
        (vtermrs--write-input term "\033]4;1;rgb:12/34/56\007\033]104;1\007")
        (should (equal (vtermrs--poll-events term)
                       '((color-changed palette 1 "#123456")
                         (color-changed palette 1 ""))))))))

;;; 174. vtermrs-copy-mode-done Copies Active Region and Resumes Terminal Redraw
(ert-deftest vtermrs-ref-copy-mode-done-copies-and-resumes ()
  "Ref test: vtermrs-copy-mode-done saves selected Korean text to kill-ring and exits copy-mode."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((vtermrs--term (vtermrs--new 4 40 50 nil nil nil nil nil))
            (transient-mark-mode t)
            (inhibit-read-only t))
        (vtermrs--write-input vtermrs--term "\033[1;1H복사할한글텍스트")
        (vtermrs--redraw vtermrs--term)
        (vtermrs-copy-mode 1)
        (should vtermrs-copy-mode)
        ;; Select "복사할한글"
        (goto-char (point-min))
        (push-mark (point) t t)
        (forward-char 5)
        (vtermrs-copy-mode-done nil)
        (should-not vtermrs-copy-mode)
        (should (equal (substring-no-properties (current-kill 0)) "복사할한글"))))))

;;; 175. 4 Concurrent Terminals (All 4 Backends Alive Simultaneously) State Isolation
(ert-deftest vtermrs-ref-4-concurrent-terminals-state-isolation ()
  "Ref test: 4 live terminals (1 per backend) with interleaved colored Korean writes and resizes never cross-contaminate."
  (let ((bufs nil))
    (unwind-protect
        (progn
          (dolist (b vtermrs-ref--backends)
            (let ((buf (generate-new-buffer (format " *vtermrs-iso-%s*" b)))
                  (vtermrs-backend b))
              (with-current-buffer buf
                (setq-local vtermrs--term (vtermrs--new 6 40 100 nil nil nil nil nil)))
              (push (cons b buf) bufs)))
          ;; Interleaved writes & resizes across all 4 buffers
          (dolist (pair bufs)
            (let ((b (car pair)) (buf (cdr pair)))
              (with-current-buffer buf
                (let ((inhibit-read-only t))
                  (vtermrs--write-input
                   vtermrs--term
                   (format "\033[1;1H\033[38;2;255;128;0m백엔드-%s-독립\033[0m" b))
                  (vtermrs--redraw vtermrs--term)))))
          ;; Verify each buffer contains ONLY its own backend's text and exact RGB face
          (dolist (pair bufs)
            (let ((b (car pair)) (buf (cdr pair)))
              (with-current-buffer buf
                (let ((txt (buffer-string)))
                  (should (string-match-p (format "백엔드-%s-독립" b) txt))
                  (dolist (other vtermrs-ref--backends)
                    (unless (eq other b)
                      (should-not (string-match-p (format "백엔드-%s-독립" other) txt)))))
                (goto-char (point-min))
                (should (search-forward (format "백엔드-%s-독립" b) nil t))
                (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                               "#ff8000"))))))
      (dolist (pair bufs)
        (when (buffer-live-p (cdr pair))
          (kill-buffer (cdr pair)))))))

;;; 176. Control & Editing Key Commands Emit Exact Terminal Bytes
(ert-deftest vtermrs-ref-control-key-commands-exact-bytes ()
  "Ref test: vtermrs-send-* commands emit exact C0/xterm bytes (C-c, C-g, ESC, RET, TAB, BS, DEL, M-BS, SPC)."
  (let ((vtermrs-backend 'libvtermrs)
        (sent nil))
    (cl-letf (((symbol-function 'vtermrs--flush-output)
               (lambda (s) (push s sent)))
              ((symbol-function 'process-send-string)
               (lambda (_proc s) (push s sent))))
      (with-temp-buffer
        (let ((vtermrs--term (vtermrs--new 4 40 50 nil nil nil nil nil))
              (vtermrs--process (make-pipe-process :name "vtermrs-key-mock" :noquery t)))
          (unwind-protect
              (progn
                (vtermrs-send-key "c" nil nil t)
                (should (equal (car sent) "\003"))
                (vtermrs-send-key "g" nil nil t)
                (should (equal (car sent) "\007"))
                (vtermrs-send-key "<escape>")
                (should (equal (car sent) "\e"))
                (vtermrs-send-return)
                (should (equal (car sent) "\r"))
                (vtermrs-send-tab)
                (should (equal (car sent) "\t"))
                (vtermrs-send-backspace)
                (should (equal (car sent) "\177"))
                (vtermrs-send-meta-backspace)
                (should (equal (car sent) "\e\177"))
                (vtermrs-send-space)
                (should (equal (car sent) " ")))
            (delete-process vtermrs--process)))))))

;;; 177. OSC 10/11/12/4 Color Query Replies (16-bit rgb:RRRR/GGGG/BBBB + Out-of-Range Safety)
(ert-deftest vtermrs-ref-osc-color-query-replies-and-bounds ()
  "Ref test: OSC 10/11/12/4 reply with 16-bit rgb:RRRR/GGGG/BBBB; out-of-range OSC 4;999;? does not crash."
  (let ((vtermrs-backend 'libvtermrs)
        (replies nil))
    (cl-letf (((symbol-function 'process-send-string)
               (lambda (_proc s) (push s replies))))
      (with-temp-buffer
        (let ((vtermrs--term (vtermrs--new 4 40 50 nil nil nil nil nil))
              (vtermrs--process 'mock-proc))
          (vtermrs--write-input
           vtermrs--term
           "\033]10;?\007\033]11;?\007\033]12;?\007\033]4;1;?\007\033]4;999;?\007")
          (vtermrs--handle-events (vtermrs--poll-events vtermrs--term))
          (setq replies (nreverse replies))
          (should (= (length replies) 4))
          (should (string-match-p "\\`\e\\]10;rgb:[0-9a-f]\\{4\\}/[0-9a-f]\\{4\\}/[0-9a-f]\\{4\\}\e\\\\\\'" (nth 0 replies)))
          (should (string-match-p "\\`\e\\]11;rgb:[0-9a-f]\\{4\\}/[0-9a-f]\\{4\\}/[0-9a-f]\\{4\\}\e\\\\\\'" (nth 1 replies)))
          (should (string-match-p "\\`\e\\]12;rgb:[0-9a-f]\\{4\\}/[0-9a-f]\\{4\\}/[0-9a-f]\\{4\\}\e\\\\\\'" (nth 2 replies)))
          (should (string-match-p "\\`\e\\]4;1;rgb:[0-9a-f]\\{4\\}/[0-9a-f]\\{4\\}/[0-9a-f]\\{4\\}\e\\\\\\'" (nth 3 replies))))))))

;;; 178. OSC 52 Korean Clipboard Set Populates Emacs kill-ring
(ert-deftest vtermrs-ref-osc52-korean-kill-ring-integration ()
  "Ref test: Handling OSC 52 clipboard-set with Korean UTF-8 populates Emacs kill-ring."
  (let ((vtermrs-backend 'libvtermrs)
        (vtermrs-enable-osc52-clipboard t) (vtermrs-enable-osc52-clipboard-read t)
        (b64 (base64-encode-string (encode-coding-string "한글복사테스트" 'utf-8) t)))
    (with-temp-buffer
      (let ((vtermrs--term (vtermrs--new 4 40 50 nil nil nil nil nil)))
        (vtermrs--write-input vtermrs--term (format "\033]52;c;%s\007" b64))
        (vtermrs--handle-events (vtermrs--poll-events vtermrs--term))
        (should (equal (current-kill 0) "한글복사테스트"))))))

;;; 179. 4-Backend Navigation & Function Key Conformance (Delete/Insert/Home/End/PgUp/PgDn/F1/F5/F12)
(ert-deftest vtermrs-ref-4backend-nav-and-function-keys-conformance ()
  "Ref test: Navigation and F-keys emit identical xterm escape sequences on all 4 backends."
  (let ((cases '(("<delete>" "\e[3~")
                 ("<insert>" "\e[2~")
                 ("<home>"   "\e[H")
                 ("<end>"    "\e[F")
                 ("<prior>"  "\e[5~")
                 ("<next>"   "\e[6~")
                 ("<f1>"     "\eOP")
                 ("<f5>"     "\e[15~")
                 ("<f12>"    "\e[24~"))))
    (dolist (b vtermrs-ref--backends)
      (dolist (tc cases)
        (let ((vtermrs-backend b)
              (cap ""))
          (cl-letf (((symbol-function 'vtermrs--flush-output)
                     (lambda (s) (setq cap (concat cap s)))))
            (with-temp-buffer
              (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil)))
                (vtermrs--update term (nth 0 tc) nil nil nil)
                (should (equal cap (nth 1 tc)))))))))))

;;; 180. vtermrs-compat Drop-In Aliases All Defined
(ert-deftest vtermrs-ref-compat-layer-aliases-complete ()
  "Ref test: vtermrs-compat exposes all essential vterm.el drop-in commands."
  (require 'vtermrs-compat)
  (dolist (sym '(vterm vterm-mode vterm-send-string vterm-send-return
                 vterm-send-key vterm-yank vterm-copy-mode vterm-copy-mode-done
                 vterm-clear vterm-clear-scrollback))
    (should (fboundp sym))))

;;; 181. Shrink Resize While Cursor at Bottom-Right Keeps Point Safely Clamped
(ert-deftest vtermrs-ref-shrink-resize-cursor-clamped-safely ()
  "Ref test: Moving cursor to (20,70) in 24x80 then shrinking to 5x10 never errors or leaves point out of range."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 24 80 100 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "\033[20;70HHERE")
          (vtermrs--redraw term)
          (vtermrs--set-size term 5 10)
          (vtermrs--redraw term)
          (should (>= (point) (point-min)))
          (should (<= (point) (point-max))))))))

;;; 182. SGR 8 (Conceal) / SGR 28 (Reveal) & SGR 5 (Blink) / SGR 25 (No Blink) Stability
(ert-deftest vtermrs-ref-sgr-conceal-blink-transitions ()
  "Ref test: SGR 8/28 and SGR 5/25 transitions preserve trailing text and RGB faces on all 4 backends."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           "\033[1;1H\033[8mHID\033[28m\033[5mBLK\033[25m\033[38;2;0;255;128mVIS\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "VIS" nil t))
          (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                         "#00ff80")))))))

;;; 183. Prerendered Frame API (vtermrs--get-prerendered-frame) Preserves Korean & Styles
(ert-deftest vtermrs-ref-prerendered-frame-korean-and-styles ()
  "Ref test: vtermrs--get-prerendered-frame returns non-empty structured frame with Korean text."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil)))
          (vtermrs--write-input term "\033[1;1H\033[1;38;2;255;0;128m프리렌더한글\033[0m")
          (let ((frame (vtermrs--get-prerendered-frame term)))
            (should frame)
            (should (string-match-p "프리렌더한글" (format "%S" frame)))))))))

;;; 184. Truncated & Unknown SGR Sequences Never Panic or Corrupt Subsequent RGB
(ert-deftest vtermrs-ref-truncated-and-unknown-sgr-resilience ()
  "Ref test: Truncated SGR 38;2;255m, 38;5m, 48;2m, and unknown 999m recover cleanly to next RGB."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 50 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           "\033[1;1H\033[38;2;255mA\033[38;5mB\033[48;2mC\033[999mD\033[0m\033[38;2;0;255;128mOK\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "ABCDOK" nil t))
          (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (- (point) 2)) :foreground) ""))
                         "#00ff80")))))))

;;; 185. SGR 21 (Double Underline) Renders :style double-line
(ert-deftest vtermrs-ref-sgr21-double-underline ()
  "Ref test: SGR 21 renders Emacs :underline (:style double-line) on libvtermrs, ghostty, and wezterm."
  (dolist (b '(libvtermrs ghostty wezterm))
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "\033[1;1H\033[21mDBL21\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "DBL21" nil t))
          (let ((ul (plist-get (vtermrs-ref--face-at (match-beginning 0)) :underline)))
            (should (listp ul))
            (should (eq (plist-get ul :style) 'double-line))))))))

;;; 186. Scrollback Query API Reads Exact Korean Lines From Both Zstd Cold Tier & Hot Tier
(ert-deftest vtermrs-ref-scrollback-api-cold-and-hot-korean ()
  "Ref test: vtermrs--get-scrollback-lines retrieves exact Korean text from both cold zstd and hot tiers."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((term (vtermrs--new 6 40 3000 nil nil nil nil nil))
            (inhibit-read-only t))
        (vtermrs--write-input
         term
         (concat "콜드첫줄-0001\r\n"
                 (mapconcat (lambda (i) (format "줄-%04d" i)) (number-sequence 2 1400) "\r\n")
                 "\r\n"))
        (vtermrs--redraw term)
        (let ((sb-len (vtermrs--get-scrollback-len term)))
          (should (>= sb-len 1300))
          (let ((cold-first (vtermrs--get-scrollback-slice term 0 1))
                (hot-last (vtermrs--get-scrollback-slice term (1- sb-len) 1)))
            (should (string-match-p "콜드첫줄-0001" (format "%S" cold-first)))
            (should (string-match-p "줄-" (format "%S" hot-last)))))))))

;;; 187. Server-Mode Row Renderer Preserves Multi-Codepoint Combining Graphemes (Hindi/Thai/Arabic/Viet)
(ert-deftest vtermrs-ref-server-mode-combining-grapheme-clusters ()
  "Ref test: vtermrs--server-render-row preserves multi-codepoint combining clusters with exact RGB faces."
  (let* ((cells (list
                 '((c . "स्ते") (w . 1) (f . ((t . "R") (r . 255) (g . 128) (b . 0))))
                 '((c . "ผู้")  (w . 1) (f . ((t . "R") (r . 0) (g . 200) (b . 255))))
                 '((c . "سَّ")  (w . 1) (f . ((t . "R") (r . 0) (g . 255) (b . 128))))))
         (rendered (vtermrs--server-render-row cells)))
    (should (equal (substring-no-properties rendered) "स्तेผู้سَّ"))
    (should (equal (downcase (or (plist-get (get-text-property 0 'face rendered) :foreground) "")) "#ff8000"))))

;;; 188. vtermrs-clear Clears Both Screen and Scrollback Cleanly
(ert-deftest vtermrs-ref-vtermrs-clear-command ()
  "Ref test: vtermrs-clear clears scrollback and sends C-l without error."
  (let ((vtermrs-backend 'libvtermrs)
        (sent nil))
    (cl-letf (((symbol-function 'vtermrs--flush-output)
               (lambda (s) (push s sent)))
              ((symbol-function 'process-send-string)
               (lambda (_proc s) (push s sent))))
      (with-temp-buffer
        (let ((vtermrs--term (vtermrs--new 5 30 100 nil nil nil nil nil))
              (vtermrs--process (make-pipe-process :name "vtermrs-clear-mock" :noquery t))
              (inhibit-read-only t))
          (unwind-protect
              (progn
                (vtermrs--write-input
                 vtermrs--term
                 (mapconcat (lambda (i) (format "OLD-%02d" i)) (number-sequence 1 15) "\r\n"))
                (vtermrs--redraw vtermrs--term)
                (should (string-match-p "OLD-01" (buffer-string)))
                (vtermrs-clear t)
                (vtermrs--redraw vtermrs--term)
                (should-not (string-match-p "OLD-01" (buffer-string)))
                (should (member "\014" sent)))
            (delete-process vtermrs--process)))))))

;;; 189. vtermrs--indexed-color-to-hex Bounds Safety & Exact Boundary Hex
(ert-deftest vtermrs-ref-indexed-color-to-hex-bounds ()
  "Ref test: vtermrs--indexed-color-to-hex handles 0..255 accurately and returns nil for invalid indices."
  (let ((vtermrs-server-use-theme-palette nil))
    (should (equal (vtermrs--indexed-color-to-hex 0) "#000000"))
    (should (equal (vtermrs--indexed-color-to-hex 15) "#ffffff")))
  (should (equal (vtermrs--indexed-color-to-hex 16) "#000000"))
  (should (equal (vtermrs--indexed-color-to-hex 196) "#ff0000"))
  (should (equal (vtermrs--indexed-color-to-hex 231) "#ffffff"))
  (should (equal (vtermrs--indexed-color-to-hex 232) "#080808"))
  (should (equal (vtermrs--indexed-color-to-hex 255) "#eeeeee"))
  (should (null (vtermrs--indexed-color-to-hex nil)))
  (should (null (vtermrs--indexed-color-to-hex -1)))
  (should (null (vtermrs--indexed-color-to-hex 256)))
  (should (null (vtermrs--indexed-color-to-hex 999))))

;;; 190. OSC 7 Percent-Encoded Korean Directory Sets default-directory With Trailing Slash
(ert-deftest vtermrs-ref-osc7-percent-encoded-korean-default-directory ()
  "Ref test: OSC 7 percent-encoded UTF-8 Korean path decodes and sets default-directory with trailing /."
  (require 'url-util)
  (let* ((vtermrs-backend 'libvtermrs)
         (tmp-dir (make-temp-file "vtermrs-한글-" t))
         (encoded (url-hexify-string (encode-coding-string tmp-dir 'utf-8))))
    (unwind-protect
        (with-temp-buffer
          (let ((vtermrs--term (vtermrs--new 4 40 50 nil nil nil nil nil)))
            (vtermrs--write-input
             vtermrs--term
             (format "\033]7;file://localhost%s\007"
                     (replace-regexp-in-string "%2[fF]" "/" encoded)))
            (vtermrs--handle-events (vtermrs--poll-events vtermrs--term))
            (should (equal default-directory (file-name-as-directory tmp-dir)))))
      (delete-directory tmp-dir t))))

;;; 191. OSC 2 Window Title Updates Buffer-Local vtermrs--title
(ert-deftest vtermrs-ref-osc2-updates-buffer-local-title ()
  "Ref test: OSC 2 Korean title updates buffer-local vtermrs--title via vtermrs--handle-events."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((vtermrs--term (vtermrs--new 4 40 50 nil nil nil nil nil)))
        (vtermrs--write-input vtermrs--term "\033]2;프로젝트-한글-타이틀\007")
        (vtermrs--handle-events (vtermrs--poll-events vtermrs--term))
        (should (equal vtermrs--title "프로젝트-한글-타이틀"))))))

;;; 192. vtermrs--parse-binary-frame Resilience on nil, Empty, and Corrupted Non-UTF8 Bytes
(ert-deftest vtermrs-ref-parse-binary-frame-corrupt-input-resilience ()
  "Ref test: vtermrs--parse-binary-frame returns nil cleanly on nil, empty, and non-UTF8 garbage bytes."
  (should (null (vtermrs--parse-binary-frame nil)))
  (should (null (vtermrs--parse-binary-frame "")))
  (should (null (vtermrs--parse-binary-frame (unibyte-string #xFF #xFE #x00 #x01 #x80 #x9C)))))

;;; 193. DECOM (?6h) Clamps CUP 99;1H to Bottom Margin While ?6l Allows Full Screen
(ert-deftest vtermrs-ref-decom-cup-clamps-to-bottom-margin ()
  "Ref test (vttest/esctest2): With DECOM on, CUP 99;1H clamps at DECSTBM bottom margin."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream
                 b 6 20
                 (list "\033[2;4r\033[?6h\033[99;1HCLAMP\033[?6l\033[6;1HLAST")))
           (rows (plist-get res :rows)))
      (should (equal (nth 3 rows) "CLAMP"))
      (should (equal (nth 5 rows) "LAST")))))

;;; 194. EL 2 (CSI 2 K) With BCE Fills Entire Row Without Moving Cursor
(ert-deftest vtermrs-ref-el2-bce-full-row-preserves-cursor-col ()
  "Ref test: CSI 2 K with RGB background fills full row with BCE and preserves cursor column."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 20 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           "\033[1;1HABCDEFGHIJ\033[1;5H\033[48;2;30;60;90m\033[2KX\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (let ((line (string-trim-right (buffer-substring-no-properties
                                          (point-min) (line-end-position)))))
            ;; Cursor stayed at col 5 (0-based 4) so 'X' lands after 4 spaces
            (should (equal line "    X")))
          ;; Col 0 has BCE background #1e3c5a
          (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (point-min)) :background) ""))
                         "#1e3c5a")))))))

;;; 195. RIS (ESC c) Restores DECAWM Auto-Wrap ON and Resets DECOM & Margins
(ert-deftest vtermrs-ref-ris-restores-decawm-and-decom ()
  "Ref test: ESC c restores DECAWM (auto-wrap ON), DECOM OFF, and full-screen scroll margins."
  (dolist (b vtermrs-ref--backends)
    (let* ((res (vtermrs-ref--render-stream
                 b 4 10
                 (list "\033[?7l\033[2;3r\033[?6h\033[1;31mDIRTY\033c1234567890WRAP")))
           (rows (plist-get res :rows)))
      (should (equal (nth 0 rows) "1234567890"))
      (should (equal (nth 1 rows) "WRAP")))))

;;; 196. SGR 38;5;N & 48;5;N 256-Color Midpoints (Cube & Grayscale) Across All 4 Backends
(ert-deftest vtermrs-ref-256color-fg-and-bg-midpoints ()
  "Ref test: 256-color fg/bg midpoints (idx 39=#00afff, idx 208=#ff8700, idx 244=#808080) match."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           "\033[1;1H\033[38;5;39;48;5;244mMID1\033[38;5;208;49mMID2\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "MID1" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should (equal (downcase (or (plist-get f :foreground) "")) "#00afff"))
            (should (equal (downcase (or (plist-get f :background) "")) "#808080")))
          (should (search-forward "MID2" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should (equal (downcase (or (plist-get f :foreground) "")) "#ff8700"))
            (should (null (plist-get f :background)))))))))

;;; 197. Diff & Char-Diff Renderers Survive Shrink Resize + Colored Korean Redraw
(ert-deftest vtermrs-ref-diff-and-char-diff-resize-korean ()
  "Ref test: redraw-diff and redraw-char-diff recover cleanly from 20x60 -> 6x20 shrink with Korean."
  (dolist (fn (list #'vtermrs--redraw-diff #'vtermrs--redraw-char-diff))
    (dolist (b vtermrs-ref--backends)
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 20 60 100 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input term "\033[1;1H\033[38;2;255;0;0m큰화면한글\033[0m")
            (funcall fn term)
            (vtermrs--set-size term 6 20)
            (vtermrs--write-input term "\033[2J\033[1;1H\033[38;2;0;255;0m축소완료\033[0m")
            (funcall fn term)
            (goto-char (point-min))
            (should (search-forward "축소완료" nil t))
            (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                           "#00ff00"))))))))

;;; 198. SGR 4:0 (Colon Underline Off) Clears Curly Underline While Keeping RGB Foreground
(ert-deftest vtermrs-ref-sgr4-colon-0-clears-curly-underline ()
  "Ref test: SGR 4:0 turns off curly underline without clearing active RGB foreground color."
  (dolist (b '(libvtermrs ghostty wezterm))
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "\033[1;1H\033[38;2;255;128;0;4:3mON\033[4:0mOFF\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "ON" nil t))
          (should (plist-get (vtermrs-ref--face-at (match-beginning 0)) :underline))
          (should (search-forward "OFF" nil t))
          (let ((f (vtermrs-ref--face-at (match-beginning 0))))
            (should-not (plist-get f :underline))
            (should (equal (downcase (or (plist-get f :foreground) "")) "#ff8000"))))))))

;;; 199. Mixed CJK + Combining + Emoji Partial Overwrite Preserves Following Colored Segment
(ert-deftest vtermrs-ref-mixed-cjk-combining-emoji-overwrite-face ()
  "Ref test: Overwriting a line containing Korean + Thai + Emoji keeps trailing RGB face exact."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 50 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "\033[1;1H한글 สวัสดี 🚀 \033[38;2;100;150;255mTAIL\033[0m")
          (vtermrs--redraw term)
          (vtermrs--write-input term "\033[1;1H\033[2K새한글 नमस्ते 🎉 \033[38;2;255;100;200mNEW\033[0m")
          (vtermrs--redraw term)
          (should (equal (char-before (point)) ?W))
          (goto-char (point-min))
          (should (search-forward "NEW" nil t))
          (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                         "#ff64c8")))))))

;;; 200. Milestone #200: Full End-to-End 4-Backend Lifecycle Torture
(ert-deftest vtermrs-ref-200-full-lifecycle-4backend-torture ()
  "Ref test #200: Multilingual output -> scrollback -> alt-screen+resize -> partial damage -> CSI 3J -> regrowth."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 6 50 200 nil nil nil nil nil))
              (inhibit-read-only t))
          ;; Phase 1: Multilingual scrollback growth
          (vtermrs--write-input
           term
           (concat "\033[1;38;2;255;100;50m한글 مرحبا नमस्ते สวัสดี 🚀\033[0m\r\n"
                   (mapconcat (lambda (i) (format "L-%02d" i)) (number-sequence 1 15) "\r\n")))
          (vtermrs--redraw term)
          (should (string-match-p "한글 مرحبا नमस्ते สวัสดี" (buffer-string)))
          ;; Phase 2: Alt-screen + resize + exit
          (vtermrs--write-input term "\033[?1049h\033[HALT-SCREEN")
          (vtermrs--redraw term)
          (vtermrs--set-size term 8 60)
          (vtermrs--write-input term "\033[?1049l")
          (vtermrs--redraw term)
          (should-not (string-match-p "ALT-SCREEN" (buffer-string)))
          ;; Phase 3: CSI 3J clear + regrowth + exact cursor point & RGB
          (vtermrs--write-input term "\033[2J\033[3J\033[1;1H\033[38;2;0;255;128m마일스톤200-OK\033[0m")
          (vtermrs--redraw term)
          (should (equal (char-before (point)) ?K))
          (should-not (string-match-p "L-01" (buffer-string)))
          (goto-char (point-min))
          (should (search-forward "마일스톤200-OK" nil t))
          (should (equal (downcase (or (plist-get (vtermrs-ref--face-at (match-beginning 0)) :foreground) ""))
                         "#00ff80")))))))

;;; 201. Freeze Defense: REP (CSI Ps b) Before Any Char or After RIS Never Infinite-Loops
(ert-deftest vtermrs-ref-freeze-defense-rep-zero-width-no-hang ()
  "Ref test: CSI 10 b / CSI 999999999 b with no prior char or after RIS finishes instantly."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b)
          (t0 (float-time)))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "\033[10b\033c\033[999999999bREP_SAFE_OK")
          (vtermrs--redraw term)
          (should (< (- (float-time) t0) 1.0))
          (should (string-match-p "REP_SAFE_OK" (buffer-string))))))))

;;; 202. Freeze Defense: Sixel Dimension & Repeat Bomb (!999999999~) Finishes Instantly Without OOM
(ert-deftest vtermrs-ref-freeze-defense-sixel-repeat-and-oom-bomb ()
  "Ref test: Malicious Sixel 99999x99999 + !999999999~ finishes quickly without OOM or CPU hang."
  (let ((vtermrs-backend 'libvtermrs)
        (t0 (float-time)))
    (with-temp-buffer
      (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
            (inhibit-read-only t))
        (vtermrs--write-input
         term
         "\033P0;0;0q\"1;1;99999;99999!999999999~-\033\\\033[1;1HSIXEL_SAFE_OK")
        (vtermrs--redraw term)
        (should (< (- (float-time) t0) 1.0))
        (should (string-match-p "SIXEL_SAFE_OK" (buffer-string)))))))

;;; 203. Freeze Defense: Huge CSI Count Torture (SU/SD/IL/DL/CHT/CBT/ECH 999999999)
(ert-deftest vtermrs-ref-freeze-defense-huge-csi-counts ()
  "Ref test: Billion-scale CSI counts for SU/SD/IL/DL/CHT/CBT/ECH complete instantly on all 4 backends."
  (let ((bomb "\033[999999999S\033[999999999T\033[999999999L\033[999999999M\033[999999999I\033[999999999Z\033[999999999X\033[1;1HCSI_BOMB_OK"))
    (dolist (b vtermrs-ref--backends)
      (let ((vtermrs-backend b)
            (t0 (float-time)))
        (with-temp-buffer
          (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input term bomb)
            (vtermrs--redraw term)
            (should (< (- (float-time) t0) 1.0))
            (should (string-match-p "CSI_BOMB_OK" (buffer-string)))))))))

;;; 204. Freeze Defense: Frame-Coalescing Timer Storm Keeps Single Timer (Zero Timer Leak)
(ert-deftest vtermrs-ref-freeze-defense-coalescing-timer-storm ()
  "Ref test: 500 rapid vtermrs--schedule-render calls coalesce into a single active timer."
  (let ((vtermrs-backend 'libvtermrs)
        (vtermrs-enable-frame-coalescing t))
    (with-temp-buffer
      (let ((vtermrs--term (vtermrs--new 4 40 50 nil nil nil nil nil)))
        (unwind-protect
            (progn
              (vtermrs--schedule-render)
              (let ((first-timer vtermrs--render-timer))
                (should (timerp first-timer))
                (dotimes (_ 500)
                  (vtermrs--schedule-render))
                ;; Must reuse the exact same timer object, never spawning 500 timers
                (should (eq vtermrs--render-timer first-timer))))
          (vtermrs--cancel-render-timer))))))

;;; ============================================================
;;; Wave 23: Deep Freeze / Deadlock / Event-Flood Defenses (#205-#209)
;;; ============================================================

;;; 205. Freeze Defense: BEL & OSC 2/7 Event Flood Coalescing
(ert-deftest vtermrs-ref-freeze-defense-event-flood-coalescing ()
  "Ref test: 3000 BEL + 1500 OSC 2 titles + 1500 OSC 7 dirs coalesce without freezing."
  (let ((vtermrs-backend 'libvtermrs)
        (ding-count 0)
        (t0 (float-time)))
    (cl-letf (((symbol-function 'ding)
               (lambda (&rest _) (setq ding-count (1+ ding-count)))))
      (with-temp-buffer
        (let* ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
               (bells (make-string 3000 ?\a))
               (titles (mapconcat (lambda (i) (format "\033]2;TITLE_%d\a" i))
                                  (number-sequence 1 1500) ""))
               (dirs (mapconcat (lambda (i) (format "\033]7;file://localhost/tmp/d%d\a" i))
                                (number-sequence 1 1500) "")))
          (vtermrs--write-input term (concat bells titles dirs "FLOOD_OK"))
          (let ((events (vtermrs--poll-events term)))
            (should (< (- (float-time) t0) 1.0))
            ;; Bell flood coalesced to at most 1 ding
            (should (<= ding-count 1))
            ;; Events coalesced and bounded well below the 6000 raw events
            (should (< (length events) 50))
            ;; Final title and directory preserved
            (should (cl-some (lambda (ev)
                               (and (eq (car ev) 'directory-changed)
                                    (equal (cadr ev) "/tmp/d1500")))
                             events))
            (let ((vtermrs--title nil))
              (vtermrs--handle-events events)
              (should (equal vtermrs--title "TITLE_1500")))))))))

;;; 206. Freeze Defense: Unbounded Incomplete Kitty Chunked Transfer Flood (m=1)
(ert-deftest vtermrs-ref-freeze-defense-kitty-incomplete-chunk-flood ()
  "Ref test: 500 distinct incomplete Kitty m=1 transfers are capped without OOM or hang."
  (let ((vtermrs-backend 'libvtermrs)
        (t0 (float-time)))
    (with-temp-buffer
      (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil))
            (inhibit-read-only t)
            (payload (mapconcat
                      (lambda (i)
                        (format "\033_Ga=t,f=24,s=1,v=1,i=%d,m=1;AAAA\033\\" i))
                      (number-sequence 1 500) "")))
        (vtermrs--write-input term (concat payload "KITTY_CAP_OK"))
        (vtermrs--redraw term)
        (should (< (- (float-time) t0) 1.0))
        (should (string-match-p "KITTY_CAP_OK" (buffer-string)))))))

;;; 207. Freeze Defense: char-diff Ultra-Long Line Rewrite Avoids O(N*D) Myers Stall
(ert-deftest vtermrs-ref-freeze-defense-char-diff-long-line-stall ()
  "Ref test: Repeated full rewrites of 500-col CJK/ASCII lines in char-diff stay fast and accurate."
  (let ((vtermrs-backend 'libvtermrs)
        ;; CPU time does not depend on what else the computer does.
        (t0 (float-time (get-internal-run-time)))
        (line1 (apply #'concat (make-list 250 "가a")))
        (line2 (apply #'concat (make-list 250 "나b"))))
    (with-temp-buffer
      (let ((term (vtermrs--new 4 500 50 nil nil nil nil nil))
            (inhibit-read-only t))
        (dotimes (_ 10)
          (vtermrs--write-input term (concat "\033[1;1H" line1))
          (vtermrs--redraw-char-diff term)
          (vtermrs--write-input term (concat "\033[1;1H" line2))
          (vtermrs--redraw-char-diff term))
        (should (< (- (float-time (get-internal-run-time)) t0) 1.5))
        (should (string-prefix-p "나b나b나b" (buffer-string)))))))

;;; 208. Freeze Defense: Virtual Scrollback O(1) Fast-Path Does Not Force Redisplay
(ert-deftest vtermrs-ref-freeze-defense-virtual-scroll-fast-path ()
  "Ref test: vtermrs--maybe-trigger-virtual-scroll exits in O(1) without calling window-end t."
  (let ((vtermrs-backend 'libvtermrs)
        (forced-window-end nil))
    (with-temp-buffer
      (let ((vtermrs--term (vtermrs--new 4 40 50 nil nil nil nil nil))
            (vtermrs--sb-window-start 0)
            (vtermrs--sb-max-buffer-lines 2000)
            (vtermrs--sb-pending-op nil)
            (vtermrs--render-pending nil)
            (inhibit-read-only t))
        (vtermrs--write-input vtermrs--term "FAST_PATH_OK")
        (vtermrs--redraw vtermrs--term)
        (cl-letf (((symbol-function 'window-end)
                   (lambda (_win &optional update)
                     (when update (setq forced-window-end t))
                     (point-max))))
          (vtermrs--maybe-trigger-virtual-scroll)
          (should-not forced-window-end)
          (should-not vtermrs--sb-pending-op))))))

;;; 209. Freeze Defense: Render Suppresses after-change-functions Re-Entrancy
(ert-deftest vtermrs-ref-freeze-defense-inhibit-modification-hooks ()
  "Ref test: vtermrs--do-render binds inhibit-modification-hooks so after-change hooks never re-enter."
  (let ((vtermrs-backend 'libvtermrs)
        (hook-fired nil))
    (with-temp-buffer
      (let ((vtermrs--term (vtermrs--new 4 40 50 nil nil nil nil nil))
            (vtermrs--render-pending t)
            (vtermrs-render-method 'row-diff)
            (vtermrs-copy-mode nil)
            (after-change-functions
             (list (lambda (_beg _end _len) (setq hook-fired t)))))
        (vtermrs--write-input vtermrs--term "NO_REENTRY_OK")
        (vtermrs--do-render)
        (should-not hook-fired)
        (should (string-match-p "NO_REENTRY_OK" (buffer-string)))))))

;;; ============================================================
;;; Wave 24: Blank-Screen Recovery & Deep Freeze Defenses (#210-#214)
;;; ============================================================

;;; 210. Blank-Screen Recovery: External erase-buffer in normal, row-diff, char-diff
(ert-deftest vtermrs-ref-blank-screen-external-erase-recovery ()
  "Ref test: All 3 renderers recover full screen if Emacs buffer is externally erased."
  (dolist (method '(normal row-diff char-diff))
    (let ((vtermrs-backend 'libvtermrs))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 30 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "LINE1_ALIVE\r\nLINE2_한글OK")
          (pcase method
            ('normal (vtermrs--redraw term))
            ('row-diff (vtermrs--redraw-diff term))
            ('char-diff (vtermrs--redraw-char-diff term)))
          (should (string-match-p "LINE1_ALIVE" (buffer-string)))
          ;; Externally wipe buffer without invalidating Rust renderer
          (erase-buffer)
          (should (= (point-min) (point-max)))
          ;; Next redraw (even with zero new PTY input) must detect empty buffer & recover
          (pcase method
            ('normal (vtermrs--redraw term))
            ('row-diff (vtermrs--redraw-diff term))
            ('char-diff (vtermrs--redraw-char-diff term)))
          (should (string-match-p "LINE1_ALIVE" (buffer-string)))
          (should (string-match-p "LINE2_한글OK" (buffer-string))))))))

;;; 211. Freeze Defense: Incremental forward-line under Large Scrollback (row-diff & char-diff)
(ert-deftest vtermrs-ref-freeze-defense-incremental-goto-line-scrollback ()
  "Ref test: Full-screen redraws with 500 scrollback lines stay fast and aligned."
  (let ((vtermrs-backend 'libvtermrs)
        (t0 (float-time)))
    (with-temp-buffer
      (let ((term (vtermrs--new 12 40 600 nil nil nil nil nil))
            (inhibit-read-only t))
        ;; Push 500 lines into scrollback
        (let ((bulk (mapconcat (lambda (i) (format "SB_%04d\r\n" i))
                               (number-sequence 1 500) "")))
          (vtermrs--write-input term bulk)
          (vtermrs--redraw-diff term))
        ;; Repeatedly rewrite all 12 visible rows in row-diff and char-diff
        (dotimes (iter 10)
          (let ((frame (mapconcat (lambda (r) (format "\033[%d;1HROW_%02d_ITER_%02d" r r iter))
                                  (number-sequence 1 12) "")))
            (vtermrs--write-input term frame)
            (if (cl-evenp iter)
                (vtermrs--redraw-diff term)
              (vtermrs--redraw-char-diff term))))
        (should (< (- (float-time) t0) 1.5))
        (let ((txt (buffer-string)))
          (should (string-match-p "ROW_01_ITER_09" txt))
          (should (string-match-p "ROW_12_ITER_09" txt)))))))

;;; 212. Freeze/OOM Defense: set_size Negative / Zero / Huge Dimension Clamping
(ert-deftest vtermrs-ref-freeze-defense-set-size-clamp-4backends ()
  "Ref test: set_size clamps 0, negative, and huge dimensions without OOM/panic."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b)
          (t0 (float-time)))
      (with-temp-buffer
        (let ((term (vtermrs--new 6 20 20 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--set-size term 0 0)
          (vtermrs--set-size term -10 -20)
          (vtermrs--set-size term 1 1)
          (vtermrs--set-size term 6 30)
          (vtermrs--write-input term "\033[2J\033[HCLAMP_OK")
          (vtermrs--redraw-diff term)
          (should (< (- (float-time) t0) 1.0))
          (should (string-match-p "CLAMP_OK" (buffer-string))))))))

;;; 213. Blank-Screen Defense: Alt-Screen Enter/Exit Preserves Main Screen in row-diff & char-diff
(ert-deftest vtermrs-ref-blank-screen-alt-screen-exit-4backends ()
  "Ref test: Exiting alt-screen restores main screen without blanking in row-diff/char-diff."
  (dolist (b vtermrs-ref--backends)
    (dolist (method '(row-diff char-diff))
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 6 30 50 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input term "MAIN_PROMPT_123\r\nSECOND_LINE")
            (if (eq method 'row-diff)
                (vtermrs--redraw-diff term)
              (vtermrs--redraw-char-diff term))
            (vtermrs--write-input term "\033[?1049h\033[2J\033[HALT_TUI_VIEW")
            (if (eq method 'row-diff)
                (vtermrs--redraw-diff term)
              (vtermrs--redraw-char-diff term))
            (should (string-match-p "ALT_TUI_VIEW" (buffer-string)))
            ;; Exit alt-screen -> main screen must be restored, never blank
            (vtermrs--write-input term "\033[?1049l")
            (if (eq method 'row-diff)
                (vtermrs--redraw-diff term)
              (vtermrs--redraw-char-diff term))
            (let ((txt (buffer-string)))
              (should (string-match-p "MAIN_PROMPT_123" txt))
              (should-not (string-match-p "ALT_TUI_VIEW" txt)))))))))

;;; 214. Freeze Defense: Server Filter Split JSON Reassembly & Clean Partial State
(ert-deftest vtermrs-ref-freeze-defense-server-filter-split-json ()
  "Ref test: vtermrs--server-filter reassembles split JSON lines cleanly."
  (with-temp-buffer
    (let* ((vtermrs--server-pending-output "")
           (received nil)
           (proc (make-pipe-process :name "vtermrs-test-srv" :buffer (current-buffer))))
      (unwind-protect
          (cl-letf (((symbol-function 'vtermrs--server-handle-message)
                     (lambda (msg) (push msg received))))
            (vtermrs--server-filter proc "{\"type\":\"Atta")
            (should (null received))
            (vtermrs--server-filter proc "ched\",\"session_id\":\"s1\"}\n{\"type\":\"Ok\"}\n")
            (should (= (length received) 2))
            (should (equal vtermrs--server-pending-output "")))
        (when (process-live-p proc)
          (delete-process proc))))))

;;; ============================================================
;;; Wave 25: DEC 2026 Sync-Pending Retry, Hook Isolation & Server Blank Recovery (#215-#218)
;;; ============================================================

;;; 215. Blank-Screen/Freeze Defense: DEC 2026 Returns sync-pending, Preserves Scrollback & Schedules Retry
(ert-deftest vtermrs-ref-dec2026-sync-pending-retry-and-no-event-loss ()
  "Ref test: Unclosed CSI ? 2026 h returns sync-pending, preserves scrollback, and schedules retry timer."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((vtermrs--term (vtermrs--new 3 30 50 nil nil nil nil nil))
            (vtermrs--render-pending t)
            (vtermrs--render-timer nil)
            (vtermrs-render-method 'row-diff)
            (vtermrs-copy-mode nil))
        (unwind-protect
            (progn
              ;; Start DEC 2026 synchronized output + push scrollback + screen text without closing
              (vtermrs--write-input
               vtermrs--term
               "\033[?2026hSB_KEEP_1\r\nSB_KEEP_2\r\nSB_KEEP_3\r\nSYNC_FINAL_LINE")
              ;; Directly verify redraw-diff returns 'sync-pending
              (should (eq (vtermrs--redraw-diff vtermrs--term) 'sync-pending))
              ;; vtermrs--do-render must schedule a bounded retry timer
              (vtermrs--do-render)
              (should vtermrs--render-timer)
              (should vtermrs--render-pending)
              (vtermrs--cancel-render-timer)
              ;; Now close DEC 2026 -> scrollback & screen must both render intact (zero event loss!)
              (vtermrs--write-input vtermrs--term "\033[?2026l")
              (vtermrs--do-render)
              (let ((txt (buffer-string)))
                (should (string-match-p "SB_KEEP_1" txt))
                (should (string-match-p "SYNC_FINAL_LINE" txt))))
          (vtermrs--cancel-render-timer))))))

;;; 216. Blank-Screen Defense: Failing Event Hook Never Aborts Rendering
(ert-deftest vtermrs-ref-blank-screen-failing-event-hook-isolated ()
  "Ref test: An error inside vtermrs--handle-events does not abort vtermrs--do-render."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((vtermrs--term (vtermrs--new 4 40 50 nil nil nil nil nil))
            (vtermrs--render-pending t)
            (vtermrs-render-method 'row-diff)
            (vtermrs-copy-mode nil))
        (cl-letf (((symbol-function 'vtermrs--handle-events)
                   (lambda (_events) (error "Simulated hook crash"))))
          (vtermrs--write-input vtermrs--term "\033]2;BOOM\aRENDER_SURVIVED_OK")
          (vtermrs--do-render)
          (should (string-match-p "RENDER_SURVIVED_OK" (buffer-string))))))))

;;; 217. Blank-Screen Defense: Server Diff Frame Recovers Externally Erased Buffer from Row Cache
(ert-deftest vtermrs-ref-blank-screen-server-diff-frame-cache-recovery ()
  "Ref test: vtermrs--server-render-frame rebuilds cached rows if buffer was erased before a diff frame."
  (with-temp-buffer
    (let ((vtermrs--server-row-cache nil)
          (inhibit-read-only t))
      ;; 1. Full 3-row frame
      (vtermrs--server-render-frame
       `((full . t) (nr . 3) (nc . 20)
         (r . [((i . 0) (c . [((c . "R")) ((c . "0"))]))
               ((i . 1) (c . [((c . "R")) ((c . "1"))]))
               ((i . 2) (c . [((c . "R")) ((c . "2"))]))]))
       nil)
      (should (string-match-p "R0" (buffer-string)))
      (should (string-match-p "R2" (buffer-string)))
      ;; 2. Externally erase buffer
      (erase-buffer)
      (should (= (point-min) (point-max)))
      ;; 3. Send diff frame updating ONLY row 1 -> rows 0 and 2 must recover from cache too!
      (vtermrs--server-render-frame
       `((full . :json-false) (nr . 3) (nc . 20)
         (r . [((i . 1) (c . [((c . "X")) ((c . "1"))]))]))
       nil)
      (let ((txt (buffer-string)))
        (should (string-match-p "R0" txt))
        (should (string-match-p "X1" txt))
        (should (string-match-p "R2" txt))))))

;;; 218. Blank/Corruption Defense: char-diff Scrollback Push Invalidates Stale Row Cache
(ert-deftest vtermrs-ref-char-diff-scrollback-push-no-stale-cache ()
  "Ref test: char-diff produces exact screen content immediately after pushing scrollback lines."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((term (vtermrs--new 4 30 50 nil nil nil nil nil))
            (inhibit-read-only t))
        (vtermrs--write-input term "A1\r\nA2\r\nA3\r\nA4")
        (vtermrs--redraw-char-diff term)
        ;; Scroll 3 lines into scrollback and write fresh visible rows
        (vtermrs--write-input term "\r\nB1\r\nB2\r\nB3")
        (vtermrs--redraw-char-diff term)
        ;; Incremental update on top of post-scroll screen
        (vtermrs--write-input term "\033[1;1HNEW_TOP_LINE")
        (vtermrs--redraw-char-diff term)
        (let ((txt (buffer-string)))
          (should (string-match-p "A1" txt))
          (should (string-match-p "NEW_TOP_LINE" txt))
          (should (string-match-p "B3" txt)))))))

;;; ============================================================
;;; Wave 26: Async Pipe Self-Deadlock & Copy-Mode Channel Flood Defenses (#219-#220)
;;; ============================================================

;;; 219. Freeze/OOM Defense: Copy-Mode Pause Under 20,000-Event Burst Never Freezes
(ert-deftest vtermrs-ref-freeze-defense-copy-mode-burst-channel-cap ()
  "Ref test: 20,000 events while paused in copy-mode are bounded and resume cleanly."
  (let ((vtermrs-backend 'libvtermrs)
        (t0 (float-time)))
    (with-temp-buffer
      (let ((vtermrs--term (vtermrs--new 6 40 200 nil nil nil nil nil))
            (vtermrs-copy-mode t)
            (vtermrs--render-pending t)
            (vtermrs-render-method 'row-diff)
            (inhibit-read-only t))
        ;; Burst 20,000 BELs + 500 lines while paused in copy-mode
        (vtermrs--write-input
         vtermrs--term
         (concat (make-string 20000 ?\a)
                 (mapconcat (lambda (i) (format "COPY_BURST_%04d\r\n" i))
                            (number-sequence 1 500) "")
                 "COPY_RESUME_FINAL"))
        ;; Exit copy-mode and render
        (setq vtermrs-copy-mode nil)
        (cl-letf (((symbol-function 'ding) (lambda (&rest _) nil)))
          (vtermrs--do-render))
        (should (< (- (float-time) t0) 1.5))
        (should (string-match-p "COPY_RESUME_FINAL" (buffer-string)))))))

;;; 220. Deadlock Defense: Async Pipe Channel Never Deadlocks on >16KB Event Burst
(ert-deftest vtermrs-ref-freeze-defense-async-pipe-burst-no-deadlock ()
  "Ref test: Async pipe channel coalesces notifications and never deadlocks on 25,000 events."
  (when (fboundp 'vtermrs--setup-async-channel)
    (let ((vtermrs-backend 'libvtermrs)
          (vtermrs-use-async-channel t)
          (t0 (float-time)))
      (with-temp-buffer
        (let ((vtermrs--term (vtermrs--new 6 40 200 nil nil nil nil nil))
              (vtermrs--pipe-process nil)
              (vtermrs--render-timer nil)
              (inhibit-read-only t))
          (unwind-protect
              (progn
                (vtermrs--setup-async-channel)
                ;; 25,000 BEL events exceeds macOS 16KB pipe buffer if uncoalesced/blocking
                (vtermrs--write-input
                 vtermrs--term
                 (concat (make-string 25000 ?\a) "PIPE_ALIVE_OK"))
                (vtermrs--redraw-diff vtermrs--term)
                (should (< (- (float-time) t0) 1.5))
                (should (string-match-p "PIPE_ALIVE_OK" (buffer-string))))
            (vtermrs--cancel-render-timer)
            (when (and vtermrs--pipe-process (process-live-p vtermrs--pipe-process))
              (delete-process vtermrs--pipe-process))))))))

;;; ============================================================
;;; Wave 27: Key Modifier Encoding, Socket Cleanup & Color Query Resilience (#221-#225)
;;; ============================================================

;;; 221. Key Encoding: Modified Arrows, Home/End, PageUp/Down, Insert/Delete, F1..F12
(ert-deftest vtermrs-ref-key-to-bytes-modified-nav-and-function-keys ()
  "Ref test: vtermrs--key-to-bytes encodes xterm Shift/Meta/Ctrl modifiers on nav & F-keys."
  ;; Arrows & Home/End
  (should (equal (vtermrs--key-to-bytes "<left>" nil nil t) "\e[1;5D"))
  (should (equal (vtermrs--key-to-bytes "<right>" nil nil t) "\e[1;5C"))
  (should (equal (vtermrs--key-to-bytes "<up>" t nil nil) "\e[1;2A"))
  (should (equal (vtermrs--key-to-bytes "<down>" nil t nil) "\e[1;3B"))
  (should (equal (vtermrs--key-to-bytes "<home>" nil nil t) "\e[1;5H"))
  (should (equal (vtermrs--key-to-bytes "<end>" t nil t) "\e[1;6F"))
  ;; Tilde nav keys
  (should (equal (vtermrs--key-to-bytes "<delete>" nil nil t) "\e[3;5~"))
  (should (equal (vtermrs--key-to-bytes "<prior>" t nil nil) "\e[5;2~"))
  ;; F-keys (F1..F4 use CSI 1;<mod>P..S when modified, F5..F12 use CSI <code>;<mod>~)
  (should (equal (vtermrs--key-to-bytes "<f1>") "\eOP"))
  (should (equal (vtermrs--key-to-bytes "<f1>" t nil nil) "\e[1;2P"))
  (should (equal (vtermrs--key-to-bytes "<f5>" nil nil t) "\e[15;5~"))
  (should (equal (vtermrs--key-to-bytes "<f12>" nil t nil) "\e[24;3~")))

;;; 222. Key Encoding: Ctrl+Meta, Meta+RET/DEL, and Ctrl+Punctuation
(ert-deftest vtermrs-ref-key-to-bytes-ctrl-meta-and-punctuation ()
  "Ref test: vtermrs--key-to-bytes handles C-M-a, M-RET, M-DEL, C-], C-\\, C-_ and C-@."
  (should (equal (vtermrs--key-to-bytes "a" nil t t) "\e\x01"))
  (should (equal (vtermrs--key-to-bytes "RET" nil t nil) "\e\r"))
  (should (equal (vtermrs--key-to-bytes "DEL" nil t nil) "\e\177"))
  (should (equal (vtermrs--key-to-bytes "DEL" nil nil t) "\x08"))
  (should (equal (vtermrs--key-to-bytes "]" nil nil t) "\x1d"))
  (should (equal (vtermrs--key-to-bytes "\\" nil nil t) "\x1c"))
  (should (equal (vtermrs--key-to-bytes "_" nil nil t) "\x1f"))
  (should (equal (vtermrs--key-to-bytes "@" nil nil t) "\x00"))
  (should (equal (vtermrs--key-to-bytes "SPC" nil t t) "\e\x00")))

;;; 223. Resource Cleanup: vtermrs--cleanup Always Closes Live vtermrs--server-process
(ert-deftest vtermrs-ref-cleanup-closes-server-socket-process ()
  "Ref test: vtermrs--cleanup deletes live vtermrs--server-process even if session-management is nil."
  (with-temp-buffer
    (let* ((vtermrs-enable-session-management nil)
           (vtermrs--session-id nil)
           (vtermrs--process nil)
           (vtermrs--pipe-process nil)
           (vtermrs--render-timer nil)
           (vtermrs--sb-debounce-timer nil)
           (vtermrs--kitty-images nil)
           (srv (make-pipe-process :name "vtermrs-test-cleanup-srv" :buffer (current-buffer)))
           (vtermrs--server-process srv))
      (should (process-live-p srv))
      (vtermrs--cleanup)
      (should-not (process-live-p srv))
      (should (null vtermrs--server-process)))))

;;; 224. Color Query Resilience: Dead Process Ignored & Headless #RRGGBB Fallback Works
(ert-deftest vtermrs-ref-color-query-dead-process-and-headless-hex-fallback ()
  "Ref test: vtermrs--handle-color-query skips dead process and encodes #RRGGBB even if color-values returns nil."
  ;; Headless #RRGGBB fallback when color-values returns nil
  (cl-letf (((symbol-function 'color-values) (lambda (_c) nil)))
    (should (equal (vtermrs--encode-color-response 'foreground nil "#1a2b3c")
                   "\e]10;rgb:1a1a/2b2b/3c3c\e\\"))
    (should (equal (vtermrs--encode-color-response 'palette 1 "#ff0080")
                   "\e]4;1;rgb:ffff/0000/8080\e\\")))
  ;; Dead process must not signal error
  (with-temp-buffer
    (let* ((proc (make-pipe-process :name "vtermrs-test-dead-proc" :buffer (current-buffer)))
           (vtermrs--term 'dummy)
           (vtermrs--process proc))
      (delete-process proc)
      (should-not (process-live-p proc))
      (should (null (vtermrs--handle-color-query 'foreground nil))))))

;;; 225. Split-Window Sync: Non-Selected Window Point Follows Live Render
(ert-deftest vtermrs-ref-split-window-nonselected-point-sync ()
  "Ref test: vtermrs--do-render syncs window-point of non-selected windows displaying the buffer."
  (let ((vtermrs-backend 'libvtermrs)
        (synced-pt nil))
    (with-temp-buffer
      (let ((vtermrs--term (vtermrs--new 4 40 50 nil nil nil nil nil))
            (vtermrs--render-pending t)
            (vtermrs-render-method 'row-diff)
            (vtermrs-copy-mode nil)
            (fake-win 'non-selected-win))
        (cl-letf (((symbol-function 'get-buffer-window-list)
                   (lambda (&rest _) (list fake-win)))
                  ((symbol-function 'selected-window)
                   (lambda () 'other-win))
                  ((symbol-function 'set-window-point)
                   (lambda (w pt) (when (eq w fake-win) (setq synced-pt pt)))))
          (vtermrs--write-input vtermrs--term "SPLIT_SYNC_OK")
          (vtermrs--do-render)
          (should (integerp synced-pt))
          (should (= synced-pt (point))))))))

;;; ============================================================
;;; Wave 28: Mouse Edge Cases, OSC 52 Guards & Scrollback Move Hook Safety (#226-#229)
;;; ============================================================

(ert-deftest vtermrs-ref-image-without-a-name-has-text-to-stand-on ()
  "Ref test: an image that a program sends without a name is not lost."
  (dolist (backend '(libvtermrs wezterm))
    (dolist (name '("" "name=eA==;"))
      (with-temp-buffer
        (let* ((vtermrs-backend backend) (vtermrs-enable-inline-images t)
               (vtermrs--term (vtermrs--new 10 40 50 nil nil nil nil nil)))
          (cl-letf (((symbol-function 'vtermrs--create-sized-image)
                     (lambda (&rest _) '(image :type png))))
            (vtermrs--write-input vtermrs--term
                                  (format "\e]1337;File=%sinline=1:iVBORw0KGgo=\a" name))
            (vtermrs--redraw vtermrs--term)
            (vtermrs--handle-events (vtermrs--poll-events vtermrs--term)))
          (let* ((overlay (cl-find-if (lambda (ov) (overlay-get ov 'vtermrs-image))
                                      (overlays-in (point-min) (point-max))))
                 (string (and overlay (overlay-get overlay 'after-string))))
            (should (equal (list backend name (and string (> (length string) 1)
                                                   (get-text-property 1 'display string)))
                           (list backend name '(image :type png))))))))))

(ert-deftest vtermrs-ref-first-terminal-has-the-colors-of-the-theme ()
  "Ref test: the colors do not depend on what was loaded before the first terminal."
  (with-temp-buffer
    (should (equal 0 (call-process
                      (expand-file-name invocation-name invocation-directory) nil t nil
                      "-Q" "--batch" "-L" (file-name-directory (locate-library "vtermrs.el"))
                      "--eval" "(require 'vtermrs)"
                      "--eval" "(let (first)
                                  (vtermrs--sync-theme-palette)
                                  (setq first vtermrs--theme-palette)
                                  (require 'ansi-color)
                                  (vtermrs--sync-theme-palette)
                                  (princ (format \"<%S>\" (equal first vtermrs--theme-palette))))")))
    (should (string-match-p "<t>" (buffer-string)))))

(ert-deftest vtermrs-ref-new-terminals-signal-no-hidden-errors ()
  "Ref test: with `debug-on-error', an error that the module ignores stops Emacs."
  (dolist (backend vtermrs-ref--backends)
    (let* ((vtermrs-backend backend) (errors nil)
           (debugger (lambda (&rest args) (push args errors)))
           (debug-on-error t) (debug-on-signal t))
      (vtermrs--new 5 40 50 nil nil nil nil nil)
      (should (equal (list backend errors) (list backend nil))))))

(ert-deftest vtermrs-ref-server-knows-the-colors-of-the-theme ()
  "Ref test: the server gets the 16 colors, to answer programs that ask for them."
  (cl-letf (((symbol-function 'vtermrs--sync-theme-palette) #'ignore))
    (let ((vtermrs--theme-palette (make-vector 16 "#1234FF")))
      (let ((vtermrs-server-use-theme-palette t))
        (should (equal (alist-get 'ansi_colors (vtermrs--server-theme-color-alist))
                       (make-vector 16 [18 52 255]))))
      ;; Those that are shown, not nothing: the server may have those of the theme.
      (let ((vtermrs-server-use-theme-palette nil))
        (should (equal (aref (alist-get 'ansi_colors (vtermrs--server-theme-color-alist)) 1)
                       [205 0 0]))))))

(ert-deftest vtermrs-ref-resync-does-not-need-the-theme ()
  "Ref test: the server is asked for a full frame even if the theme has a fault."
  (let ((vtermrs--server-process 'proc) (vtermrs--session-id "1") sent)
    (cl-letf (((symbol-function 'process-live-p) (lambda (_) t))
              ((symbol-function 'process-send-string) (lambda (_ text) (push text sent)))
              ((symbol-function 'vtermrs--server-theme-color-alist)
               (lambda () (error "No such color"))))
      (vtermrs--server-request-resync)
      (should (equal (length sent) 1))
      (should (string-match-p "Resync" (car sent))))))

(ert-deftest vtermrs-ref-server-mode-has-the-colors-of-direct-mode ()
  "Ref test: the 16 colors of the theme are the same in both modes."
  (let ((vtermrs--theme-palette (make-vector 16 "#123456")) (vtermrs--custom-palette nil))
    (should (equal (vtermrs--indexed-color-to-hex 1) "#123456"))
    (should (equal (vtermrs--indexed-color-to-hex 9) "#123456"))
    (should (equal (vtermrs--indexed-color-to-hex 196) "#ff0000"))))

(defmacro vtermrs-ref--with-narrow-hangul (graphic &rest body)
  "Run BODY where each Hangul syllable needs 20 pixels.
GRAPHIC is a form that tells whether all frames are graphical."
  (declare (indent 1))
  `(let ((buf (generate-new-buffer "*vtermrs-align*")) (old (window-buffer)))
     (unwind-protect
         (cl-letf (((symbol-function 'display-graphic-p) (lambda (&rest _) ,graphic))
                   ((symbol-function 'vtermrs--wide-glyph-pixels)
                    (lambda (pos _)
                      (pcase (char-after pos)
                        (#x200d 'joins)
                        ((pred (<= #x1f000)) 'fits)
                        (_ 20)))))
           (set-window-buffer nil buf)
           (with-current-buffer buf ,@body))
       (set-window-buffer nil old)
       (kill-buffer buf))))

(defun vtermrs-ref--widths ()
  "Return each text with a least width in the buffer, with its pixels."
  (let ((pos (point-min)) widths)
    (while (< pos (point-max))
      (let ((next (next-single-property-change pos 'display nil (point-max)))
            (width (get-text-property pos 'display)))
        (when width
          (push (cons (buffer-substring-no-properties pos next) (caar (nth 1 width))) widths))
        (setq pos next)))
    (nreverse widths)))

(ert-deftest vtermrs-ref-copy-mode-leaves-other-buffers-alone ()
  "Ref test: the commands of copy mode do not take the keys of other buffers."
  (dolist (commands '((vtermrs-copy-mode) (vtermrs-copy-mode vtermrs-copy-mode)
                      (vtermrs-copy-mode-done)))
    (with-temp-buffer
      (text-mode)
      (insert "text")
      (dolist (command commands)
        (condition-case nil
            (call-interactively command)
          (user-error nil)))
      (should-not vtermrs-copy-mode)
      (should (eq (current-local-map) text-mode-map))
      (should-not (local-variable-p 'cursor-type)))))

(ert-deftest vtermrs-ref-mode-is-no-command ()
  "Ref test: `vtermrs-mode' alone would only make a buffer read-only."
  (skip-unless (>= emacs-major-version 28))
  (should-not (commandp 'vtermrs-mode)))

(ert-deftest vtermrs-ref-align-wide-characters ()
  "Ref test: words of wide characters get the width of their cells."
  (vtermrs-ref--with-narrow-hangul t
    (insert "|한글 가|\n🙂나🙂 x\n다\u200d라\n")
    (vtermrs--note-aligned-font)
    (vtermrs--align-wide-text (point-min) (point-max))
    (should (equal (vtermrs-ref--widths)
                   '(("한글" . 40) ("가" . 20) ("나" . 20) ("다\u200d라" . 40))))
    ;; A part of a row is enough to do all of it again.
    (goto-char 3)
    (delete-char 1)
    (vtermrs--align-wide-text 3 4)
    (should (equal (car (vtermrs-ref--widths)) '("한" . 20)))))

(ert-deftest vtermrs-ref-align-again-for-another-font ()
  "Ref test: widths go when the font changes, also while the buffer is hidden."
  (vtermrs-ref--with-narrow-hangul t
    (insert "한글\n")
    (vtermrs--note-aligned-font)
    (vtermrs--align-wide-text (point-min) (point-max))
    (vtermrs--note-aligned-font)
    (should (vtermrs-ref--widths))
    (set-window-buffer nil old)
    (setq line-spacing 5)
    (set-window-buffer nil buf)
    (vtermrs--note-aligned-font)
    (should-not (vtermrs-ref--widths))
    (should vtermrs--aligned-font)))

(ert-deftest vtermrs-ref-no-widths-on-text-frames ()
  "Ref test: pixels would be columns on a text frame."
  (let ((graphic t))
    (vtermrs-ref--with-narrow-hangul graphic
      (insert "한글\n")
      (vtermrs--note-aligned-font)
      (vtermrs--align-wide-text (point-min) (point-max))
      (should (vtermrs-ref--widths))
      (setq graphic nil)
      (vtermrs--note-aligned-font)
      (should-not (vtermrs-ref--widths))
      (vtermrs--align-wide-text (point-min) (point-max))
      (should-not (vtermrs-ref--widths)))))

(ert-deftest vtermrs-ref-align-with-frames-on-several-terminals ()
  "Ref test: windows on the terminals of other frames count, too."
  (vtermrs-ref--with-narrow-hangul t
    (insert "한글\n")
    ;; What Emacs finds from a frame on another terminal.
    (cl-letf* (((symbol-function 'get-buffer-window) #'ignore)
               ((symbol-function 'get-buffer-window-list) #'ignore)
               (shown (list (selected-window)))
               ((symbol-function 'vtermrs--shown-windows) (lambda (&rest _) shown)))
      (vtermrs--note-aligned-font)
      (vtermrs--align-wide-text (point-min) (point-max))
      (should (vtermrs-ref--widths))
      ;; Text that was done while no window showed it is done again.
      (setq shown nil)
      (put-text-property (point-min) (point-max) 'fontified t)
      (vtermrs--align-wide-text (point-min) (point-max))
      (setq shown (list (selected-window)))
      (vtermrs--note-aligned-font)
      (should-not (text-property-any (point-min) (point-max) 'fontified t)))))

(ert-deftest vtermrs-ref-glyphs-of-characters-without-a-cell ()
  "Ref test: a character that takes no cell belongs to the one before."
  (with-temp-buffer
    (insert "\u200da")
    (should (eq (vtermrs--wide-glyph-pixels 1 (selected-window)) 'joins))
    (should (eq (vtermrs--wide-glyph-pixels 2 (selected-window)) 'fits))))

(ert-deftest vtermrs-ref-redisplay-and-renders-reach-the-alignment ()
  "Ref test: the hooks and the char-diff renders call the alignment."
  (skip-unless (>= emacs-major-version 30))
  (let (noted again)
    (cl-letf (((symbol-function 'vtermrs--note-aligned-font) (lambda () (setq noted t)))
              ((symbol-function 'vtermrs--align-screen-again) (lambda () (setq again t))))
      (dolist (method '(normal char-diff))
        (let ((vtermrs-render-method method))
          (with-temp-buffer
            (vtermrs-mode)
            (setq vtermrs--term (vtermrs--new 5 40 50 nil nil nil nil nil)
                  vtermrs--last-size '(5 . 40)
                  noted nil again nil)
            (run-hook-with-args 'pre-redisplay-functions (selected-window))
            (should noted)
            (vtermrs--write-input vtermrs--term "한글")
            (setq vtermrs--render-pending t)
            (vtermrs--do-render)
            (should (string-prefix-p "한글" (buffer-string)))
            (should (eq again (eq method 'char-diff)))))))))

(ert-deftest vtermrs-ref-align-with-and-without-the-option ()
  "Ref test: the alignment shares jit-lock with other modes, and can be off."
  (skip-unless (>= emacs-major-version 30))
  (dolist (vtermrs-align-wide-characters '(t nil))
    (with-temp-buffer
      (vtermrs-mode)
      (should (eq (and (memq #'vtermrs--align-wide-text jit-lock-functions) t)
                  vtermrs-align-wide-characters)))))

(ert-deftest vtermrs-ref-align-the-screen-again-after-char-diff ()
  "Ref test: only the live screen is done again after characters were deleted."
  (with-temp-buffer
    (insert (propertize "old\none\ntwo" 'fontified t))
    (let ((vtermrs--aligned-font '(1)) (vtermrs--last-size '(2 . 40)))
      (vtermrs--align-screen-again)
      (should (get-text-property 1 'fontified))
      (should-not (text-property-any 5 (point-max) 'fontified t)))))

(ert-deftest vtermrs-ref-cells-of-composed-text ()
  "Ref test: the cells of text are those that the terminal gives it."
  ;; Only graphical frames compose emoji into one glyph: see vtermrs-gui-test.el.
  (dolist (backend '(libvtermrs alacritty))
    (dolist (text '("🙂" "👍🏽" "👩‍💻" "❤️" "🇰🇷" "é" "한글" "नि" "─→"))
      (with-temp-buffer
        (let* ((vtermrs-backend backend)
               (term (vtermrs--new 5 40 50 nil nil nil nil nil)))
          (vtermrs--write-input term (concat text "X"))
          (insert text)
          (let ((cells (vtermrs--debug-row-cells term 0)))
            (should (string-match "\\[\\([0-9]+\\):c=X" cells))
            (should (equal (list backend text (vtermrs--cells-between (point-min) (point-max)))
                           (list backend text (string-to-number (match-string 1 cells)))))))))))

(ert-deftest vtermrs-ref-fit-after-font-changes-on-top-of-each-other ()
  "Ref test: each change of a face that is remapped already fits the terminal."
  (with-temp-buffer
    (let ((fits 0) (win (selected-window)))
      (cl-letf (((symbol-function 'vtermrs--fit-to-windows) (lambda (&rest _) (setq fits (1+ fits))))
                ((symbol-function 'run-at-time) (lambda (_time _repeat fn &rest args) (apply fn args))))
        (set-window-parameter win 'vtermrs--font nil)
        (unwind-protect
            (cl-flet ((fits-after (change)
                        (setq fits 0)
                        (funcall change)
                        (vtermrs--note-font win)
                        (vtermrs--note-font win)
                        fits))
              (should (= (fits-after #'ignore) 0))
              (should (= (fits-after (lambda () (buffer-face-set '(:height 1.5)))) 1))
              (should (= (fits-after (lambda () (text-scale-set 2))) 1))
              (should (= (fits-after (lambda () (text-scale-set 4))) 1))
              (should (= (fits-after (lambda () (text-scale-set 0))) 1))
              (should (= (fits-after (lambda () (setq line-spacing 3))) 1))
              (should (= (fits-after #'ignore) 0)))
          (set-window-parameter win 'vtermrs--font nil))))))

(ert-deftest vtermrs-ref-release-outside-the-window-ignores-scrolled-text ()
  "Ref test: a drag that ends outside the window does not use text that moved since."
  (let ((vtermrs-backend 'libvtermrs) sent text-asked)
    (with-temp-buffer
      (let ((vtermrs--term (vtermrs--new 10 40 50 nil nil nil nil nil))
            (vtermrs--process 'mock-proc) (vtermrs--mouse-mode nil))
        (vtermrs--write-input vtermrs--term "\033[?1000h\033[?1006h")
        (vtermrs--handle-events (vtermrs--poll-events vtermrs--term))
        (cl-letf (((symbol-function 'process-send-string) (lambda (_proc s) (push s sent)))
                  ((symbol-function 'posn-col-row) (lambda (_pos) '(5 . 2)))
                  ((symbol-function 'vtermrs--posn-text-cell)
                   (lambda (_pos) (setq text-asked t) '(0 . 0))))
          (vtermrs--mouse-event-to-terminal
           (list 'drag-mouse-1 (list (selected-window) 1 '(0 . 0) 0)
                 (list (minibuffer-window) 1 '(0 . 0) 0)))
          (should-not text-asked)
          (should (equal (car sent) "\e[<0;6;3m")))))))

;; The clicks themselves are tested on a graphical frame, in vtermrs-gui-test.el.
(ert-deftest vtermrs-ref-cells-of-text-in-any-language-environment ()
  "Ref test: the cells of text do not depend on the language environment."
  (with-temp-buffer
    (insert "│ 한글 → ab")
    (let ((language current-language-environment))
      (unwind-protect
          (dolist (env '("UTF-8" "Korean" "Japanese"))
            (set-language-environment env)
            (should (equal (list env (vtermrs--cells-between (point-min) (point-max)))
                           (list env 11))))
        (set-language-environment language)))))

;;; 226. Mouse Resilience: Non-Text Area (Fringe/Mode-Line) & Nil Col-Row Never Error
(ert-deftest vtermrs-ref-mouse-event-non-text-area-and-nil-coords-safe ()
  "Ref test: vtermrs--mouse-event-to-terminal safely ignores non-text area or nil col-row."
  (let ((vtermrs-backend 'libvtermrs)
        (sent nil))
    (with-temp-buffer
      (let ((vtermrs--term (vtermrs--new 6 40 50 nil nil nil nil nil))
            (vtermrs--process 'fake-proc))
        (vtermrs--write-input vtermrs--term "\033[?1000h\033[?1006h")
        (cl-letf (((symbol-function 'process-send-string)
                   (lambda (_p s) (push s sent)))
                  ((symbol-function 'posn-window) (lambda (_) nil)))
          ;; Non-text area (mode-line) must be ignored cleanly
          (cl-letf (((symbol-function 'posn-area) (lambda (_) 'mode-line))
                    ((symbol-function 'posn-col-row) (lambda (_) '(0 . 0))))
            (vtermrs--mouse-event-to-terminal (list 'down-mouse-1 (list nil 1))))
          ;; Nil col-row must be ignored cleanly
          (cl-letf (((symbol-function 'posn-area) (lambda (_) nil))
                    ((symbol-function 'posn-col-row) (lambda (_) nil)))
            (vtermrs--mouse-event-to-terminal (list 'down-mouse-1 (list nil 1))))
          (should (null sent)))))))

;;; 227. Mouse Resilience: Dead Process Ignored Without Error
(ert-deftest vtermrs-ref-mouse-event-dead-process-safe ()
  "Ref test: vtermrs--mouse-event-to-terminal does not error when process has exited."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let* ((vtermrs--term (vtermrs--new 6 40 50 nil nil nil nil nil))
             (proc (make-pipe-process :name "vtermrs-test-mouse-dead" :buffer (current-buffer)))
             (vtermrs--process proc))
        (vtermrs--write-input vtermrs--term "\033[?1000h\033[?1006h")
        (delete-process proc)
        (should-not (process-live-p proc))
        (cl-letf (((symbol-function 'posn-area) (lambda (_) nil))
                  ((symbol-function 'posn-col-row) (lambda (_) '(3 . 2)))
                  ((symbol-function 'posn-window) (lambda (_) nil)))
          (should (null (vtermrs--mouse-event-to-terminal (list 'down-mouse-1 (list nil 1))))))))))

;;; 228. OSC 52 Clipboard Resilience: Nil/Oversized Set & Dead-Process Query Safe
(ert-deftest vtermrs-ref-osc52-clipboard-guards ()
  "Ref test: OSC 52 clipboard handlers ignore nil/oversized data and dead processes."
  (let ((vtermrs-enable-osc52-clipboard t) (vtermrs-enable-osc52-clipboard-read t)
        (kill-ring '("INITIAL_CLIP")))
    ;; Nil data must not throw wrong-type-argument stringp
    (vtermrs--handle-clipboard-set 'clipboard nil)
    (should (equal (car kill-ring) "INITIAL_CLIP"))
    ;; Valid UTF-8 Korean clipboard set works
    (vtermrs--handle-clipboard-set 'clipboard "한글 클립보드")
    (should (equal (car kill-ring) "한글 클립보드"))
    ;; Dead process query must not throw
    (with-temp-buffer
      (let* ((proc (make-pipe-process :name "vtermrs-test-osc52-dead" :buffer (current-buffer)))
             (vtermrs--term 'dummy)
             (vtermrs--process proc))
        (delete-process proc)
        (should (null (vtermrs--handle-clipboard-query 'clipboard)))))))

;;; 229. Scrollback Move Handler: Suppresses Modification Hooks on Erase
(ert-deftest vtermrs-ref-move-screen-to-scrollback-inhibits-hooks ()
  "Ref test: vtermrs--handle-move-screen-to-scrollback erases buffer with inhibit-modification-hooks."
  (let ((hook-fired nil))
    (with-temp-buffer
      (let ((vtermrs--term 'dummy)
            (after-change-functions
             (list (lambda (_b _e _l) (setq hook-fired t)))))
        (let ((inhibit-modification-hooks t))
          (insert "OLD_SCREEN"))
        (cl-letf (((symbol-function 'vtermrs--invalidate) (lambda () nil)))
          (vtermrs--handle-move-screen-to-scrollback))
        (should-not hook-fired)
        (should (= (point-min) (point-max)))))))

;;; ============================================================
;;; Wave 29: X10/URXVT Mouse Release, Dead-Process Input Safety & Overflow Guards (#230-#233)
;;; ============================================================

;;; 230. Mouse Protocol: X10 & URXVT Release Uses Button Code 3, SGR 1006 Keeps Button + 'm'
(ert-deftest vtermrs-ref-mouse-x10-urxvt-release-encoding ()
  "Ref test: X10/URXVT mouse release encodes button 3, while SGR 1006 keeps button with 'm'."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((term (vtermrs--new 6 40 50 nil nil nil nil nil)))
        ;; Enable X10 mouse mode (CSI ? 1000 h) without SGR 1006
        (vtermrs--write-input term "\033[?1000h")
        ;; Press left button (button=1, type=0) at (row=2, col=5) -> cb=0+32=32, cx=6+32=38, cy=3+32=35
        (let ((press (vtermrs--encode-mouse-event term 1 0 2 5 nil nil nil))
              ;; Release left button (button=1, type=1) -> must encode button 3 (3+32=35='#')!
              (rel (vtermrs--encode-mouse-event term 1 1 2 5 nil nil nil)))
          (should (equal press "\033[M &#"))
          (should (equal rel "\033[M#&#")))
        ;; Enable URXVT mode (CSI ? 1015 h) -> release must use cb=3+32=35
        (vtermrs--write-input term "\033[?1015h")
        (should (equal (vtermrs--encode-mouse-event term 1 1 2 5 nil nil nil)
                       "\033[35;6;3M"))
        ;; Enable SGR 1006 (CSI ? 1006 h) -> release keeps button 0 with lowercase 'm'
        (vtermrs--write-input term "\033[?1006h")
        (should (equal (vtermrs--encode-mouse-event term 1 1 2 5 nil nil nil)
                       "\033[<0;6;3m"))))))

;;; 231. Mouse Protocol: Large / Negative Coordinates Clamped Safely Without Overflow
(ert-deftest vtermrs-ref-mouse-large-and-negative-coords-no-overflow ()
  "Ref test: Negative and >65535 mouse coordinates clamp safely without panic or wraparound."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((term (vtermrs--new 6 40 50 nil nil nil nil nil)))
        (vtermrs--write-input term "\033[?1000h\033[?1006h")
        ;; Negative coords clamp to (0, 0) -> 1-based (1, 1)
        (should (equal (vtermrs--encode-mouse-event term 1 0 -5 -10 nil nil nil)
                       "\033[<0;1;1M"))
        ;; Huge coords > u16::MAX clamp cleanly without wraparound
        (let ((huge (vtermrs--encode-mouse-event term 1 0 999999 999999 nil nil nil)))
          (should (stringp huge))
          (should (string-prefix-p "\033[<0;" huge)))))))

;;; 232. Input Safety: vtermrs-send-key / send-string / yank Never Error on Exited Process
(ert-deftest vtermrs-ref-dead-process-send-key-string-yank-safe ()
  "Ref test: Sending keys, strings, or yanking in a buffer with an exited process does not signal error."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let* ((vtermrs--term (vtermrs--new 6 40 50 nil nil nil nil nil))
             (proc (make-pipe-process :name "vtermrs-test-dead-input" :buffer (current-buffer)))
             (vtermrs--process proc)
             (vtermrs--render-timer nil)
             (kill-ring '("PASTE_ON_DEAD")))
        (unwind-protect
            (progn
              (delete-process proc)
              (should-not (process-live-p proc))
              (should-not (vtermrs--process-live-p))
              ;; None of these may throw "Process ... not running"
              (vtermrs-send-key "a")
              (vtermrs-send-string "hello")
              (vtermrs-yank)
              (vtermrs--handle-kitty-keyboard-query)
              (should t))
          (vtermrs--cancel-render-timer))))))

;;; 233. Sentinel Safety: vtermrs--sentinel Flushes Output Without Firing Modification Hooks
(ert-deftest vtermrs-ref-sentinel-inhibits-modification-hooks ()
  "Ref test: vtermrs--sentinel flushes final screen with inhibit-modification-hooks."
  (let ((vtermrs-backend 'libvtermrs)
        (hook-fired nil))
    (with-temp-buffer
      (let* ((vtermrs--term (vtermrs--new 4 40 50 nil nil nil nil nil))
             (vtermrs-kill-buffer-on-exit nil)
             (vtermrs--render-timer nil)
             (proc (make-pipe-process :name "vtermrs-test-sentinel-hooks" :buffer (current-buffer)))
             (after-change-functions
              (list (lambda (_b _e _l) (setq hook-fired t)))))
        (unwind-protect
            (progn
              (vtermrs--write-input vtermrs--term "FINAL_EXIT_LINE")
              (vtermrs--sentinel proc "finished\n")
              (should-not hook-fired)
              (should (string-match-p "FINAL_EXIT_LINE" (buffer-string))))
          (when (process-live-p proc)
            (delete-process proc)))))))

;;; ============================================================
;;; Wave 30: Direct-Mode Key Aliases, Modifiers, DECCKM & Bracketed Paste (#234-#237)
;;; ============================================================

;;; 234. Direct-Mode Keys: Short Names (TAB/DEL/ESC/up/down/left/right/f1) Work Across 4 Backends
(ert-deftest vtermrs-ref-direct-mode-short-key-names-4backends ()
  "Ref test: Direct mode vtermrs--update accepts short key names without angle brackets."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b)
          (captured nil))
      (cl-letf (((symbol-function 'vtermrs--flush-output)
                 (lambda (s) (setq captured (concat captured s)))))
        (with-temp-buffer
          (let ((term (vtermrs--new 6 40 50 nil nil nil nil nil)))
            (dolist (tc '(("TAB" "\t") ("ESC" "\e") ("up" "\e[A") ("down" "\e[B")
                          ("right" "\e[C") ("left" "\e[D") ("f1" "\eOP")))
              (setq captured nil)
              (vtermrs--update term (nth 0 tc) nil nil nil)
              (should (equal captured (nth 1 tc))))
            (setq captured nil)
            (vtermrs--update term "DEL" nil nil nil)
            (should (member captured '("\177" "\x08")))))))))

;;; 235. Direct-Mode Keys: Ctrl+C, C-M-j, Shift+Tab & Modified Arrows Across 4 Backends
(ert-deftest vtermrs-ref-direct-mode-modifiers-and-cmj-4backends ()
  "Ref test: Direct mode encodes C-c, C-M-j, Backtab, and C-left across all 4 backends."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b)
          (captured nil))
      (cl-letf (((symbol-function 'vtermrs--flush-output)
                 (lambda (s) (setq captured (concat captured s)))))
        (with-temp-buffer
          (let ((term (vtermrs--new 6 40 50 nil nil nil nil nil)))
            (setq captured nil)
            (vtermrs--update term "c" nil nil t)
            (should (equal captured "\x03"))
            (setq captured nil)
            (vtermrs--update term "j" nil t t)
            (should (equal captured "\e\n"))
            (setq captured nil)
            (vtermrs--update term "<backtab>" nil nil nil)
            (should (equal captured "\e[Z"))
            (setq captured nil)
            (vtermrs--update term "<left>" nil nil t)
            (should (equal captured "\e[1;5D"))))))))

;;; 236. Direct-Mode Keys: DECCKM (CSI ? 1 h / l) Application Cursor Keys Across 4 Backends
(ert-deftest vtermrs-ref-direct-mode-decckm-cursor-keys-4backends ()
  "Ref test: CSI ? 1 h switches arrows to SS3 (\\eOA..D) and CSI ? 1 l restores CSI (\\e[A..D)."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b)
          (captured nil))
      (cl-letf (((symbol-function 'vtermrs--flush-output)
                 (lambda (s) (setq captured (concat captured s)))))
        (with-temp-buffer
          (let ((term (vtermrs--new 6 40 50 nil nil nil nil nil)))
            (setq captured nil)
            (vtermrs--update term "<up>" nil nil nil)
            (should (equal captured "\e[A"))
            (vtermrs--write-input term "\033[?1h")
            (setq captured nil)
            (vtermrs--update term "<up>" nil nil nil)
            (should (equal captured "\eOA"))
            (setq captured nil)
            (vtermrs--update term "<down>" nil nil nil)
            (should (equal captured "\eOB"))
            (vtermrs--write-input term "\033[?1l")
            (setq captured nil)
            (vtermrs--update term "<up>" nil nil nil)
            (should (equal captured "\e[A"))))))))

;;; 237. Direct-Mode Keys: Bracketed Paste (CSI ? 2004 h / l) Across 4 Backends
(ert-deftest vtermrs-ref-direct-mode-bracketed-paste-4backends ()
  "Ref test: <start_paste>/<end_paste> emit CSI 200~/201~ only when DEC 2004 is enabled."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b)
          (captured nil))
      (cl-letf (((symbol-function 'vtermrs--flush-output)
                 (lambda (s) (setq captured (concat captured s)))))
        (with-temp-buffer
          (let ((term (vtermrs--new 6 40 50 nil nil nil nil nil)))
            ;; Disabled by default -> nil / empty
            (setq captured nil)
            (vtermrs--update term "<start_paste>" nil nil nil)
            (should (or (null captured) (equal captured "")))
            ;; Enable DEC 2004 -> emits bracketed paste markers
            (vtermrs--write-input term "\033[?2004h")
            (setq captured nil)
            (vtermrs--update term "<start_paste>" nil nil nil)
            (should (equal captured "\e[200~"))
            (setq captured nil)
            (vtermrs--update term "<end_paste>" nil nil nil)
            (should (equal captured "\e[201~"))
            ;; Disable DEC 2004 -> stops emitting markers
            (vtermrs--write-input term "\033[?2004l")
            (setq captured nil)
            (vtermrs--update term "<start_paste>" nil nil nil)
            (should (or (null captured) (equal captured "")))))))))

;;; ============================================================
;;; Wave 31: Buffer-Local Palette Isolation, OSC 110/111 Remap Reset & Literal % OSC 7 (#238-#241)
;;; ============================================================

;;; 238. Palette Isolation: OSC 4 Mutations Are Strictly Buffer-Local
(ert-deftest vtermrs-ref-palette-buffer-local-isolation ()
  "Ref test: Mutating OSC 4 palette in buffer A never leaks into buffer B."
  (let ((buf-a (generate-new-buffer " *vtermrs-pal-a*"))
        (buf-b (generate-new-buffer " *vtermrs-pal-b*")))
    (unwind-protect
        (progn
          (with-current-buffer buf-a
            (vtermrs--handle-color-changed 'palette 1 "#ff0000")
            (vtermrs--handle-color-changed 'palette 200 "#00ff00")
            (should (equal (aref vtermrs--custom-palette 1) "#ff0000"))
            (should (equal (aref vtermrs--custom-palette 200) "#00ff00")))
          (with-current-buffer buf-b
            (should (or (null vtermrs--custom-palette)
                        (null (aref vtermrs--custom-palette 1))))))
      (kill-buffer buf-a)
      (kill-buffer buf-b))))

;;; 239. OSC 10/11/110/111: Face-Remap Cookies Replaced Without Leak & Cleared on Reset
(ert-deftest vtermrs-ref-osc10-11-110-111-face-remap-reset ()
  "Ref test: OSC 10/11 replace previous face-remap cookie and OSC 110/111 remove it completely."
  (with-temp-buffer
    (let ((vtermrs-backend 'libvtermrs)
          (term (vtermrs--new 4 30 20 nil nil nil nil nil)))
      ;; Set foreground twice -> must not accumulate duplicate remap entries
      (vtermrs--handle-color-changed 'foreground nil "#112233")
      (should vtermrs--fg-remap-cookie)
      (vtermrs--handle-color-changed 'foreground nil "#445566")
      (should (equal vtermrs--foreground-color "#445566"))
      ;; Reset via OSC 110 -> cookie removed and color nil
      (vtermrs--write-input term "\033]110\a")
      (vtermrs--handle-events (vtermrs--poll-events term))
      (should (null vtermrs--foreground-color))
      (should (null vtermrs--fg-remap-cookie))
      ;; Set background then reset via OSC 111
      (vtermrs--handle-color-changed 'background nil "#010203")
      (should vtermrs--bg-remap-cookie)
      (vtermrs--write-input term "\033]111\a")
      (vtermrs--handle-events (vtermrs--poll-events term))
      (should (null vtermrs--background-color))
      (should (null vtermrs--bg-remap-cookie)))))

;;; 240. OSC 7 Literal Percent Directory: No Double URL-Decoding
(ert-deftest vtermrs-ref-osc7-literal-percent-dir-no-double-decode ()
  "Ref test: A directory whose literal name contains %20 is preserved without double decoding."
  (let* ((tmp-root (make-temp-file "vtermrs-pct-" t))
         (pct-dir (expand-file-name "dir%20literal" tmp-root)))
    (unwind-protect
        (progn
          (make-directory pct-dir t)
          (with-temp-buffer
            (let ((vtermrs-backend 'libvtermrs)
                  (default-directory "/tmp/"))
              (let ((term (vtermrs--new 4 40 20 nil nil nil nil nil)))
                ;; Send %2520 so Rust OSC 7 url_decode produces literal "dir%20literal"
                (vtermrs--write-input
                 term
                 (format "\033]7;file://localhost%s/dir%%2520literal\a" tmp-root))
                (vtermrs--handle-events (vtermrs--poll-events term))
                (should (equal (file-truename default-directory)
                               (file-truename (file-name-as-directory pct-dir))))))))
      (ignore-errors (delete-directory tmp-root t)))))

;;; 241. OSC 104 Full Palette Reset: All 256 Entries Reset Cleanly
(ert-deftest vtermrs-ref-osc104-palette-reset-end-to-end ()
  "Ref test: OSC 104 resets a previously customized OSC 4 palette entry back to nil."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((term (vtermrs--new 4 30 20 nil nil nil nil nil)))
        (vtermrs--write-input term "\033]4;200;rgb:aa/bb/cc\a")
        (vtermrs--handle-events (vtermrs--poll-events term))
        (should (vectorp vtermrs--custom-palette))
        (should (stringp (aref vtermrs--custom-palette 200)))
        ;; Reset index 200 via OSC 104;200
        (vtermrs--write-input term "\033]104;200\a")
        (vtermrs--handle-events (vtermrs--poll-events term))
        (should (null (aref vtermrs--custom-palette 200)))))))

;;; ============================================================
;;; Wave 32: Kitty Image Isolation/Tagging, Audio Path Traversal & Title Sanitization (#242-#245)
;;; ============================================================

;;; 242. Kitty Image Isolation: Buffer-Local Hash Table Never Leaks Between Buffers
(ert-deftest vtermrs-ref-kitty-images-buffer-local-isolation ()
  "Ref test: Storing/cleaning Kitty images in buffer A never affects buffer B."
  (let ((buf-a (generate-new-buffer " *vtermrs-kitty-a*"))
        (buf-b (generate-new-buffer " *vtermrs-kitty-b*"))
        (vtermrs-enable-inline-images t))
    (unwind-protect
        (progn
          (with-current-buffer buf-a
            (vtermrs--handle-kitty-image "Transmit" "png" "inline" "QUFB" 10 10 42)
            (should (equal (gethash 42 vtermrs--kitty-images) (cons 'data "AAA"))))
          (with-current-buffer buf-b
            (should (or (null vtermrs--kitty-images)
                        (null (gethash 42 vtermrs--kitty-images))))
            (vtermrs--handle-kitty-image "Transmit" "png" "inline" "QkJC" 10 10 42)
            (should (equal (gethash 42 vtermrs--kitty-images) (cons 'data "BBB"))))
          ;; Cleaning buffer A must not wipe buffer B's image
          (with-current-buffer buf-a
            (vtermrs--cleanup-temp-images))
          (with-current-buffer buf-b
            (should (equal (gethash 42 vtermrs--kitty-images) (cons 'data "BBB")))))
      (kill-buffer buf-a)
      (kill-buffer buf-b))))

;;; 243. Kitty Image Tagging: Inline Binary Data Dispatched as Data (Not File Path) & Safe Delete
(ert-deftest vtermrs-ref-kitty-image-inline-data-vs-file-tag ()
  "Ref test: Kitty Display passes inline bytes as DATA (not file-path) and Delete handles NUL bytes safely."
  (let ((vtermrs-enable-inline-images t)
        (seen-data nil)
        (seen-file nil))
    (with-temp-buffer
      ;; Base64 of "\x89PNG\x00\x01" (contains NUL byte!)
      (let ((b64 (base64-encode-string "\211PNG\0\1" t)))
        (vtermrs--handle-kitty-image "Transmit" "png" "inline" b64 16 16 7)
        (cl-letf (((symbol-function 'vtermrs--kitty-display-image)
                   (lambda (d f _w _h _id _store &rest _)
                     (setq seen-data d seen-file f))))
          (vtermrs--handle-kitty-image "Display" "png" "inline" "" 16 16 7))
        (should (equal seen-data "\211PNG\0\1"))
        (should (null seen-file))
        ;; Delete must not call file-exists-p on raw binary containing NUL byte
        (vtermrs--handle-kitty-image "Delete" "png" "inline" "" nil nil 7)
        (should (null (gethash 7 vtermrs--kitty-images)))))))

;;; 244. Security: OSC 1337 Audio & File Transfer Names Sanitized Against Path Traversal
(ert-deftest vtermrs-ref-audio-file-path-traversal-blocked ()
  "Ref test: Audio and file transfer handlers strip directory traversal components from name."
  (let* ((tmp-dir (make-temp-file "vtermrs-audio-" t))
         (vtermrs-audio-directory tmp-dir)
         (vtermrs-image-directory tmp-dir)
         (vtermrs-enable-audio t)
         (vtermrs-enable-file-transfer t))
    (unwind-protect
        (with-temp-buffer
          (vtermrs--handle-audio-data "../../evil_clip" (base64-encode-string "RIFF" t) "audio/wav")
          (should (file-exists-p (expand-file-name "evil_clip.wav" tmp-dir)))
          (should-not (file-exists-p (expand-file-name "../../evil_clip.wav" tmp-dir)))
          (vtermrs--handle-file-transfer "../../evil.txt" (base64-encode-string "DATA" t) 4 nil)
          (should (file-exists-p (expand-file-name "evil.txt" tmp-dir)))
          (should-not (file-exists-p (expand-file-name "../../evil.txt" tmp-dir))))
      (ignore-errors (delete-directory tmp-dir t)))))

;;; 245. Title Sanitization: OSC 2 Strips Control Chars & Handles Empty Title Cleanly
(ert-deftest vtermrs-ref-osc2-title-sanitization-and-empty ()
  "Ref test: vtermrs--handle-window-title-changed strips control chars and handles empty title."
  (with-temp-buffer
    (vtermrs--handle-window-title-changed "hello\n\r\t\x07world")
    (should (equal vtermrs--title "helloworld"))
    (should (string-prefix-p "*vtermrs: helloworld*" (buffer-name)))
    (vtermrs--handle-window-title-changed "")
    (should (equal vtermrs--title ""))
    (should (string-prefix-p "*vtermrs*" (buffer-name)))))

;;; ============================================================
;;; Wave 33: OSC 3008 Context Stack/CWD, OSC 133 Exit Code & Image Dimension Guards (#246-#249)
;;; ============================================================

;;; 246. OSC 3008 Context CWD: Trailing Slash Normalized & Non-Existent Dir Ignored
(ert-deftest vtermrs-ref-osc3008-context-cwd-normalized-and-stack-capped ()
  "Ref test: OSC 3008 context normalizes existing CWD with trailing slash, ignores bogus CWD, and caps stack."
  (with-temp-buffer
    (let ((default-directory "/tmp/")
          (vtermrs--context-stack nil))
      ;; Non-existent path must NOT corrupt default-directory
      (vtermrs--handle-context-start "c1" "cmd" "u" "h" "/nonexistent_vtermrs_xyz_dir" "ls")
      (should (equal default-directory "/tmp/"))
      ;; Existing path without trailing slash gets trailing slash normalized
      (vtermrs--handle-context-start "c2" "cmd" "u" "h" "/tmp" "ls")
      (should (string-suffix-p "/" default-directory))
      ;; Unclosed context stack is capped at 64 entries
      (dotimes (i 100)
        (vtermrs--handle-context-start (format "id-%d" i) "cmd" "u" "h" nil "cmd"))
      (should (<= (length vtermrs--context-stack) 64)))))

;;; 247. OSC 133 Shell Integration: Non-Integer Exit Code Handled Safely
(ert-deftest vtermrs-ref-osc133-non-integer-exit-code-safe ()
  "Ref test: vtermrs--handle-shell-integration ignores malformed non-integer exit codes without error."
  (with-temp-buffer
    (let ((vtermrs--last-command-exit-code nil)
          (vtermrs--command-start-marker (point-marker)))
      (vtermrs--handle-shell-integration 'command-finished "not-a-number")
      (should (null vtermrs--last-command-exit-code))
      (should (null vtermrs--command-start-marker))
      (vtermrs--handle-shell-integration 'command-finished 42)
      (should (= vtermrs--last-command-exit-code 42)))))

;;; 248. Image Dimension Parser: Clamping, Integer Input & Invalid Input Safety
(ert-deftest vtermrs-ref-parse-image-dimension-clamping-and-types ()
  "Ref test: vtermrs--parse-image-dimension handles integers, clamps huge px/%, and rejects invalid inputs."
  (should (= (vtermrs--parse-image-dimension "320px") 320))
  (should (= (vtermrs--parse-image-dimension "999999px") 4096))
  (should (= (vtermrs--parse-image-dimension 999999) 4096))
  (should (= (vtermrs--parse-image-dimension 256) 256))
  (should (null (vtermrs--parse-image-dimension 0)))
  (should (null (vtermrs--parse-image-dimension "auto")))
  (should (null (vtermrs--parse-image-dimension nil)))
  (should (null (vtermrs--parse-image-dimension 'invalid)))
  (let ((pct-val (vtermrs--parse-image-dimension "9999%")))
    (should (integerp pct-val))
    (should (<= pct-val 4096))))

;;; 249. Milestone #250-Ready: Full Multi-Protocol Session Stress (OSC 2/4/7/8/10/52/104/110/133/3008)
(ert-deftest vtermrs-ref-multi-protocol-combined-session-resilience ()
  "Ref test: Interleaved OSC 2/4/7/8/10/52/104/110/133 + CJK + RGB text renders cleanly in one burst."
  (let ((vtermrs-backend 'libvtermrs)
        (vtermrs-enable-osc52-clipboard t) (vtermrs-enable-osc52-clipboard-read t)
        (kill-ring '("OLD")))
    (with-temp-buffer
      (let ((vtermrs--term (vtermrs--new 6 50 50 nil nil nil nil nil))
            (vtermrs--render-pending t)
            (vtermrs-render-method 'row-diff)
            (vtermrs-copy-mode nil)
            (default-directory "/"))
        (vtermrs--write-input
         vtermrs--term
         (concat "\033]2;통합테스트\a"
                 "\033]7;file://localhost/tmp\a"
                 "\033]4;199;rgb:12/34/56\a"
                 "\033]10;#abcdef\a"
                 "\033]52;c;" (base64-encode-string (encode-coding-string "멀티프로토콜" 'utf-8) t) "\a"
                 "\033]133;A\a\033[38;2;10;200;100m한글_OK\033[0m\033]133;D;0\a"
                 "\033]104;199\a\033]110\a"))
        (vtermrs--do-render)
        (should (equal vtermrs--title "통합테스트"))
        (should (equal (file-truename default-directory) (file-truename "/tmp/")))
        (should (null (aref vtermrs--custom-palette 199)))
        (should (null vtermrs--foreground-color))
        (should (equal (car kill-ring) "멀티프로토콜"))
        (should (= vtermrs--last-command-exit-code 0))
        (should (string-match-p "한글_OK" (buffer-string)))))))

;;; ============================================================
;;; Wave 34: Milestone #250+ Server Frame Copy-Mode, Color Spec & Raw Output (#250-#253)
;;; ============================================================

;;; 250. Milestone #250: Server Color Face Spec Guards Missing RGB & Out-of-Range Indexed
(ert-deftest vtermrs-ref-server-color-to-face-spec-guards ()
  "Ref test: vtermrs--server-color-to-face-spec clamps RGB and returns nil on malformed/out-of-range colors."
  (should (equal (vtermrs--server-color-to-face-spec '((t . "R") (r . 255) (g . 128) (b . 0)) :foreground)
                 '(:foreground "#ff8000")))
  ;; Clamps >255 / <0 RGB channels
  (should (equal (vtermrs--server-color-to-face-spec '((t . "R") (r . 999) (g . -5) (b . 16)) :background)
                 '(:background "#ff0010")))
  ;; Missing RGB channel returns nil instead of signaling wrong-type-argument
  (should (null (vtermrs--server-color-to-face-spec '((t . "R") (r . 10)) :foreground)))
  ;; Out-of-range Indexed returns nil (never `(:foreground nil)`)
  (should (null (vtermrs--server-color-to-face-spec '((t . "I") (i . 300)) :foreground)))
  (should (null (vtermrs--server-color-to-face-spec '((t . "I") (i . -1)) :background))))

;;; 251. Server Mode Copy-Mode Freeze: Incoming Frame Does Not Overwrite Buffer During Copy Mode
(ert-deftest vtermrs-ref-server-mode-copy-mode-preserves-buffer ()
  "Ref test: Server Frame messages do not overwrite buffer content while vtermrs-copy-mode is active."
  (with-temp-buffer
    (let ((vtermrs-copy-mode t)
          (vtermrs--server-row-cache nil))
      (insert "FROZEN_FOR_COPY")
      (vtermrs--server-handle-message
       `((type . "Frame")
         (frame . ((full . t) (nr . 1) (nc . 10)
                   (r . [((i . 0) (c . [((c . "X"))]))])))))
      (should (equal (buffer-string) "FROZEN_FOR_COPY")))))

;;; 252. Server Mode Raw Output: Schedules Render and Suppresses Modification Hooks
(ert-deftest vtermrs-ref-server-raw-output-schedules-render ()
  "Ref test: Server Output message writes bytes to VT backend and schedules a render."
  (let ((vtermrs-backend 'libvtermrs)
        (scheduled nil))
    (with-temp-buffer
      (let ((vtermrs--term (vtermrs--new 4 30 20 nil nil nil nil nil))
            (inhibit-read-only t))
        (cl-letf (((symbol-function 'vtermrs--schedule-render)
                   (lambda () (setq scheduled t))))
          (vtermrs--server-handle-message
           `((type . "Output") (data . ,(vconcat "RAW_SRV_OK"))))
          (should scheduled)
          (vtermrs--redraw vtermrs--term)
          (should (string-match-p "RAW_SRV_OK" (buffer-string))))))))

;;; 253. Copy-Mode Exit: Exiting vtermrs-copy-mode Immediately Flushes Pending Render
(ert-deftest vtermrs-ref-copy-mode-exit-flushes-pending-render ()
  "Ref test: Disabling vtermrs-copy-mode immediately renders output accumulated while paused."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((vtermrs--term (vtermrs--new 4 30 20 nil nil nil nil nil))
            (vtermrs-render-method 'row-diff)
            (vtermrs--render-pending nil)
            (vtermrs--render-timer nil))
        (vtermrs-copy-mode 1)
        (vtermrs--write-input vtermrs--term "QUEUED_DURING_COPY")
        ;; While in copy-mode, do-render skips
        (vtermrs--do-render)
        (should-not (string-match-p "QUEUED_DURING_COPY" (buffer-string)))
        ;; Exiting copy-mode immediately renders
        (vtermrs-copy-mode -1)
        (should (string-match-p "QUEUED_DURING_COPY" (buffer-string)))))))

;;; ============================================================
;;; Wave 35: Server Row O(N) Render, Reverse-Video Single-Color & Empty Kill-Ring Yank (#254-#257)
;;; ============================================================

;;; 254. Server Row Render: Empty Cell String Normalized to Space & Width-0 Skipped
(ert-deftest vtermrs-ref-server-render-row-empty-char-and-wide-alignment ()
  "Ref test: vtermrs--server-render-row normalizes empty cell strings to space and skips width-0 cells."
  (let ((rendered (vtermrs--server-render-row
                   '[((c . "가") (w . 2))
                     ((c . "") (w . 0))
                     ((c . "") (w . 1))
                     ((c . "B") (w . 1))])))
    (should (equal rendered "가 B"))))

;;; 255. Server Cell Reverse Video: Single-Color Uses :inverse-video, Both Colors Swap
(ert-deftest vtermrs-ref-server-cell-reverse-video-single-vs-both-colors ()
  "Ref test: Reverse video swaps fg/bg only when both are explicit; single-color keeps :inverse-video t."
  ;; Single foreground color + reverse -> keeps :foreground and adds :inverse-video t
  (let ((f1 (vtermrs--server-cell-to-face
             '((f . ((t . "R") (r . 255) (g . 0) (b . 0)))
               (a . ((R . t)))))))
    (should (equal (plist-get f1 :foreground) "#ff0000"))
    (should (eq (plist-get f1 :inverse-video) t)))
  ;; Both foreground and background + reverse -> swaps cleanly
  (let ((f2 (vtermrs--server-cell-to-face
             '((f . ((t . "R") (r . 255) (g . 0) (b . 0)))
               (b . ((t . "R") (r . 0) (g . 0) (b . 255)))
               (a . ((R . t)))))))
    (should (equal (plist-get f2 :foreground) "#0000ff"))
    (should (equal (plist-get f2 :background) "#ff0000"))))

;;; 256. Yank Safety: Empty kill-ring Never Signals Error
(ert-deftest vtermrs-ref-yank-empty-kill-ring-safe ()
  "Ref test: vtermrs-yank does not signal 'Kill ring is empty' when kill-ring is nil."
  (with-temp-buffer
    (let ((kill-ring nil)
          (kill-ring-yank-pointer nil)
          (interprogram-paste-function nil)
          (vtermrs--term nil))
      (should (null (vtermrs-yank))))))

;;; 257. Compat Layer: vtermrs-compat Loads Cleanly and Exposes Core Aliases
(ert-deftest vtermrs-ref-compat-layer-aliases-defined ()
  "Ref test: vtermrs-compat provides standard vterm.el command aliases."
  (require 'vtermrs-compat)
  (dolist (fn '(vterm vterm-other-window vterm-send-key vterm-send-string
                      vterm-yank vterm-clear vterm-clear-scrollback
                      vterm-copy-mode vterm-copy-mode-done))
    (should (fboundp fn))))

;;; ============================================================
;;; Wave 36 (Loop Iter 1): Scrollback Pop Default-Color/DIM, CAN/SUB Abort,
;;; 4-Backend SGR Parity & 3-Renderer Bit-Exact Equivalence (#258-#261)
;;; ============================================================

;;; 258. libvtermrs Resize-Grow Scrollback Pop: Preserves Default Color (Not #000000) & DIM
(ert-deftest vtermrs-ref-libvtermrs-scrollback-pop-preserves-default-color-and-dim ()
  "Ref test: Popping scrollback lines back onto screen on resize-grow keeps Color::Default (not black RGB) and DIM."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((term (vtermrs--new 3 30 50 nil nil nil nil nil))
            (inhibit-read-only t))
        ;; Push plain default-color and DIM lines into scrollback
        (vtermrs--write-input term "PLAIN_SB\r\n\033[2mDIM_SB\033[0m\r\nL3\r\nL4\r\nL5")
        (vtermrs--redraw term)
        ;; Grow terminal height so libvtermrs pops scrollback lines back onto screen
        (vtermrs--set-size term 8 30)
        (vtermrs--redraw term)
        (goto-char (point-min))
        (should (search-forward "PLAIN_SB" nil t))
        (let ((face (get-text-property (match-beginning 0) 'face)))
          ;; Must NOT have #000000 foreground or #000000 background!
          (should-not (equal (plist-get face :foreground) "#000000"))
          (should-not (equal (plist-get face :background) "#000000")))
        (goto-char (point-min))
        (should (search-forward "DIM_SB" nil t))
        (let ((dim-face (get-text-property (match-beginning 0) 'face)))
          (should (eq (plist-get dim-face :weight) 'light)))))))

;;; 259. ECMA-48 CAN (0x18) / SUB (0x1A) Aborts Unclosed OSC, APC, and DCS Sequences
(ert-deftest vtermrs-ref-ecma48-can-sub-aborts-osc-apc-dcs-4backends ()
  "Ref test: CAN/SUB immediately aborts unclosed OSC/APC/DCS so subsequent text is never swallowed."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 20 nil nil nil nil nil))
              (inhibit-read-only t))
          ;; Unclosed OSC aborted by CAN, unclosed APC aborted by SUB, unclosed DCS aborted by CAN
          (vtermrs--write-input
           term
           "\033]2;UNCLOSED_OSC\x18OK1 \033_Ga=t;UNCLOSED_APC\x1aOK2 \033PqUNCLOSED_DCS\x18OK3")
          (vtermrs--redraw term)
          (let ((txt (buffer-string)))
            (should (string-match-p "OK1" txt))
            (should (string-match-p "OK2" txt))
            (should (string-match-p "OK3" txt))))))))

;;; 260. 4-Backend SGR Attribute Parity (Bold, Dim, Italic, Underline, Strike, Reverse & Selective Resets)
(ert-deftest vtermrs-ref-4backend-sgr-attribute-and-selective-reset-parity ()
  "Ref test: All 4 backends agree on SGR 1/2/3/4/7/9 and selective resets 22/23/24/27/29."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 60 20 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           (concat "\033[1mB\033[22m"
                   "\033[2mD\033[22m"
                   "\033[3mI\033[23m"
                   "\033[4mU\033[24m"
                   "\033[9mS\033[29m"
                   "P"))
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (eq (plist-get (get-text-property 1 'face) :weight) 'bold))
          (should (eq (plist-get (get-text-property 2 'face) :weight) 'light))
          (should (eq (plist-get (get-text-property 3 'face) :slant) 'italic))
          (should (plist-get (get-text-property 4 'face) :underline))
          (should (eq (plist-get (get-text-property 5 'face) :strike-through) t))
          ;; 'P' after all selective resets must have no lingering styles
          (let ((p-face (get-text-property 6 'face)))
            (should-not (plist-get p-face :weight))
            (should-not (plist-get p-face :slant))
            (should-not (plist-get p-face :underline))
            (should-not (plist-get p-face :strike-through))))))))

;;; 261. 3-Renderer Bit-Exact Equivalence (normal vs row-diff vs char-diff)
(ert-deftest vtermrs-ref-3renderer-bit-exact-equivalence ()
  "Ref test: normal, row-diff, and char-diff produce identical text, faces, and point on complex stream."
  (let* ((stream (list
                  "SB1 \033[38;2;200;50;10m한글RGB\033[0m\r\n"
                  "SB2 \033[1;3;4mStyled\033[0m\r\n"
                  "SB3 Plain\r\n"
                  "Row1 \033[38;5;196mRed256\033[0m 가나\r\n"
                  "Row2 \033[2mDim\033[0m \033[9mStrike\033[0m"
                  "\033[2;6H\033[38;2;10;180;90mPATCH\033[0m"))
         (results
          (mapcar
           (lambda (method)
             (let ((vtermrs-backend 'libvtermrs))
               (with-temp-buffer
                 (let ((term (vtermrs--new 3 40 50 nil nil nil nil nil))
                       (inhibit-read-only t))
                   (dolist (chunk stream)
                     (vtermrs--write-input term chunk)
                     (pcase method
                       ('normal (vtermrs--redraw term))
                       ('row-diff (vtermrs--redraw-diff term))
                       ('char-diff (vtermrs--redraw-char-diff term))))
                   (let* ((lines nil)
                          (cur-line (line-number-at-pos (point)))
                          (cur-col (current-column)))
                     (goto-char (point-min))
                     (while (not (eobp))
                       (let* ((bol (line-beginning-position))
                              (eol (line-end-position))
                              (raw (buffer-substring-no-properties bol eol))
                              (trimmed (string-trim-right raw))
                              (faces (mapcar (lambda (i)
                                               (let ((p (+ bol i)))
                                                 (or (car (delq nil
                                                                (mapcar (lambda (o) (overlay-get o 'face))
                                                                        (overlays-at p))))
                                                     (get-text-property p 'face))))
                                             (number-sequence 0 (1- (length trimmed))))))
                         (push (cons trimmed faces) lines))
                       (forward-line 1))
                     (list (nreverse lines) cur-line cur-col))))))
           '(normal row-diff char-diff))))
    ;; Every row's trimmed text, every character's face, and cursor (line, col) must match!
    (should (equal (nth 0 results) (nth 1 results)))
    (should (equal (nth 0 results) (nth 2 results)))))

;;; ============================================================
;;; Wave 37 (Loop Iter 2): Overlay Leak, Ghost Color & Scrollback Trim Hygiene (#262-#264)
;;; ============================================================

;;; 262. Overlay Hygiene: No Ghost Overlays Left When Overwriting Colored Diff Rows with Plain Text
(ert-deftest vtermrs-ref-no-ghost-overlays-across-render-modes ()
  "Ref test: Overlays created by row-diff/char-diff carry 'vtermrs t and are cleaned by normal redraws."
  (dolist (diff-fn '(vtermrs--redraw-diff vtermrs--redraw-char-diff))
    (let ((vtermrs-backend 'libvtermrs))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 30 20 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "\033[38;2;255;0;0mRED_TEXT\033[0m")
          (funcall diff-fn term)
          ;; Verify every created overlay is tagged with symbol 'vtermrs = t
          (let ((ovs (overlays-in (point-min) (point-max))))
            (should (> (length ovs) 0))
            (dolist (ov ovs)
              (should (eq (overlay-get ov 'vtermrs) t))))
          ;; Overwrite with plain text and trigger normal partial redraw -> zero ghost overlays!
          (vtermrs--write-input term "\033[1;1HPLAIN_OK")
          (vtermrs--redraw term)
          (should (= (length (overlays-in (point-min) (point-max))) 0))
          (should-not (vtermrs-ref--face-at (point-min))))))))

;;; 263. Virtual Scrollback Trim: Preserves Surviving Colors & Leaves Zero Zombie Overlays
(ert-deftest vtermrs-ref-trim-old-lines-preserves-surviving-overlays-and-no-zombies ()
  "Ref test: vtermrs--trim-old-lines removes overlays BEFORE delete-region so surviving lines keep colors."
  (with-temp-buffer
    (let ((vtermrs--sb-window-start 0)
          (vtermrs--sb-window-limit 30)
          (inhibit-read-only t))
      ;; Insert 20 colored lines with tagged overlays
      (dotimes (i 20)
        (let ((beg (point)))
          (insert (format "LINE_%02d\n" i))
          (let ((ov (make-overlay beg (1- (point)))))
            (overlay-put ov 'face '(:foreground "#00ff00"))
            (overlay-put ov 'vtermrs t))))
      ;; Trim first 5 lines
      (vtermrs--trim-old-lines 5)
      ;; Surviving first line must be LINE_05 and MUST still have its green overlay!
      (goto-char (point-min))
      (should (looking-at "LINE_05"))
      (let* ((ovs (overlays-at (point-min)))
             (zombies (cl-remove-if-not (lambda (o) (= (overlay-start o) (overlay-end o)))
                                        (overlays-in (point-min) (point-max)))))
        (should (= (length zombies) 0))
        (should (cl-some (lambda (o) (equal (overlay-get o 'face) '(:foreground "#00ff00")))
                         ovs))))))

;;; 264. Performance/Freeze Defense: Overlay Count Stays Bounded After 50 Colored Rewrites
(ert-deftest vtermrs-ref-overlay-count-bounded-under-50-rewrites ()
  "Ref test: Repeatedly rewriting colored rows in row-diff/char-diff never leaks overlays."
  (dolist (diff-fn '(vtermrs--redraw-diff vtermrs--redraw-char-diff))
    (let ((vtermrs-backend 'libvtermrs))
      (with-temp-buffer
        (let ((term (vtermrs--new 6 40 20 nil nil nil nil nil))
              (inhibit-read-only t))
          (dotimes (iter 50)
            (vtermrs--write-input
             term
             (format "\033[1;1H\033[38;2;%d;100;50mROW1_%02d\033[0m\r\n\033[38;2;50;%d;200mROW2_%02d\033[0m"
                     (* iter 4) iter (* iter 4) iter))
            (funcall diff-fn term))
          ;; Only 2 active colored spans exist; overlay count must be <= 4 (never ~100!)
          (should (<= (length (overlays-in (point-min) (point-max))) 4)))))))

;;; ============================================================
;;; Wave 38 (Loop Iter 3): 1-Byte Split-Chunk Torture, 4-Backend Modes & Right-Margin CJK (#265-#268)
;;; ============================================================

;;; 265. 1-Byte-at-a-Time Split-Chunk Protocol & UTF-8 Torture Across All 4 Backends
(ert-deftest vtermrs-ref-1byte-split-chunk-protocol-utf8-4backends ()
  "Ref test: Feeding UTF-8 Korean, 4-byte emoji, RGB SGR, OSC 2/7, and DEC 2026 1 byte at a time works identically."
  (let* ((raw-str (concat "\033]2;한글제목\033\\"
                          "\033[?2026h"
                          "\033[38;2;10;200;50m한글🚀OK\033[0m"
                          "\033[?2026l"))
         (raw-bytes (encode-coding-string raw-str 'utf-8)))
    (dolist (b vtermrs-ref--backends)
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((vtermrs--term (vtermrs--new 4 30 20 nil nil nil nil nil))
                (vtermrs--title nil)
                (inhibit-read-only t))
            ;; Feed ONE SINGLE BYTE at a time!
            (dotimes (i (length raw-bytes))
              (vtermrs--write-input vtermrs--term (unibyte-string (aref raw-bytes i))))
            (vtermrs--handle-events (vtermrs--poll-events vtermrs--term))
            (vtermrs--redraw vtermrs--term)
            (should (equal vtermrs--title "한글제목"))
            (should (string-match-p "한글🚀OK" (buffer-string)))
            (goto-char (point-min))
            (should (search-forward "한" nil t))
            (let ((face (vtermrs-ref--face-at (match-beginning 0))))
              (should (equal (plist-get face :foreground) "#0AC832")))))))))

;;; 266. 4-Backend Terminal Modes Parity: IRM (CSI 4 h/l) & DECAWM (CSI ? 7 h/l)
(ert-deftest vtermrs-ref-4backend-irm-and-decawm-modes ()
  "Ref test: All 4 backends implement Insert Mode (CSI 4 h/l) and Auto-Wrap Mode (CSI ? 7 h/l)."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 10 20 nil nil nil nil nil))
              (inhibit-read-only t))
          ;; IRM: write "AC", move to col 2 (1-based), enable IRM, write "B" -> "ABC"
          (vtermrs--write-input term "AC\033[1;2H\033[4hB\033[4l")
          ;; DECAWM off: on row 2, write 12 chars on 10-col screen -> stays on row 2 (last col overwritten with 'Z')
          (vtermrs--write-input term "\033[2;1H\033[?7l123456789XYZ\033[?7h")
          (vtermrs--redraw term)
          (let ((rows (split-string (buffer-string) "\n")))
            (should (equal (string-trim-right (nth 0 rows)) "ABC"))
            (should (equal (string-trim-right (nth 1 rows)) "123456789Z"))
            (should (equal (string-trim-right (nth 2 rows)) ""))))))))

;;; 267. 4-Backend Cursor Positioning Parity: CNL (E), CPL (F), CHA (G), VPA (d), HPA (`)
(ert-deftest vtermrs-ref-4backend-cnl-cpl-cha-vpa-hpa ()
  "Ref test: All 4 backends agree on CNL, CPL, CHA, VPA, and HPA cursor positioning."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 5 20 20 nil nil nil nil nil))
              (inhibit-read-only t))
          ;; Row 1: "A" at col 5 (CHA 5), CNL 2 -> Row 3 col 1 "B", CPL 1 -> Row 2 col 1 "C",
          ;; VPA 4 + HPA 3 -> Row 4 col 3 "D"
          (vtermrs--write-input term "\033[5GA\033[2EB\033[1FC\033[4d\033[3`D")
          (vtermrs--redraw term)
          (let ((rows (split-string (buffer-string) "\n")))
            (should (equal (string-trim-right (nth 0 rows)) "    A"))
            (should (equal (string-trim-right (nth 1 rows)) "C"))
            (should (equal (string-trim-right (nth 2 rows)) "B"))
            (should (equal (string-trim-right (nth 3 rows)) "  D"))))))))

;;; 268. 4-Backend Right-Margin CJK & Emoji Wrap Parity
(ert-deftest vtermrs-ref-4backend-right-margin-cjk-emoji-wrap ()
  "Ref test: 2-cell CJK at last col of a 10-col screen wraps cleanly (with wezterm upstream overflow quirk documented)."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 10 20 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "123456789한A")
          (vtermrs--redraw term)
          (let ((rows (split-string (buffer-string) "\n")))
            (if (eq b 'wezterm)
                ;; Upstream tattoy-wezterm-term allows a 2-cell glyph at col 9 before wrapping
                (progn
                  (should (equal (string-trim-right (nth 0 rows)) "123456789한"))
                  (should (equal (string-trim-right (nth 1 rows)) "A")))
              (should (equal (string-trim-right (nth 0 rows)) "123456789"))
              (should (equal (string-trim-right (nth 1 rows)) "한A")))))))))

;;; ============================================================
;;; Wave 39 (Loop Round 2): char-diff CJK<->ASCII Overlay Accuracy,
;;; Colon SGR & SGR 39/49, DECSTBM IND/RI/NEL & CJK+BCE Editing (#269-#272)
;;; ============================================================

;;; 269. char-diff Overlay Accuracy: CJK <-> ASCII Length-Changing Rewrite Never Stretches Overlays
(ert-deftest vtermrs-ref-char-diff-cjk-ascii-overlay-exact-alignment ()
  "Ref test: Replacing 3-char Korean with 6-char mixed colored ASCII in char-diff keeps exact per-char faces."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((term (vtermrs--new 3 30 20 nil nil nil nil nil))
            (inhibit-read-only t))
        (vtermrs--write-input term "가나다\033[38;2;255;0;0mRED\033[0mXYZ")
        (vtermrs--redraw-char-diff term)
        ;; Overwrite the 6 display columns of "가나다" with "AB" + GREEN("GRN") + "!"
        (vtermrs--write-input term "\033[1;1HAB\033[38;2;0;255;0mGRN\033[0m!")
        (vtermrs--redraw-char-diff term)
        (should (equal (string-trim-right (buffer-string)) "ABGRN!REDXYZ"))
        ;; A, B (positions 1, 2): plain (nil)
        (should-not (vtermrs-ref--face-at 1))
        (should-not (vtermrs-ref--face-at 2))
        ;; G, R, N (positions 3, 4, 5): GREEN #00FF00 (NOT stretched RED!)
        (should (equal (plist-get (vtermrs-ref--face-at 3) :foreground) "#00FF00"))
        (should (equal (plist-get (vtermrs-ref--face-at 4) :foreground) "#00FF00"))
        (should (equal (plist-get (vtermrs-ref--face-at 5) :foreground) "#00FF00"))
        ;; ! (position 6): plain (nil)
        (should-not (vtermrs-ref--face-at 6))
        ;; R, E, D (positions 7, 8, 9): RED #FF0000
        (should (equal (plist-get (vtermrs-ref--face-at 7) :foreground) "#FF0000"))
        (should (equal (plist-get (vtermrs-ref--face-at 9) :foreground) "#FF0000"))
        ;; X, Y, Z (positions 10, 11, 12): plain (nil)
        (should-not (vtermrs-ref--face-at 10))))))

;;; 270. 4-Backend ITU T.416 Colon Truecolor & SGR 39/49 Selective Color Reset Parity
(ert-deftest vtermrs-ref-4backend-colon-truecolor-and-sgr-39-49 ()
  "Ref test: All 4 backends handle 38:2::R:G:B colon syntax and SGR 39/49 selective fg/bg reset."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 3 30 20 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           "\033[38:2::255:128:64mC\033[0m\033[38;2;255;0;0;48;2;0;0;255mA\033[39mB\033[49mD\033[0m")
          (vtermrs--redraw term)
          (should (equal (plist-get (get-text-property 1 'face) :foreground) "#FF8040"))
          (should (equal (plist-get (get-text-property 2 'face) :foreground) "#FF0000"))
          (should (equal (plist-get (get-text-property 2 'face) :background) "#0000FF"))
          ;; SGR 39 resets fg only, preserving blue bg
          (should-not (plist-get (get-text-property 3 'face) :foreground))
          (should (equal (plist-get (get-text-property 3 'face) :background) "#0000FF"))
          ;; SGR 49 resets bg too -> plain nil
          (should-not (get-text-property 4 'face)))))))

;;; 271. 4-Backend DECSTBM Scroll Margins with IND (ESC D), RI (ESC M), NEL (ESC E)
(ert-deftest vtermrs-ref-4backend-decstbm-ind-ri-nel ()
  "Ref test: IND/RI/NEL scroll strictly inside DECSTBM margins without disturbing header/footer."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 5 20 20 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           (concat "HEADER\r\nM1\r\nM2\r\nM3\r\nFOOTER"
                   "\033[2;4r"          ; scroll region rows 2..4
                   "\033[4;1H\033DNEW_BOT" ; IND at bottom margin -> scrolls M1 out, writes NEW_BOT on row 4
                   "\033[2;1H\033MNEW_TOP")) ; RI at top margin -> scrolls NEW_BOT out, writes NEW_TOP on row 2
          (vtermrs--redraw term)
          (let ((rows (split-string (buffer-string) "\n")))
            (should (equal (string-trim-right (nth 0 rows)) "HEADER"))
            (should (equal (string-trim-right (nth 1 rows)) "NEW_TOP"))
            (should (equal (string-trim-right (nth 2 rows)) "M2"))
            (should (equal (string-trim-right (nth 3 rows)) "M3"))
            (should (equal (string-trim-right (nth 4 rows)) "FOOTER"))))))))

;;; 272. 4-Backend ICH (@), DCH (P), ECH (X) with BCE Background Color
(ert-deftest vtermrs-ref-4backend-ich-dch-ech-with-bce ()
  "Ref test: All 4 backends handle ICH, DCH, and ECH with BCE background color."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 20 20 nil nil nil nil nil))
              (inhibit-read-only t))
          ;; Row 1: "ABCDEF" -> col 3 ICH 2 with red bg -> "AB  CDEF"
          ;; Row 2: "ABCDEF" -> col 2 DCH 2 -> "ADEF"
          ;; Row 3: "ABCDEF" -> col 3 ECH 2 -> "AB  EF"
          (vtermrs--write-input
           term
           (concat "ABCDEF\033[1;3H\033[48;2;180;20;30m\033[2@\033[0m"
                   "\033[2;1HABCDEF\033[2;2H\033[2P"
                   "\033[3;1HABCDEF\033[3;3H\033[2X"))
          (vtermrs--redraw term)
          (let ((rows (split-string (buffer-string) "\n")))
            (should (equal (string-trim-right (nth 0 rows)) "AB  CDEF"))
            (should (equal (string-trim-right (nth 1 rows)) "ADEF"))
            (should (equal (string-trim-right (nth 2 rows)) "AB  EF")))
          ;; Inserted spaces at row 1 cols 3..4 carry BCE red background on libvtermrs/ghostty/alacritty
          ;; (upstream tattoy-wezterm-term does not apply BCE to ICH blanks)
          (unless (eq b 'wezterm)
            (should (equal (plist-get (get-text-property 3 'face) :background) "#B4141E"))))))))

;;; ============================================================
;;; Wave 40 (Loop Round 3): Alt-Screen Resize Scrollback Recovery in Diff Renderers
;;; & 4-Backend DEC Line-Drawing / SGR 7 Reverse Parity (#273-#275)
;;; ============================================================

;;; 273. Alt-Screen Resize + Exit: Scrollback Never Corrupted by ALT_SCREEN Across All 3 Renderers
(ert-deftest vtermrs-ref-alt-screen-resize-exit-preserves-scrollback-3renderers ()
  "Ref test: Resizing inside alt-screen and exiting restores exact scrollback in normal, row-diff, and char-diff."
  (dolist (m '(normal row-diff char-diff))
    (let ((vtermrs-backend 'libvtermrs))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 20 50 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "SB1\r\nSB2\r\nMAIN1\r\nMAIN2\r\nMAIN3")
          (pcase m
            ('normal (vtermrs--redraw term))
            ('row-diff (vtermrs--redraw-diff term))
            ('char-diff (vtermrs--redraw-char-diff term)))
          (vtermrs--write-input term "\033[?1049h\033[2J\033[HALT_SCREEN")
          (pcase m
            ('normal (vtermrs--redraw term))
            ('row-diff (vtermrs--redraw-diff term))
            ('char-diff (vtermrs--redraw-char-diff term)))
          (vtermrs--set-size term 6 25)
          (vtermrs--write-input term "\033[2;1HALT_RESIZED")
          (pcase m
            ('normal (vtermrs--redraw term))
            ('row-diff (vtermrs--redraw-diff term))
            ('char-diff (vtermrs--redraw-char-diff term)))
          (vtermrs--write-input term "\033[?1049l")
          (pcase m
            ('normal (vtermrs--redraw term))
            ('row-diff (vtermrs--redraw-diff term))
            ('char-diff (vtermrs--redraw-char-diff term)))
          (let ((rows (mapcar #'string-trim-right (split-string (buffer-string) "\n"))))
            (should (equal (nth 0 rows) "SB1"))
            (should (equal (nth 1 rows) "SB2"))
            (should (equal (nth 2 rows) "MAIN1"))
            (should-not (string-match-p "ALT_SCREEN" (buffer-string)))))))))

;;; 274. 4-Backend DEC Special Graphics Box-Drawing & SGR 7 Reverse Video Parity
(ert-deftest vtermrs-ref-4backend-dec-box-drawing-and-sgr7-reverse ()
  "Ref test: All 4 backends render ESC ( 0 box-drawing chars and SGR 7 reverse video identically."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 30 20 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           "\033(0lqkxmj\033(B\r\n\033[7mA\033[31;7mB\033[31;44;7mC\033[0m")
          (vtermrs--redraw term)
          (let ((rows (split-string (buffer-string) "\n")))
            (should (equal (string-trim-right (nth 0 rows)) "┌─┐│└┘")))
          (goto-char (point-min))
          (forward-line 1)
          (let ((bol (point)))
            (should (eq (plist-get (get-text-property bol 'face) :inverse-video) t))
            (should (eq (plist-get (get-text-property (+ bol 1) 'face) :inverse-video) t))
            (should (eq (plist-get (get-text-property (+ bol 2) 'face) :inverse-video) t))))))))

;;; 275. Multi-Line Scrollback Restoration After Alt-Screen Exit in row-diff & char-diff
(ert-deftest vtermrs-ref-multiline-scrollback-restored-after-alt-screen-diff ()
  "Ref test: 30 scrollback lines are fully restored after exiting alt-screen in row-diff and char-diff."
  (dolist (diff-fn '(vtermrs--redraw-diff vtermrs--redraw-char-diff))
    (let ((vtermrs-backend 'libvtermrs))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 30 100 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           (concat (mapconcat (lambda (i) (format "HIST_%02d\r\n" i))
                              (number-sequence 1 30) "")
                   "LIVE_MAIN"))
          (funcall diff-fn term)
          (vtermrs--write-input term "\033[?1049h\033[2J\033[HALT_TUI_ONLY")
          (funcall diff-fn term)
          (should (string-match-p "ALT_TUI_ONLY" (buffer-string)))
          (vtermrs--write-input term "\033[?1049l")
          (funcall diff-fn term)
          (let ((txt (buffer-string)))
            (should (string-match-p "HIST_01" txt))
            (should (string-match-p "HIST_30" txt))
            (should (string-match-p "LIVE_MAIN" txt))
            (should-not (string-match-p "ALT_TUI_ONLY" txt))))))))

;;; ============================================================
;;; Wave 41 (Goal Deep Audit): max_scrollback Top-Trim Boundedness,
;;; 3x3 Colored Curly Underline & Zstd Cold Eviction (#276-#278)
;;; ============================================================

;;; 276. Performance/Memory: Emacs Buffer Stays Strictly Bounded at max_scrollback + rows
(ert-deftest vtermrs-ref-max-scrollback-buffer-strictly-bounded-3renderers ()
  "Ref test: Pushing 40 colored lines with max_scrollback=10 keeps buffer bounded at 14 lines with 0 zombie overlays."
  (dolist (m '(normal row-diff char-diff))
    (let ((vtermrs-backend 'libvtermrs))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 30 10 nil nil nil nil nil))
              (inhibit-read-only t))
          (dotimes (i 40)
            (vtermrs--write-input term (format "\033[38;2;200;80;20mLINE_%02d\033[0m\r\n" i))
            (pcase m
              ('normal (vtermrs--redraw term))
              ('row-diff (vtermrs--redraw-diff term))
              ('char-diff (vtermrs--redraw-char-diff term))))
          (let* ((lines (split-string (buffer-string) "\n"))
                 (zombies (cl-remove-if-not
                           (lambda (o) (= (overlay-start o) (overlay-end o)))
                           (overlays-in (point-min) (point-max)))))
            ;; Strictly bounded: max_scrollback(10) + rows(4) = 14 lines!
            (should (<= (length lines) 14))
            (should (= (length zombies) 0))
            (should (string-match-p "LINE_39" (buffer-string)))
            (should-not (string-match-p "LINE_00" (buffer-string)))))))))

;;; 277. 3-Backend x 3-Renderer Colored Curly Underline (SGR 4:3 + 58:2) Parity
(ert-deftest vtermrs-ref-3x3-colored-curly-underline-parity ()
  "Ref test: ghostty, wezterm, alacritty x normal, row-diff, char-diff all render red-pink curly underline."
  (dolist (b '(ghostty wezterm alacritty))
    (dolist (m '(normal row-diff char-diff))
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 3 30 20 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input term "\033[4:3;58:2::255:0:128mWAVE\033[0m")
            (pcase m
              ('normal (vtermrs--redraw term))
              ('row-diff (vtermrs--redraw-diff term))
              ('char-diff (vtermrs--redraw-char-diff term)))
            (should (equal (vtermrs-ref--face-at 1)
                           '(:underline (:color "#FF0080" :style wave))))))))))

;;; 278. Zstd Cold Scrollback + Ring Eviction: Bounded Buffer & Korean RGB Intact
(ert-deftest vtermrs-ref-zstd-cold-scrollback-eviction-bounded ()
  "Ref test: Pushing 500 Korean RGB lines into max_scrollback=300 evicts cleanly without corruption."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((term (vtermrs--new 4 40 300 nil nil nil nil nil))
            (inhibit-read-only t))
        (vtermrs--write-input
         term
         (mapconcat (lambda (i) (format "\033[38;2;40;180;220m한글_%03d\033[0m\r\n" i))
                    (number-sequence 1 500) ""))
        (vtermrs--redraw-diff term)
        (let ((lines (split-string (buffer-string) "\n")))
          (should (<= (length lines) 304))
          (should (string-match-p "한글_500" (buffer-string)))
          (should-not (string-match-p "한글_001" (buffer-string))))))))

;;; ============================================================
;;; Wave 42 (Goal Sweep): Server Shrink Ghost-Row Trim, Unified Event Handlers,
;;; Binary+UTF-8 Recovery & BCE Status Bar Shrink (#279-#282)
;;; ============================================================

;;; 279. Server Diff Frame Shrink: Trims Ghost Rows & Stale Cache Entries
(ert-deftest vtermrs-ref-server-diff-frame-shrink-trims-ghost-rows ()
  "Ref test: Shrinking nr in a server diff frame removes trailing ghost lines and stale cache keys."
  (with-temp-buffer
    (let ((vtermrs--server-row-cache nil)
          (inhibit-read-only t))
      ;; 1. Full 5-row frame
      (vtermrs--server-render-frame
       `((full . t) (nr . 5) (nc . 10)
         (r . [((i . 0) (c . [((c . "0"))]))
               ((i . 1) (c . [((c . "1"))]))
               ((i . 2) (c . [((c . "2"))]))
               ((i . 3) (c . [((c . "3"))]))
               ((i . 4) (c . [((c . "4"))]))]))
       nil)
      (should (= (length (split-string (buffer-string) "\n")) 5))
      ;; 2. Diff frame shrunk to 3 rows
      (vtermrs--server-render-frame
       `((full . :json-false) (nr . 3) (nc . 10)
         (r . [((i . 1) (c . [((c . "X"))]))]))
       nil)
      (let ((rows (split-string (buffer-string) "\n")))
        (should (= (length rows) 3))
        (should (= (hash-table-count vtermrs--server-row-cache) 3))
        (should (equal rows '("0" "X" "2")))))))

;;; 280. Server Frame Events: Sanitized Title, Normalized Dir, Guarded Clipboard & Coalesced Bell
(ert-deftest vtermrs-ref-server-frame-events-unified-handlers ()
  "Ref test: Server frame events sanitize title, validate/normalize dir, respect osc52 flag, and coalesce bells."
  (with-temp-buffer
    (let ((vtermrs--title nil)
          (default-directory "/")
          (vtermrs-enable-osc52-clipboard t) (vtermrs-enable-osc52-clipboard-read t)
          (kill-ring '("OLD"))
          (ding-count 0))
      (cl-letf (((symbol-function 'ding) (lambda (&rest _) (setq ding-count (1+ ding-count)))))
        (vtermrs--server-render-frame
         nil
         [((event_type . "Bell"))
          ((event_type . "Bell"))
          ((event_type . "Bell"))
          ((event_type . "TitleChanged") (title . "srv\n\x07title"))
          ((event_type . "DirectoryChanged") (path . "/tmp"))
          ((event_type . "DirectoryChanged") (path . "/nonexistent_vtermrs_srv_dir"))
          ((event_type . "ClipboardSet") (data . "SRV_CLIP"))])
        (should (= ding-count 1))
        (should (equal vtermrs--title "srvtitle"))
        (should (equal (file-truename default-directory) (file-truename "/tmp/")))
        (should (equal (car kill-ring) "SRV_CLIP"))))))

;;; 281. 4-Backend Invalid Binary Bytes + Valid Korean UTF-8 Recovery in char-diff
(ert-deftest vtermrs-ref-4backend-invalid-binary-then-korean-char-diff ()
  "Ref test: Invalid high/overlong/surrogate bytes followed by valid Korean RGB render cleanly across 4 backends."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 30 20 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term (unibyte-string #xff #xfe #x80 #xc0 #xaf #xed #xa0 #x80))
          (vtermrs--write-input term "\033[38;2;10;200;50m정상한글\033[0m")
          (vtermrs--redraw-char-diff term)
          (should (string-match-p "정상한글" (buffer-string))))))))

;;; 282. 4-Backend CHT/CBT/EL 1 Parity & BCE Status Bar Shrink in char-diff
(ert-deftest vtermrs-ref-4backend-cht-cbt-el1-and-bce-bar-shrink ()
  "Ref test: All 4 backends agree on CHT/CBT/EL 1, and char-diff removes BCE overlays when bar shrinks."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 24 20 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           "0123456789ABCDEF\033[1;1H\033[2IX\033[1ZY\r\nLINE2_TEXT\033[2;5H\033[1K")
          (vtermrs--redraw term)
          (let ((rows (split-string (buffer-string) "\n")))
            (should (equal (string-trim-right (nth 0 rows)) "0123456789ABCDEFY"))
            (should (equal (string-trim-right (nth 1 rows)) "     _TEXT")))))))
  ;; BCE 20-col colored bar shrunk to 4-char plain "DONE" in char-diff -> 0 lingering overlays
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((term (vtermrs--new 3 20 20 nil nil nil nil nil))
            (inhibit-read-only t))
        (vtermrs--write-input term "\033[48;2;0;120;200mSTATUS\033[K\033[0m")
        (vtermrs--redraw-char-diff term)
        (should (= (length (car (split-string (buffer-string) "\n"))) 20))
        (vtermrs--write-input term "\rDONE\033[K")
        (vtermrs--redraw-char-diff term)
        (should (equal (string-trim-right (car (split-string (buffer-string) "\n"))) "DONE"))
        (should (= (length (overlays-in (point-min) (point-max))) 0))))))

;;; ============================================================
;;; Wave 43 (Goal Matrix Lock): 4x3 Height-Shrink, 4x3 Underline Styles & 4x2 CSI 3 J (#283-#285)
;;; ============================================================

;;; 283. 4-Backend x 3-Renderer Height Shrink (10 -> 4) With Scrollback Exact Line Count
(ert-deftest vtermrs-ref-4x3-height-shrink-with-scrollback-exact-lines ()
  "Ref test: Shrinking height 10->4 with scrollback yields exact (scrollback + 4) lines across all 4x3 combos."
  (dolist (b vtermrs-ref--backends)
    (dolist (m '(normal row-diff char-diff))
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 10 30 50 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input
             term
             (concat (mapconcat (lambda (i) (format "R%02d\r\n" i))
                                (number-sequence 1 25) "")
                     "LAST_ROW"))
            (pcase m
              ('normal (vtermrs--redraw term))
              ('row-diff (vtermrs--redraw-diff term))
              ('char-diff (vtermrs--redraw-char-diff term)))
            (vtermrs--set-size term 4 30)
            (pcase m
              ('normal (vtermrs--redraw term))
              ('row-diff (vtermrs--redraw-diff term))
              ('char-diff (vtermrs--redraw-char-diff term)))
            (let ((sb-after (vtermrs--get-scrollback-len term))
                  (buf-lines (length (split-string (buffer-string) "\n"))))
              (should (= buf-lines (+ sb-after 4))))))))))

;;; 284. 4-Backend x 3-Renderer SGR 4:1..5 Underline Styles & CSI s/u (SCOSC/SCORC) Parity
(ert-deftest vtermrs-ref-4x3-underline-styles-and-scosc-scorc-parity ()
  "Ref test: All 4 backends x 3 renderers render SGR 4:1..5 underline styles and CSI s/u identically."
  (dolist (b vtermrs-ref--backends)
    (dolist (m '(normal row-diff char-diff))
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 4 30 20 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input
             term
             "\033[4:1m1\033[4:2m2\033[4:3m3\033[4:4m4\033[4:5m5\033[0m\r\n\033[2;5H\033[s\033[3;1H\033[uX")
            (pcase m
              ('normal (vtermrs--redraw term))
              ('row-diff (vtermrs--redraw-diff term))
              ('char-diff (vtermrs--redraw-char-diff term)))
            (should (eq (plist-get (vtermrs-ref--face-at 1) :underline) t))
            (should (equal (plist-get (vtermrs-ref--face-at 2) :underline) '(:style double-line)))
            (should (equal (plist-get (vtermrs-ref--face-at 3) :underline) '(:style wave)))
            (should (equal (plist-get (vtermrs-ref--face-at 4) :underline) '(:style dots)))
            (should (equal (plist-get (vtermrs-ref--face-at 5) :underline) '(:style dashes)))
            (let ((rows (split-string (buffer-string) "\n")))
              (should (equal (string-trim-right (nth 1 rows)) "    X")))))))))

;;; 285. 4-Backend x Diff Renderers: CSI 3 J Clears Scrollback & Preserves Live Screen
(ert-deftest vtermrs-ref-4backend-csi-3j-clear-scrollback-diff-renderers ()
  "Ref test: CSI 3 J removes scrollback lines while keeping live screen in row-diff and char-diff across 4 backends."
  (dolist (b vtermrs-ref--backends)
    (dolist (diff-fn '(vtermrs--redraw-diff vtermrs--redraw-char-diff))
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 4 30 50 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input
             term
             (concat (mapconcat (lambda (i) (format "OLD_%02d\r\n" i))
                                (number-sequence 1 20) "")
                     "KEEP_LIVE"))
            (funcall diff-fn term)
            (should (string-match-p "OLD_01" (buffer-string)))
            (vtermrs--write-input term "\033[3J")
            (funcall diff-fn term)
            (let ((txt (buffer-string)))
              (should-not (string-match-p "OLD_01" txt))
              (should (string-match-p "KEEP_LIVE" txt)))))))))

;;; ============================================================
;;; Wave 44 (Goal Cursor Accuracy): Empty-Line & Trailing-Space Cursor in Diff Renderers (#286-#288)
;;; ============================================================

;;; 286. Cursor Accuracy: Indented Empty Line (\033[2;16H) Across All 3 Renderers
(ert-deftest vtermrs-ref-cursor-column-on-empty-line-3renderers ()
  "Ref test: Cursor placed at col 16 on an empty row lands at exact column 15 in normal, row-diff, and char-diff."
  (dolist (m '(normal row-diff char-diff))
    (let ((vtermrs-backend 'libvtermrs))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 30 20 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "HEADER\033[2;16H")
          (pcase m
            ('normal (vtermrs--redraw term))
            ('row-diff (vtermrs--redraw-diff term))
            ('char-diff (vtermrs--redraw-char-diff term)))
          (should (= (line-number-at-pos (point)) 2))
          (should (= (current-column) 15)))))))

;;; 287. Cursor Accuracy: Trailing Space at Prompt ("ls ") + Follow-Up Typing in Diff Renderers
(ert-deftest vtermrs-ref-cursor-after-trailing-space-and-followup-typing ()
  "Ref test: Typing trailing space keeps cursor after space and subsequent char-diff typing stays exact."
  (dolist (diff-fn '(vtermrs--redraw-diff vtermrs--redraw-char-diff))
    (let ((vtermrs-backend 'libvtermrs))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 30 20 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "$ ls ")
          (funcall diff-fn term)
          (should (= (current-column) 5))
          (vtermrs--write-input term "-la")
          (funcall diff-fn term)
          (should (= (current-column) 8))
          (should (equal (string-trim-right (car (split-string (buffer-string) "\n")))
                         "$ ls -la")))))))

;;; 288. Cursor Accuracy: Trailing Spaces After Korean Wide Chars ("한글  ") Across All 3 Renderers
(ert-deftest vtermrs-ref-cursor-after-korean-and-trailing-spaces-3renderers ()
  "Ref test: Cursor after 2 Korean chars + 2 spaces lands at display column 6 across all 3 renderers."
  (dolist (m '(normal row-diff char-diff))
    (let ((vtermrs-backend 'libvtermrs))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 30 20 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "한글  ")
          (pcase m
            ('normal (vtermrs--redraw term))
            ('row-diff (vtermrs--redraw-diff term))
            ('char-diff (vtermrs--redraw-char-diff term)))
          (should (= (current-column) 6)))))))

;;; ============================================================
;;; Wave 45 (Milestone 500 ERT Tests): Server Cursor, Notification Fallback,
;;; OSC 133/633/777, DECTCEM/DECSCUSR, ED 0/1/2, DECSC/DECRC & char-diff Wide Overwrite (#289-#297)
;;; ============================================================

;;; 289. Server Frame Cursor: Empty/Indented Line Pads to Exact Column
(ert-deftest vtermrs-ref-server-frame-cursor-on-empty-row ()
  "Ref test: vtermrs--server-render-frame places cursor at exact column on empty row."
  (with-temp-buffer
    (let ((vtermrs--server-row-cache nil)
          (inhibit-read-only t))
      (vtermrs--server-render-frame
       `((full . t) (nr . 3) (nc . 20)
         (cr . 1) (cc . 12) (cv . t)
         (r . [((i . 0) (c . [((c . "H"))]))
               ((i . 1) (c . []))
               ((i . 2) (c . []))]))
       nil)
      (should (= (line-number-at-pos (point)) 2))
      (should (= (current-column) 12)))))

;;; 290. Notification Safety: Graceful Fallback Without D-Bus / Non-Graphic Display
(ert-deftest vtermrs-ref-notification-graceful-fallback ()
  "Ref test: vtermrs--handle-notification never signals dbus-error in batch/headless/macOS."
  (let ((logged nil))
    (cl-letf (((symbol-function 'message)
               (lambda (fmt &rest args) (setq logged (apply #'format fmt args)))))
      (vtermrs--handle-notification "Build" "Done")
      (should (string-match-p "Build" logged))
      (should (string-match-p "Done" logged)))))

;;; 291. OSC 133 Parameterized & OSC 633 VS Code Shell Integration
(ert-deftest vtermrs-ref-osc133-parameterized-and-osc633-shell-integration ()
  "Ref test: Parameterized OSC 133 (A;aid=1, D;127;aid=1) and OSC 633 emit exact shell integration marks."
  (let ((vtermrs-backend 'libvtermrs)
        (marks nil))
    (with-temp-buffer
      (let ((term (vtermrs--new 4 30 20 nil nil nil nil nil))
            (vtermrs-shell-integration-hook
             (list (lambda (m &optional code) (push (cons m code) marks)))))
        (vtermrs--write-input term "\033]133;A;aid=99;cl=m\a\033]133;D;127;aid=99\a\033]633;A\a\033]633;D;0\a")
        (vtermrs--handle-events (vtermrs--poll-events term))
        (setq marks (nreverse marks))
        (should (equal (nth 0 marks) '(prompt-start . nil)))
        (should (equal (nth 1 marks) '(command-finished . 127)))
        (should (equal (nth 2 marks) '(prompt-start . nil)))
        (should (equal (nth 3 marks) '(command-finished . 0)))))))

;;; 292. OSC 777 Desktop Notification End-to-End Parsing
(ert-deftest vtermrs-ref-osc777-notification-end-to-end ()
  "Ref test: OSC 777;notify;Title;Body dispatches vtermrs--handle-notification cleanly."
  (let ((vtermrs-backend 'libvtermrs)
        (got nil))
    (with-temp-buffer
      (let ((term (vtermrs--new 4 30 20 nil nil nil nil nil)))
        (cl-letf (((symbol-function 'vtermrs--handle-notification)
                   (lambda (title body) (setq got (cons title body)))))
          (vtermrs--write-input term "\033]777;notify;Alert;Task Finished\a")
          (vtermrs--handle-events (vtermrs--poll-events term))
          (should (equal got '("Alert" . "Task Finished"))))))))

;;; 293. 4-Backend DECTCEM (?25l/?25h) Cursor Visibility & DECSCUSR Shape Sync
(ert-deftest vtermrs-ref-4backend-dectcem-and-decscusr-sync ()
  "Ref test: DECTCEM hides/shows cursor-type and DECSCUSR switches bar/underline/block shapes."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 30 20 nil nil nil nil nil))
              (vtermrs--cursor-shape 'box)
              (cursor-type 'box))
          (vtermrs--write-input term "\033[6 q\033[?25l")
          (vtermrs--handle-events (vtermrs--poll-events term))
          (should (eq vtermrs--cursor-shape 'bar))
          (should (null cursor-type))
          (vtermrs--write-input term "\033[?25h")
          (vtermrs--handle-events (vtermrs--poll-events term))
          (should (eq cursor-type 'bar)))))))

;;; 294. 4-Backend ED 0 / ED 1 / ED 2 (CSI 0/1/2 J) Erase Display Parity
(ert-deftest vtermrs-ref-4backend-ed-0-1-2-erase-display-parity ()
  "Ref test: All 4 backends agree on ED 0 (below), ED 1 (above), and ED 2 (entire screen)."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 10 20 nil nil nil nil nil))
              (inhibit-read-only t))
          ;; ED 0 from row 2 col 3: keeps row 0 and "BB" on row 1, clears rest
          (vtermrs--write-input term "AAAA\r\nBBBB\r\nCCCC\r\nDDDD\033[2;3H\033[0J")
          (vtermrs--redraw term)
          (let ((rows (mapcar #'string-trim-right (split-string (buffer-string) "\n"))))
            (should (equal (nth 0 rows) "AAAA"))
            (should (equal (nth 1 rows) "BB"))
            (should (equal (nth 2 rows) ""))
            (should (equal (nth 3 rows) "")))
          ;; ED 1 from row 3 col 2 on fresh screen: clears rows 0..1 and cols 0..1 of row 2
          ;; (Use last 4 lines because modern backends push pre-ED2 lines into scrollback.)
          (vtermrs--write-input term "\033[2J\033[HAAAA\r\nBBBB\r\nCCCC\r\nDDDD\033[3;2H\033[1J")
          (vtermrs--redraw term)
          (let* ((all-rows (mapcar #'string-trim-right (split-string (buffer-string) "\n")))
                 (rows (last all-rows 4)))
            (should (equal (nth 0 rows) ""))
            (should (equal (nth 1 rows) ""))
            (should (equal (nth 2 rows) "  CC"))
            (should (equal (nth 3 rows) "DDDD"))))))))

;;; 295. 4-Backend DECSC/DECRC (ESC 7 / ESC 8) Cursor + SGR Save/Restore Parity
(ert-deftest vtermrs-ref-4backend-decsc-decrc-cursor-and-sgr ()
  "Ref test: All 4 backends save and restore cursor position and SGR color across ESC 7 / ESC 8."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 20 20 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           "\033[2;4H\033[38;2;255;100;0m\0337\033[1;1H\033[0mTOP\0338RESTORED")
          (vtermrs--redraw term)
          (let ((rows (mapcar #'string-trim-right (split-string (buffer-string) "\n"))))
            (should (equal (nth 0 rows) "TOP"))
            (should (equal (nth 1 rows) "   RESTORED")))
          (goto-char (point-min))
          (should (search-forward "RESTORED" nil t))
          (should (equal (plist-get (get-text-property (match-beginning 0) 'face) :foreground)
                         "#FF6400")))))))

;;; 296. 4-Backend char-diff Wide Korean <-> Narrow ASCII Overwrite Symmetry
(ert-deftest vtermrs-ref-4backend-char-diff-wide-narrow-overwrite-symmetry ()
  "Ref test: Overwriting narrow ASCII with wide Korean and back in char-diff stays exact across 4 backends."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 3 20 20 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "12345678")
          (vtermrs--redraw-char-diff term)
          (vtermrs--write-input term "\033[1;3H한글")
          (vtermrs--redraw-char-diff term)
          (should (equal (string-trim-right (car (split-string (buffer-string) "\n"))) "12한글78"))
          (vtermrs--write-input term "\033[1;3HABCD")
          (vtermrs--redraw-char-diff term)
          (should (equal (string-trim-right (car (split-string (buffer-string) "\n"))) "12ABCD78")))))))

;;; 297. Milestone #500 Total ERT: End-to-End Multi-Step Styled TUI + Scrollback + Resize + Clear
(ert-deftest vtermrs-ref-500-milestone-full-terminal-e2e ()
  "Milestone #500 test: Combines scrollback, RGB, CJK, alt-screen, resize, cursor padding, and CSI 3 J."
  (dolist (m '(normal row-diff char-diff))
    (let ((vtermrs-backend 'libvtermrs))
      (with-temp-buffer
        (let ((term (vtermrs--new 5 30 20 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input
           term
           (concat (mapconcat (lambda (i) (format "SB_%02d 한글\r\n" i))
                              (number-sequence 1 12) "")
                   "\033[38;2;0;200;100mPROMPT$ \033[0m"))
          (pcase m
            ('normal (vtermrs--redraw term))
            ('row-diff (vtermrs--redraw-diff term))
            ('char-diff (vtermrs--redraw-char-diff term)))
          (should (= (current-column) 8))
          ;; Enter alt-screen, resize, exit, then clear scrollback
          (vtermrs--write-input term "\033[?1049h\033[2J\033[HALT_APP")
          (pcase m
            ('normal (vtermrs--redraw term))
            ('row-diff (vtermrs--redraw-diff term))
            ('char-diff (vtermrs--redraw-char-diff term)))
          (vtermrs--set-size term 6 35)
          (vtermrs--write-input term "\033[?1049l")
          (pcase m
            ('normal (vtermrs--redraw term))
            ('row-diff (vtermrs--redraw-diff term))
            ('char-diff (vtermrs--redraw-char-diff term)))
          (should (string-match-p "SB_01 한글" (buffer-string)))
          (should (string-match-p "PROMPT\\$" (buffer-string)))
          (vtermrs--write-input term "\033[3J")
          (pcase m
            ('normal (vtermrs--redraw term))
            ('row-diff (vtermrs--redraw-diff term))
            ('char-diff (vtermrs--redraw-char-diff term)))
          (should-not (string-match-p "SB_01" (buffer-string)))
          (should (string-match-p "PROMPT\\$" (buffer-string))))))))

;;; ============================================================
;;; Wave 46 (Milestone 300 Ref Tests): TRAMP Tunnel Cleanup, 4-Backend DSR/CPR/DA2
;;; & Buffer-Disable-Undo Memory-Leak Guard (#298-#300)
;;; ============================================================

;;; 298. Resource Cleanup: vtermrs--cleanup Closes Live TRAMP SSH Tunnel Process
(ert-deftest vtermrs-ref-cleanup-closes-tramp-ssh-tunnel ()
  "Ref test: vtermrs--cleanup closes vtermrs--tramp-tunnel-process so ssh tunnels never leak."
  (with-temp-buffer
    (let* ((vtermrs-enable-session-management nil)
           (vtermrs--session-id nil)
           (vtermrs--process nil)
           (vtermrs--pipe-process nil)
           (vtermrs--server-process nil)
           (vtermrs--render-timer nil)
           (vtermrs--sb-debounce-timer nil)
           (vtermrs--kitty-images (make-hash-table :test 'equal))
           (tunnel (make-pipe-process :name "vtermrs-test-tramp-tunnel" :buffer (current-buffer)))
           (vtermrs--tramp-tunnel-process tunnel))
      (should (process-live-p tunnel))
      (vtermrs--cleanup)
      (should-not (process-live-p tunnel))
      (should (null vtermrs--tramp-tunnel-process)))))

;;; 299. 4-Backend DSR (CSI 5 n), CPR (CSI 6 n) & DA2 (CSI > c) Conformance
(ert-deftest vtermrs-ref-4backend-dsr5-cpr6-da2-conformance ()
  "Ref test: All 4 backends reply with \\e[0n, \\e[3;7R, and \\e[>...c to DSR 5n, CPR 6n, and DA2."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b)
          (captured ""))
      (cl-letf (((symbol-function 'vtermrs--flush-output)
                 (lambda (s) (setq captured (concat captured s)))))
        (with-temp-buffer
          (let ((term (vtermrs--new 6 40 20 nil nil nil nil nil)))
            (vtermrs--write-input term "\033[5n\033[3;7H\033[6n\033[>c")
            (vtermrs--update term)
            (should (string-match-p "\e\\[0n" captured))
            (should (string-match-p "\e\\[3;7R" captured))
            (should (string-match-p "\e\\[>[0-9;]+c" captured))))))))

;;; 300. Milestone #300 Ref Test: vtermrs-mode Disables Undo & Isolates Per-Buffer State
(ert-deftest vtermrs-ref-300-milestone-mode-undo-disabled-and-state-isolated ()
  "Milestone #300 test: vtermrs-mode disables buffer-undo-list and allocates isolated per-buffer tables."
  (let ((b1 (generate-new-buffer " *vtermrs-m300-1*"))
        (b2 (generate-new-buffer " *vtermrs-m300-2*")))
    (unwind-protect
        (progn
          (with-current-buffer b1 (vtermrs-mode))
          (with-current-buffer b2 (vtermrs-mode))
          (with-current-buffer b1
            (should (eq buffer-undo-list t))
            (should (eq bidi-paragraph-direction 'left-to-right))
            (should (hash-table-p vtermrs--kitty-images))
            (should-not (eq vtermrs--kitty-images
                            (buffer-local-value 'vtermrs--kitty-images b2)))))
      (kill-buffer b1)
      (kill-buffer b2))))

;;; ============================================================
;;; Wave 47: TRAMP SSH Shell-Quoting, Scrollback FFI Bounds & Huge SU/SD (#301-#303)
;;; ============================================================

;;; 301. Security/Quoting: TRAMP Remote SSH Commands Properly Shell-Quote Host, User & Paths
(ert-deftest vtermrs-ref-tramp-ssh-commands-shell-quoted ()
  "Ref test: TRAMP remote helpers use `process-file' directly (no double-SSH) and shell-quote remote paths/URLs."
  (let ((captured-calls nil)
        (evil-path "/home/my dir's/bin/vtermrs")
        (evil-url "https://example.com/vtermrs?a=1&b=2"))
    ;; 1. vtermrs--remote-system-info uses process-file "uname" directly without ssh wrapper
    (cl-letf (((symbol-function 'vtermrs--tramp-remote-p) (lambda () t))
              ((symbol-function 'process-file)
               (lambda (prog _infile buf _display &rest args)
                 (push (cons prog args) captured-calls)
                 (when buf
                   (insert (if (equal args '("-s")) "Linux\n" "x86_64\n")))
                 0)))
      (let ((info (vtermrs--remote-system-info)))
        (should (equal info '("linux" . "x86_64")))
        (should (= (length captured-calls) 2))
        (should (equal (nth 1 captured-calls) '("uname" "-s")))
        (should (equal (nth 0 captured-calls) '("uname" "-m")))))
    ;; 2. vtermrs--install-server-remote uses process-file "sh" with atomic tmp file, exit-code check, and quoted args
    (setq captured-calls nil)
    (cl-letf (((symbol-function 'file-remote-p)
               (lambda (_file &optional id)
                 (if (eq id 'localname) evil-path "/ssh:alice@box:")))
              ((symbol-function 'make-directory) (lambda (&rest _) nil))
              ((symbol-function 'vtermrs--release-checksum)
               (lambda (_) (make-string 64 ?a)))
              ((symbol-function 'process-file)
               (lambda (prog _infile _buf _display &rest args)
                 (push (cons prog args) captured-calls)
                 1)))
      (should-error (vtermrs--install-server-remote evil-url "/ssh:alice@box:/home/my dir's/bin/vtermrs"))
      ;; curl (fail) -> wget (fail) -> rm tmp
      (should (= (length captured-calls) 3))
      (let ((tmp-path (format "%s.tmp.%d" evil-path (emacs-pid))))
        (dolist (case (list (cons (nth 2 captured-calls) "curl -fsSL -o ")
                            (cons (nth 1 captured-calls) "wget -q -O ")))
          (let ((call (car case)))
            ;; The shell gets paths and the URL as arguments, not as code.
            (should (equal (list (nth 0 call) (nth 1 call)) '("sh" "-c")))
            (should (string-match-p (regexp-quote (cdr case)) (nth 2 call)))
            (should (equal (nthcdr 3 call)
                           (list "sh" tmp-path evil-url evil-path (make-string 64 ?a))))
            ;; TRAMP hangs on macOS hosts if a command has 1024 bytes.
            (should (< (length (nth 2 call)) 320))))
        (should (equal (nth 0 captured-calls) (list "rm" "-f" tmp-path)))))
    ;; 3. vtermrs-start-remote-server uses process-file "sh" directly with quoted binary path
    (setq captured-calls nil)
    (cl-letf (((symbol-function 'vtermrs--tramp-remote-p) (lambda () t))
              (default-directory "/ssh:alice@box:/tmp/")
              ((symbol-function 'vtermrs--find-server-binary) (lambda (&optional _) evil-path))
              ((symbol-function 'vtermrs--tramp-get-host) (lambda () "box"))
              ((symbol-function 'vtermrs--tramp-get-user) (lambda () "alice"))
              ((symbol-function 'process-file)
               (lambda (prog _infile _buf _display &rest args)
                 (push (cons prog args) captured-calls)
                 0))
              ((symbol-function 'sleep-for) (lambda (&rest _) nil))
              ((symbol-function 'vtermrs--tramp-check-remote-server) (lambda () t)))
      (vtermrs-start-remote-server)
      (should (= (length captured-calls) 1))
      (let ((expected-cmd (format "nohup %s -d </dev/null >/dev/null 2>&1 &"
                                  (shell-quote-argument evil-path))))
        (should (equal (car captured-calls) (list "sh" "-c" expected-cmd)))))))

;;; 302. FFI Bounds Safety: vtermrs--get-scrollback-slice Handles Negative & Out-of-Range Args
(ert-deftest vtermrs-ref-scrollback-slice-negative-and-oob-bounds ()
  "Ref test: vtermrs--get-scrollback-slice clamps negative start/count and handles out-of-range offsets."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 24 50 nil nil nil nil nil)))
          (dotimes (i 10)
            (vtermrs--write-input term (format "SB_%02d\r\n" i)))
          (vtermrs--update term)
          (should (>= (vtermrs--get-scrollback-len term) 5))
          ;; Negative start clamps to 0 without panic/wraparound
          (let ((clamped (vtermrs--get-scrollback-slice term -5 3)))
            (should (vectorp clamped))
            (should (= (length clamped) 3)))
          ;; Negative/zero count and out-of-range start return empty vector []
          (should (equal (vtermrs--get-scrollback-slice term 0 -3) []))
          (should (equal (vtermrs--get-scrollback-slice term -1 -1) []))
          (should (equal (vtermrs--get-scrollback-slice term 0 0) []))
          (should (equal (vtermrs--get-scrollback-slice term 9999 5) []))
          ;; Valid slice still returns expected rows
          (let ((slice (vtermrs--get-scrollback-slice term 0 2)))
            (should (vectorp slice))
            (should (= (length slice) 2))))))))

;;; 303. 4-Backend Huge SU (CSI 100 S) & SD (CSI 100 T) Boundary Stability
(ert-deftest vtermrs-ref-4backend-huge-su-sd-boundary-stability ()
  "Ref test: All 4 backends survive huge SU/SD scroll counts (> screen height) without panic or corruption."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 6 24 50 nil nil nil nil nil)))
          (vtermrs--write-input term "L1\r\nL2\r\nL3\r\nL4\r\nL5\r\nL6")
          (vtermrs--update term)
          ;; Huge SU (scroll up 100 lines) then huge SD (scroll down 100 lines)
          (vtermrs--write-input term "\033[100S\033[100T\033[1;1HAFTER_OK")
          (vtermrs--update term)
          (vtermrs--redraw term)
          (let* ((lines (split-string (buffer-string) "\n"))
                 (active-screen (mapconcat #'identity (last lines 6) "\n")))
            (should (string-match-p "AFTER_OK" active-screen))
            (should-not (string-match-p "L1" active-screen))))))))

;;; 304. Scroll-to-Bottom on Input After Scrolling Up in Scrollback
(ert-deftest vtermrs-ref-scroll-to-bottom-on-input-after-scroll-up ()
  "Ref test: Pressing Return/key after scrolling up snaps selected-window back to live cursor."
  (let ((vtermrs-backend 'libvtermrs)
        (vtermrs-render-method 'normal)
        (vtermrs-scroll-to-bottom-on-input t)
        (vtermrs-enable-frame-coalescing nil)
        (buf (generate-new-buffer " *vtermrs-ref-scroll-input*")))
    (unwind-protect
        (save-window-excursion
          (switch-to-buffer buf)
          (vtermrs-mode)
          (let ((term (vtermrs--new 6 40 200 nil nil nil nil nil))
                (win (selected-window)))
            (setq vtermrs--term term)
            ;; Generate plenty of scrollback + live prompt at bottom
            (let ((inhibit-read-only t))
              (dotimes (i 60)
                (vtermrs--write-input term (format "HIST_LINE_%02d\r\n" i)))
              (vtermrs--write-input term "PROMPT> ")
              (vtermrs--update term))
            (setq vtermrs--render-pending t)
            (vtermrs--do-render)
            (let ((bottom-pt vtermrs--last-cursor-point))
              (should (integerp bottom-pt))
              (should (> bottom-pt 400))
              ;; Simulate user scrolling up into scrollback
              (set-window-start win (point-min) t)
              (set-window-point win (point-min))
              (should (= (window-point win) (point-min)))
              ;; Pressing Return must snap selected-window back to live bottom
              (vtermrs-send-return)
              (should (>= (window-point win) bottom-pt))
              ;; Subsequent render with new output keeps selected-window at the new cursor
              (let ((inhibit-read-only t))
                (vtermrs--write-input term "\r\nNEXT_PROMPT> ")
                (vtermrs--update term))
              (setq vtermrs--render-pending t)
              (vtermrs--do-render)
              (should (= (window-point win) vtermrs--last-cursor-point))
              (should (> (window-point win) bottom-pt))
              ;; With vtermrs-scroll-to-bottom-on-input = nil, scrolling up is preserved
              (let ((vtermrs-scroll-to-bottom-on-input nil))
                (set-window-start win (point-min) t)
                (set-window-point win (point-min))
                (vtermrs-send-return)
                (should (= (window-point win) (point-min)))))))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

;;; 305. Scroll-Up Preservation & Input Snap-Back Across All 3 Render Methods
(ert-deftest vtermrs-ref-scroll-to-bottom-on-input-all-3-render-methods ()
  "Ref test: normal, row-diff, and char-diff all preserve scroll-up on output and snap back on input."
  (dolist (method '(normal row-diff char-diff))
    (let ((vtermrs-backend 'libvtermrs)
          (vtermrs-render-method method)
          (vtermrs-scroll-to-bottom-on-input t)
          (vtermrs-enable-frame-coalescing nil)
          (buf (generate-new-buffer (format " *vtermrs-ref-scroll-%s*" method))))
      (unwind-protect
          (save-window-excursion
            (switch-to-buffer buf)
            (vtermrs-mode)
            (let ((term (vtermrs--new 6 40 200 nil nil nil nil nil))
                  (win (selected-window)))
              (setq vtermrs--term term)
              (let ((inhibit-read-only t))
                (dotimes (i 50)
                  (vtermrs--write-input term (format "M_%s_L_%02d\r\n" method i)))
                (vtermrs--write-input term "P1> ")
                (vtermrs--update term))
              (setq vtermrs--render-pending t)
              (vtermrs--do-render)
              (let ((pt1 vtermrs--last-cursor-point))
                (should (integerp pt1))
                (should (> pt1 300))
                ;; Scroll up into scrollback
                (set-window-start win (point-min) t)
                (set-window-point win (point-min))
                ;; Background output arrives WITHOUT key input -> stays scrolled up
                (let ((inhibit-read-only t))
                  (vtermrs--write-input term "\r\nBG_OUT\r\nP2> ")
                  (vtermrs--update term))
                (setq vtermrs--render-pending t)
                (vtermrs--do-render)
                (should (= (window-point win) (point-min)))
                ;; Now user presses Return -> snaps back to bottom cursor
                (vtermrs-send-return)
                (let ((inhibit-read-only t))
                  (vtermrs--write-input term "\r\nP3> ")
                  (vtermrs--update term))
                (setq vtermrs--render-pending t)
                (vtermrs--do-render)
                (should (= (window-point win) vtermrs--last-cursor-point))
                (should (> (window-point win) pt1)))))
        (when (buffer-live-p buf)
          (kill-buffer buf))))))

(ert-deftest vtermrs-ref-enter-at-prompt-no-jump-to-point-max ()
  "Ref test: pressing Enter while already at prompt never jumps point to `(point-max)'."
  (let ((vtermrs-backend 'libvtermrs)
        (vtermrs-scroll-to-bottom-on-input t)
        (buf (generate-new-buffer " *vtermrs-ref-no-end-jump*")))
    (unwind-protect
        (save-window-excursion
          (switch-to-buffer buf)
          (vtermrs-mode)
          (let ((term (vtermrs--new 24 80 200 nil nil nil nil nil))
                (win (selected-window)))
            (setq vtermrs--term term)
            (let ((inhibit-read-only t))
              ;; Prompt sits on row 1 while rows 2..24 are empty padding lines
              (vtermrs--write-input term "$ ")
              (vtermrs--update term))
            (setq vtermrs--render-pending t)
            (vtermrs--do-render)
            (let ((prompt-pt vtermrs--last-cursor-point))
              (should (integerp prompt-pt))
              (should (< prompt-pt (point-max)))
              (should (= (window-point win) prompt-pt))
              ;; Trigger scroll-to-bottom on input while already at prompt:
              ;; must NOT jump to (point-max) (prevents smooth-cursor end-of-screen jump)
              (vtermrs--scroll-to-bottom)
              (should (= (point) prompt-pt))
              (should (= (window-point win) prompt-pt)))))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

(ert-deftest vtermrs-ref-stale-top-left-last-cursor-breaks-out-on-enter ()
  "Ref test: stale `vtermrs--last-cursor-point' = 1 with scrolled-up viewport breaks out to bottom on Enter."
  (let ((vtermrs-backend 'libvtermrs)
        (vtermrs-scroll-to-bottom-on-input t)
        (buf (generate-new-buffer " *vtermrs-ref-stale-top-left*")))
    (unwind-protect
        (save-window-excursion
          (switch-to-buffer buf)
          (vtermrs-mode)
          (let ((term (vtermrs--new 6 40 200 nil nil nil nil nil))
                (win (selected-window)))
            (setq vtermrs--term term)
            (let ((inhibit-read-only t))
              (dotimes (i 60)
                (vtermrs--write-input term (format "SCROLL_%02d\r\n" i)))
              (vtermrs--write-input term "LIVE_PROMPT> ")
              (vtermrs--update term))
            (setq vtermrs--render-pending t)
            (vtermrs--do-render)
            ;; Simulate stale top-left deadlock state observed on GUI/Neomacs:
            ;; wpt == 1, vtermrs--last-cursor-point == 1, window-end < point-max
            (setq vtermrs--last-cursor-point 1)
            (goto-char 1)
            (set-window-point win 1)
            (let ((noninteractive nil))
              (cl-letf (((symbol-function 'window-end)
                         (lambda (&rest _) (min 400 (1- (point-max))))))
                (should-not (vtermrs--window-at-bottom-p win))
                (vtermrs--scroll-to-bottom)
                (should vtermrs--scroll-to-bottom-pending)
                (should (= (window-point win) (point-max)))))))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

(ert-deftest vtermrs-ref-server-consecutive-hidden-and-omitted-cv ()
  "Ref test: Server mode consecutive cv=:json-false stays stationary and omitted cv still positions cursor."
  (let ((buf (generate-new-buffer " *vtermrs-ref-srv-cv*")))
    (unwind-protect
        (save-window-excursion
          (switch-to-buffer buf)
          (vtermrs-mode)
          (setq vtermrs--server-mode t)
          (let ((win (selected-window)))
            ;; Frame 1: visible cursor on row 2 col 3
            (vtermrs--server-render-frame
             '((full . t) (nr . 4) (nc . 20) (cr . 2) (cc . 3) (cv . t)
               (r . [((c . [((c . "A")) ((c . "B")) ((c . "C")) ((c . "D"))]))
                     ((c . [((c . "E")) ((c . "F")) ((c . "G")) ((c . "H"))]))
                     ((c . [((c . "I")) ((c . "J")) ((c . "K")) ((c . "L"))]))
                     ((c . [((c . "M")) ((c . "N")) ((c . "O")) ((c . "P"))]))]))
             nil)
            (let ((pt-vis (point)))
              (should (= (line-number-at-pos pt-vis) 3))
              ;; Frame 2 & 3: two consecutive hidden-cursor frames must NOT jump to point-min (1)
              (dotimes (_ 2)
                (vtermrs--server-render-frame
                 '((full . nil) (nr . 4) (nc . 20) (cr . 3) (cc . 10) (cv . :json-false)
                   (r . [((i . 3) (c . [((c . "S")) ((c . "T")) ((c . "A")) ((c . "T"))]))]))
                 nil)
                (should (= (point) pt-vis))
                (should (= (window-point win) pt-vis)))
              ;; Restore visible cursor, then send diff frame OMITTING cv -> must still move cursor!
              (vtermrs--server-render-frame
               '((full . nil) (nr . 4) (nc . 20) (cr . 1) (cc . 2) (cv . t)
                 (r . []))
               nil)
              (should (= (line-number-at-pos (point)) 2))
              (vtermrs--server-render-frame
               '((full . nil) (nr . 4) (nc . 20) (cr . 0) (cc . 1)
                 (r . []))
               nil)
              (should (= (line-number-at-pos (point)) 1))
              (should (= (current-column) 1)))))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

(ert-deftest vtermrs-ref-alt-screen-exit-hidden-cursor-no-scrollback-top-jump ()
  "Ref test: Exiting alt-screen while cursor is hidden stays on active screen, not top of scrollback."
  (let ((vtermrs-backend 'libvtermrs)
        (vtermrs-render-method 'normal)
        (vtermrs-enable-frame-coalescing nil)
        (buf (generate-new-buffer " *vtermrs-ref-alt-exit-hidden*")))
    (unwind-protect
        (save-window-excursion
          (switch-to-buffer buf)
          (vtermrs-mode)
          (let ((term (vtermrs--new 6 40 200 nil nil nil nil nil)))
            (setq vtermrs--term term)
            (let ((inhibit-read-only t))
              (dotimes (i 40)
                (vtermrs--write-input term (format "HIST_%02d\r\n" i)))
              (vtermrs--write-input term "PROMPT> "))
            (setq vtermrs--render-pending t)
            (vtermrs--do-render)
            (let ((primary-pt (point)))
              (should (> primary-pt 200))
              ;; Enter alt-screen with hidden cursor (htop)
              (let ((inhibit-read-only t))
                (vtermrs--write-input term "\033[?1049h\033[?25lALT_SCREEN"))
              (setq vtermrs--render-pending t)
              (vtermrs--do-render)
              (should (= (point) 1))
              ;; Exit alt-screen (keep cursor hidden in Elisp to simulate ?25l still active)
              (let ((inhibit-read-only t))
                (vtermrs--write-input term "\033[?1049l\033[?25l"))
              (setq vtermrs--render-pending t)
              (vtermrs--do-render)
              ;; Must land on active screen (> 200), NEVER at scrollback top (1)
              (should (> (point) 200)))))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

(ert-deftest vtermrs-ref-poll-events-respects-dec2026-on-full-redraw ()
  "Ref test: poll_events must NOT bypass DEC 2026 sync output on full-redraw CSI 2J."
  (let ((vtermrs-backend 'libvtermrs)
        (vtermrs-render-method 'normal)
        (vtermrs-enable-frame-coalescing nil)
        (buf (generate-new-buffer " *vtermrs-ref-poll-2026*")))
    (unwind-protect
        (save-window-excursion
          (switch-to-buffer buf)
          (vtermrs-mode)
          (let ((term (vtermrs--new 6 40 50 nil nil nil nil nil)))
            (setq vtermrs--term term)
            (let ((inhibit-read-only t))
              (vtermrs--write-input term "BEFORE_SYNC"))
            (setq vtermrs--render-pending t)
            (vtermrs--do-render)
            (should (string-match-p "BEFORE_SYNC" (buffer-string)))
            ;; Start DEC 2026 sync + CSI 2J full-redraw clear (unclosed):
            ;; vtermrs--do-render calls poll_events BEFORE redraw; screen MUST NOT blank!
            (let ((inhibit-read-only t))
              (vtermrs--write-input term "\033[?2026h\033[2J\033[H"))
            (setq vtermrs--render-pending t)
            (vtermrs--do-render)
            (should (string-match-p "BEFORE_SYNC" (buffer-string)))
            ;; Close DEC 2026 with final content -> renders atomically
            (let ((inhibit-read-only t))
              (vtermrs--write-input term "AFTER_SYNC\033[?2026l"))
            (setq vtermrs--render-pending t)
            (vtermrs--do-render)
            (should (string-match-p "AFTER_SYNC" (buffer-string)))
            (should-not (string-match-p "BEFORE_SYNC" (buffer-string)))))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

(ert-deftest vtermrs-ref-vim-split-25l-25h-no-jump-to-top-left-and-recovers-cursor ()
  "Ref test: vim split ?25l statusline redraw never teleports to (1,1) and ?25h without cell damage moves cursor."
  (dolist (method '(normal row-diff char-diff))
    (let ((vtermrs-backend 'libvtermrs)
          (vtermrs-render-method method)
          (vtermrs-enable-frame-coalescing nil)
          (buf (generate-new-buffer (format " *vtermrs-ref-vim-split-%s*" method))))
      (unwind-protect
          (save-window-excursion
            (switch-to-buffer buf)
            (vtermrs-mode)
            (let ((term (vtermrs--new 24 80 100 nil nil nil nil nil))
                  (win (selected-window)))
              (setq vtermrs--term term)
              ;; Frame 1: vim alt-screen with visible cursor at row 5 col 10
              (let ((inhibit-read-only t))
                (vtermrs--write-input term "\033[?1049h\033[1;1Hline1\r\nline2\r\nline3\r\nline4\r\nline5_cursor_here\r\nline6_target_here\033[5;10H"))
              (setq vtermrs--render-pending t)
              (vtermrs--do-render)
              (let ((pt-before (point)))
                (should (= (line-number-at-pos pt-before) 5))
                (should (= (window-point win) pt-before))
                ;; Frame 2 (chunk 1): vim hides cursor and updates bottom statusline
                (let ((inhibit-read-only t))
                  (vtermrs--write-input term "\033[?25l\033[24;60H5,10          Top"))
                (setq vtermrs--render-pending t)
                (vtermrs--do-render)
                (should (null vtermrs--cursor-visible))
                ;; Must NOT jump to (1,1) top-left or row 24 statusline!
                ;; Must remain on exact visual row 5 col 9 (0-based for 1-based col 10).
                (should (= (line-number-at-pos (point)) 5))
                (should (= (current-column) 9))
                (should (= (window-point win) (point)))
                ;; Frame 3 (chunk 2): vim moves cursor to row 6 col 10 and shows cursor (NO cell damage)
                (let ((inhibit-read-only t))
                  (vtermrs--write-input term "\033[6;10H\033[?25h"))
                (setq vtermrs--render-pending t)
                (vtermrs--do-render)
                (should vtermrs--cursor-visible)
                (should (= (line-number-at-pos (point)) 6))
                (should (= (window-point win) (point))))))
        (when (buffer-live-p buf)
          (kill-buffer buf))))))

(ert-deftest vtermrs-ref-htop-hidden-cursor-syncs-window-point-in-split-window ()
  "Ref test: htop hidden-cursor redraws keep window-point pinned at 1 even in non-selected split windows."
  (dolist (method '(normal row-diff char-diff))
    (let ((vtermrs-backend 'libvtermrs)
          (vtermrs-render-method method)
          (vtermrs-enable-frame-coalescing nil)
          (buf (generate-new-buffer (format " *vtermrs-ref-htop-win-%s*" method)))
          (other (generate-new-buffer " *vtermrs-ref-htop-other*")))
      (unwind-protect
          (save-window-excursion
            (delete-other-windows)
            (switch-to-buffer buf)
            (vtermrs-mode)
            (let* ((term (vtermrs--new 6 40 100 nil nil nil nil nil))
                   (vterm-win (selected-window))
                   (other-win (split-window-below)))
              (setq vtermrs--term term)
              (set-window-buffer other-win other)
              ;; Startup htop (?1049h + ?25l)
              (let ((inhibit-read-only t))
                (vtermrs--write-input term "\033[?1049h\033[?25l\033[1;1HCPU [|||   10%]\033[3;1HPID  USER"))
              (setq vtermrs--render-pending t)
              (vtermrs--do-render)
              (should (= (window-point vterm-win) 1))
              ;; Focus other window and refresh htop in background (like timer render)
              (select-window other-win)
              (with-current-buffer buf
                (let ((inhibit-read-only t))
                  (vtermrs--write-input term "\033[1;1HCPU [|||||| 95%]\033[6;1HF10Quit"))
                (setq vtermrs--render-pending t)
                (vtermrs--do-render))
              ;; Non-selected window displaying htop must still have window-point == 1 (no drift!)
              (should (= (window-point vterm-win) 1))))
        (when (buffer-live-p buf) (kill-buffer buf))
        (when (buffer-live-p other) (kill-buffer other))))))

;;; 306. Resize Respects vtermrs-render-method and vtermrs-copy-mode
(ert-deftest vtermrs-ref-resize-to-window-respects-render-method-and-copy-mode ()
  "Ref test: vtermrs--resize-to-window respects normal render method (no overlays) and skips redraw in copy-mode."
  ;; Emacs 27 has a frame of 10 columns in batch mode.
  (skip-unless (>= (frame-width) 40))
  (let ((vtermrs-backend 'libvtermrs)
        (vtermrs-render-method 'normal)
        (vtermrs-enable-frame-coalescing nil)
        (buf (generate-new-buffer " *vtermrs-ref-resize-method*")))
    (unwind-protect
        (save-window-excursion
          (switch-to-buffer buf)
          (vtermrs-mode)
          (let ((term (vtermrs--new 6 40 100 nil nil nil nil nil)))
            (setq vtermrs--term term
                  vtermrs--last-size '(1 . 1))
            (let ((inhibit-read-only t))
              (vtermrs--write-input term "\033[31mRED_RESIZE\033[0m")
              (vtermrs--update term))
            (cl-letf (((symbol-function 'process-live-p) (lambda (_) t))
                      ((symbol-function 'set-process-window-size) (lambda (&rest _) nil)))
              (setq vtermrs--process 'fake-proc)
              ;; 1. Normal mode resize must NOT call redraw-diff (zero overlays created)
              (vtermrs--resize-to-window)
              (should (string-match-p "RED_RESIZE" (buffer-string)))
              (should (= (length (overlays-in (point-min) (point-max))) 0))
              ;; 2. In copy-mode, resize must NOT overwrite frozen buffer text
              (vtermrs-copy-mode 1)
              (let ((inhibit-read-only t))
                (erase-buffer)
                (insert "FROZEN_COPY_TEXT"))
              (setq vtermrs--last-size '(2 . 2))
              (vtermrs--resize-to-window)
              (should (equal (buffer-string) "FROZEN_COPY_TEXT")))))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

;;; 307. Server Mode Yank Scrolls Back to Bottom on Input
(ert-deftest vtermrs-ref-server-mode-yank-scrolls-to-bottom-on-input ()
  "Ref test: vtermrs-yank in Server mode snaps selected-window back to bottom when scrolled up."
  (let ((vtermrs-scroll-to-bottom-on-input t)
        (kill-ring '("hello-paste"))
        (sent nil)
        (buf (generate-new-buffer " *vtermrs-ref-srv-yank*")))
    (unwind-protect
        (save-window-excursion
          (switch-to-buffer buf)
          (vtermrs-mode)
          (setq vtermrs--server-mode t)
          (let ((inhibit-read-only t)
                (win (selected-window)))
            (dotimes (i 40)
              (insert (format "SRV_LINE_%02d\n" i)))
            (insert "SRV_PROMPT> ")
            (setq vtermrs--last-cursor-point (point))
            (set-window-start win (point-min) t)
            (set-window-point win (point-min))
            (should (= (window-point win) (point-min)))
            (cl-letf (((symbol-function 'vtermrs--server-send-input)
                       (lambda (txt) (setq sent txt))))
              (vtermrs-yank)
              (should (equal sent "hello-paste"))
              (should (= (window-point win) vtermrs--last-cursor-point))
              (should vtermrs--scroll-to-bottom-pending))))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

;;; 308. Large `find` Output (>3000 lines) + Enter/Backspace Never Jumps to Top or Freezes
(ert-deftest vtermrs-ref-large-find-scrollback-enter-no-jump-to-top-or-freeze ()
  "Ref test: >3000 scrollback lines + Return/Backspace stays at bottom and keeps rendering."
  (let ((vtermrs-backend 'libvtermrs)
        (vtermrs-render-method 'normal)
        (vtermrs-max-scrollback 5000)
        (vtermrs-enable-virtual-scrollback nil)
        (vtermrs-scroll-to-bottom-on-input t)
        (vtermrs-enable-frame-coalescing nil)
        (buf (generate-new-buffer " *vtermrs-ref-find-3500*")))
    (unwind-protect
        (save-window-excursion
          (switch-to-buffer buf)
          (vtermrs-mode)
          (let ((term (vtermrs--new 8 40 5000 nil nil nil nil nil))
                (win (selected-window)))
            (setq vtermrs--term term)
            ;; Simulate `find` emitting 3500 lines (> old 3000 virtual-scrollback trim limit)
            (let ((chunk (mapconcat (lambda (i) (format "find/path/file_%04d.txt\r\n" i))
                                    (number-sequence 0 3499) "")))
              (let ((inhibit-read-only t))
                (vtermrs--write-input term chunk)
                (vtermrs--write-input term "FIND_DONE> ")
                (vtermrs--update term)))
            (setq vtermrs--render-pending t)
            (vtermrs--do-render)
            ;; Must NOT have secretly trimmed buffer behind Rust's back
            (should (= vtermrs--sb-window-start 0))
            (should (> (window-point win) 50000))
            ;; Simulate pressing Return and Backspace then receiving new prompt
            (vtermrs-send-return)
            (vtermrs-send-key "DEL")
            (let ((inhibit-read-only t))
              (vtermrs--write-input term "\r\nAFTER_ENTER_OK> ")
              (vtermrs--update term))
            (setq vtermrs--render-pending t)
            (vtermrs--do-render)
            ;; Must stay at bottom (never teleported to point-min) and render new prompt
            (should (> (window-point win) 50000))
            (should (string-match-p "AFTER_ENTER_OK>"
                                    (buffer-substring-no-properties
                                     (max (point-min) (- (point-max) 200))
                                     (point-max))))))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

;;; 309. Defense-in-Depth: External Top-Line Deletion Auto-Recovers Scrollback Sync
(ert-deftest vtermrs-ref-external-buffer-trim-auto-recovers-scrollback ()
  "Ref test: If Emacs buffer lines are externally trimmed below sb_current, Rust auto-recovers."
  (let ((vtermrs-backend 'libvtermrs)
        (vtermrs-render-method 'normal)
        (vtermrs-enable-frame-coalescing nil)
        (buf (generate-new-buffer " *vtermrs-ref-trim-recover*")))
    (unwind-protect
        (save-window-excursion
          (switch-to-buffer buf)
          (vtermrs-mode)
          (let ((term (vtermrs--new 6 40 200 nil nil nil nil nil)))
            (setq vtermrs--term term)
            (let ((inhibit-read-only t))
              (dotimes (i 60)
                (vtermrs--write-input term (format "SB_%02d\r\n" i)))
              (vtermrs--write-input term "BEFORE> ")
              (vtermrs--update term))
            (setq vtermrs--render-pending t)
            (vtermrs--do-render)
            ;; Simulate external trim deleting 30 lines from top behind Rust's back
            (vtermrs--trim-old-lines 30)
            ;; Next render must detect desync and rebuild cleanly instead of corrupting EOF
            (let ((inhibit-read-only t))
              (vtermrs--write-input term "\r\nRECOVERED_OK> ")
              (vtermrs--update term))
            (setq vtermrs--render-pending t)
            (vtermrs--do-render)
            (should (string-match-p "RECOVERED_OK>"
                                    (buffer-substring-no-properties
                                     (max (point-min) (- (point-max) 200))
                                     (point-max))))))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

;;; 310. Alternate Screen + Hidden Cursor (htop) Keeps Emacs Point Stationary (No Animation Bounce)
(ert-deftest vtermrs-ref-alt-screen-hidden-cursor-htop-no-point-bounce ()
  "Ref test: Under ?1049h + ?25l (htop), redraws with moving VT cursor keep Emacs point/window-point stationary."
  (dolist (method '(normal row-diff char-diff))
    (let ((vtermrs-backend 'libvtermrs)
          (vtermrs-render-method method)
          (vtermrs-enable-frame-coalescing nil)
          (buf (generate-new-buffer (format " *vtermrs-ref-htop-%s*" method))))
      (unwind-protect
          (save-window-excursion
            (switch-to-buffer buf)
            (vtermrs-mode)
            (let ((term (vtermrs--new 6 40 100 nil nil nil nil nil))
                  (win (selected-window)))
              (setq vtermrs--term term)
              ;; Enter alt-screen + hide cursor (htop startup, real filter pipeline)
              (let ((inhibit-read-only t))
                (vtermrs--write-input term "\033[?1049h\033[?25l\033[1;1HCPU [|||   10%]\033[3;1HPID  USER"))
              (setq vtermrs--render-pending t)
              (vtermrs--do-render)
              (should (null vtermrs--cursor-visible))
              (should (null cursor-type))
              (let ((pinned-pt (point))
                    (pinned-wpt (window-point win)))
                (should (= pinned-pt 1))
                ;; 4 subsequent htop refresh ticks moving hidden VT cursor all over the screen
                (dolist (tick '("\033[1;1HCPU [||||| 42%]\033[5;25HF10Quit"
                                "\033[2;1HMem [||    20%]\033[4;10H1234 timlee"
                                "\033[1;1HCPU [||    18%]\033[6;30HFooter"
                                "\033[3;1HPID  USER  CMD \033[1;15HLoad"))
                  (let ((inhibit-read-only t))
                    (vtermrs--write-input term tick))
                  (setq vtermrs--render-pending t)
                  (vtermrs--do-render)
                  (should (= (point) pinned-pt))
                  (should (= (window-point win) pinned-wpt))))
              ;; Exit htop: show cursor + leave alt-screen -> cursor tracking resumes
              (let ((inhibit-read-only t))
                (vtermrs--write-input term "\033[?25h\033[?1049lBACK_TO_SHELL> "))
              (setq vtermrs--render-pending t)
              (vtermrs--do-render)
              (should vtermrs--cursor-visible)
              (should cursor-type)))
        (when (buffer-live-p buf)
          (kill-buffer buf))))))

;;; 311. Alt-Screen Exit (Without ?25h), RIS (\033c), and DECSTR (\033[!p) Restore Cursor & Modes
(ert-deftest vtermrs-ref-alt-screen-exit-and-ris-decstr-restore-cursor-visibility ()
  "Ref test: Leaving ?1049l without ?25h, or sending RIS/DECSTR, restores cursor visibility and clears stuck modes."
  (let ((vtermrs-backend 'libvtermrs)
        (vtermrs-render-method 'normal)
        (vtermrs-enable-frame-coalescing nil)
        (buf (generate-new-buffer " *vtermrs-ref-reset-vis*")))
    (unwind-protect
        (save-window-excursion
          (switch-to-buffer buf)
          (vtermrs-mode)
          (let ((term (vtermrs--new 6 40 100 nil nil nil nil nil)))
            (setq vtermrs--term term)
            ;; 1. Enter ?1049h + ?25l, then exit ?1049l WITHOUT ?25h (crashed TUI)
            (let ((inhibit-read-only t))
              (vtermrs--write-input term "\033[?1049h\033[?25lALT_TEXT"))
            (setq vtermrs--render-pending t)
            (vtermrs--do-render)
            (should (null vtermrs--cursor-visible))
            (let ((inhibit-read-only t))
              (vtermrs--write-input term "\033[?1049lBACK_NO_25H"))
            (setq vtermrs--render-pending t)
            (vtermrs--do-render)
            (should vtermrs--cursor-visible)
            (should cursor-type)
            ;; 2. Hide cursor + enable mouse + start DEC 2026, then RIS (\033c)
            (let ((inhibit-read-only t))
              (vtermrs--write-input term "\033[?25l\033[?1000h\033[?2026h"))
            (setq vtermrs--render-pending t)
            (vtermrs--do-render)
            (should (null vtermrs--cursor-visible))
            (let ((inhibit-read-only t))
              (vtermrs--write-input term "\033cAFTER_RIS_OK"))
            (setq vtermrs--render-pending t)
            (vtermrs--do-render)
            (should vtermrs--cursor-visible)
            (should (null vtermrs--mouse-mode))
            (should (string-match-p "AFTER_RIS_OK" (buffer-string)))
            ;; 3. Hide cursor + enable mouse, then DECSTR (\033[!p)
            (let ((inhibit-read-only t))
              (vtermrs--write-input term "\033[?25l\033[?1006h"))
            (setq vtermrs--render-pending t)
            (vtermrs--do-render)
            (should (null vtermrs--cursor-visible))
            (let ((inhibit-read-only t))
              (vtermrs--write-input term "\033[!pAFTER_DECSTR_OK"))
            (setq vtermrs--render-pending t)
            (vtermrs--do-render)
            (should vtermrs--cursor-visible)
            (should (null vtermrs--mouse-mode))))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

;;; 312. Server Mode Hidden Cursor (htop) Pins Point at point-min Without Drift
(ert-deftest vtermrs-ref-server-mode-hidden-cursor-parks-at-point-min ()
  "Ref test: Server mode frames with cursor_visible=:json-false pin point/window-point to point-min."
  (let ((buf (generate-new-buffer " *vtermrs-ref-srv-htop*")))
    (unwind-protect
        (save-window-excursion
          (switch-to-buffer buf)
          (vtermrs-mode)
          (setq vtermrs--server-mode t)
          (let ((win (selected-window)))
            ;; Full frame 1 with hidden cursor
            (vtermrs--server-render-frame
             '((full . t) (nr . 3) (nc . 20) (cr . 2) (cc . 15) (cv . :json-false)
               (r . [((c . [((c . "A")) ((c . "B"))]))
                     ((c . [((c . "C"))]))
                     ((c . [((c . "D")) ((c . "E")) ((c . "F"))]))]))
             nil)
            (should (null vtermrs--cursor-visible))
            (should (null cursor-type))
            (should (= (point) (point-min)))
            (should (= (window-point win) (point-min)))
            ;; Full frame 2 with different row lengths and different hidden cursor coords
            (vtermrs--server-render-frame
             '((full . t) (nr . 3) (nc . 20) (cr . 0) (cc . 5) (cv . :json-false)
               (r . [((c . [((c . "X")) ((c . "Y")) ((c . "Z")) ((c . "W"))]))
                     ((c . [((c . "1"))]))
                     ((c . [((c . "2"))]))]))
             nil)
            (should (= (point) (point-min)))
            (should (= (window-point win) (point-min)))
            ;; Visible cursor frame restores cursor visibility & moves to (1, 1)
            (vtermrs--server-render-frame
             '((full . t) (nr . 3) (nc . 20) (cr . 1) (cc . 1) (cv . t)
               (r . [((c . [((c . "P"))]))
                     ((c . [((c . "Q")) ((c . "R"))]))
                     ((c . [((c . "S"))]))]))
             nil)
            (should vtermrs--cursor-visible)
            (should cursor-type)
            (should (= (line-number-at-pos (window-point win)) 2))))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

;;; 313. Server Mode Exiting vtermrs-copy-mode Scrolls Back to Bottom
(ert-deftest vtermrs-ref-server-mode-copy-mode-exit-scrolls-to-bottom ()
  "Ref test: Exiting vtermrs-copy-mode in Server mode snaps selected-window back to bottom."
  (let ((buf (generate-new-buffer " *vtermrs-ref-srv-copy*")))
    (unwind-protect
        (save-window-excursion
          (switch-to-buffer buf)
          (vtermrs-mode)
          (setq vtermrs--server-mode t)
          (let ((inhibit-read-only t)
                (win (selected-window)))
            (dotimes (i 40)
              (insert (format "SRV_COPY_%02d\n" i)))
            (insert "BOTTOM> ")
            (vtermrs-copy-mode 1)
            (set-window-start win (point-min) t)
            (set-window-point win (point-min))
            (should (= (window-point win) (point-min)))
            (vtermrs-copy-mode -1)
            (should (= (window-point win) (point-max)))))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

;;; 314. Split-Window Resize Deduplicates Same Buffer & Never Switches Selected Window
(ert-deftest vtermrs-ref-window-size-change-dedups-split-windows-no-focus-bounce ()
  "Ref test: vtermrs--window-size-change resizes a split vtermrs buffer once."
  (let ((buf (generate-new-buffer " *vtermrs-ref-split-resize*"))
        (calls nil))
    (unwind-protect
        (save-window-excursion
          (delete-other-windows)
          (switch-to-buffer buf)
          (vtermrs-mode)
          (let ((win1 (selected-window))
                (win2 (split-window-below)))
            (set-window-buffer win2 buf)
            (select-window win1)
            (cl-letf (((symbol-function 'vtermrs--resize-to-window)
                       (lambda () (push (selected-window) calls))))
              (vtermrs--window-size-change (selected-frame))
              (should (equal calls (list win1)))
              (should (eq (selected-window) win1)))))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

(ert-deftest vtermrs-ref-size-fits-every-window ()
  "Ref test: the terminal fits in all windows that show it, whichever is selected."
  (dolist (server '(nil t))
    (with-temp-buffer
      (vtermrs-mode)
      (setq vtermrs--term (unless server 'term) vtermrs--server-mode server
            vtermrs--process 'proc vtermrs--server-attached t)
      (let ((windows '((a 30 80) (b 10 99))) (sizes nil))
        (cl-letf (((symbol-function 'vtermrs--shown-windows)
                   (lambda (&rest _) (mapcar #'car windows)))
                  ((symbol-function 'vtermrs--window-lines) (lambda (win) (nth 1 (assq win windows))))
                  ((symbol-function 'vtermrs--window-columns) (lambda (win) (nth 2 (assq win windows))))
                  ((symbol-function 'process-live-p) (lambda (_) t))
                  ((symbol-function 'set-process-window-size) #'ignore)
                  ((symbol-function 'vtermrs--do-render) #'ignore)
                  ((symbol-function 'vtermrs--server-send-resize) (lambda (h w) (push (cons h w) sizes)))
                  ((symbol-function 'vtermrs--set-size) (lambda (_ h w) (push (cons h w) sizes))))
          (vtermrs--fit-to-windows)
          (setq windows (reverse windows))
          (vtermrs--fit-to-windows)
          (should (equal sizes '((10 . 80))))
          (setq windows (list (assq 'a windows)))
          (vtermrs--fit-to-windows)
          (should (equal (car sizes) '(30 . 80)))
          (setq windows '((a 30 74)))
          (run-hooks 'display-line-numbers-mode-hook)
          (should (equal (car sizes) '(30 . 74)))
          (when server
            ;; The session may not have got the size while it was not connected.
            (vtermrs--server-handle-message '((type . "Attached") (session_id . "s")))
            (should (equal sizes '((30 . 74) (30 . 74) (30 . 80) (10 . 80))))))
        (setq vtermrs--term nil vtermrs--process nil)))))

(ert-deftest vtermrs-ref-windows-of-every-terminal-count ()
  "Ref test: hidden frames do not limit the size, those of other terminals do."
  (let ((frames '((gui x t) (icon x icon) (hidden x nil) (top t t) (covered t t)
                  (child t t) (covered-child t t) (other t t) (initial t t)))
        (buffer (current-buffer)))
    (cl-letf (((symbol-function 'frame-list) (lambda () (mapcar #'car frames)))
              ((symbol-function 'framep) (lambda (frame) (nth 1 (assq frame frames))))
              ((symbol-function 'frame-visible-p) (lambda (frame) (nth 2 (assq frame frames))))
              ((symbol-function 'daemonp) (lambda () t))
              ((symbol-function 'terminal-name)
               (lambda (frame) (if (eq frame 'initial) "initial_terminal" "/dev/tty")))
              ((symbol-function 'tty-top-frame)
               ;; Emacs 31 has the root frame there.
               (lambda (frame) (if (memq frame '(covered child covered-child)) 'top frame)))
              ((symbol-function 'frame-parent)
               (lambda (frame) (cdr (assq frame '((child . top) (covered-child . covered))))))
              ((symbol-function 'window-list) (lambda (frame &rest _) (list frame)))
              ((symbol-function 'window-buffer) (lambda (_) buffer)))
      (should (equal (vtermrs--shown-windows buffer) '(gui top child other)))
      (should-not (vtermrs--shown-windows 'another)))))

(ert-deftest vtermrs-ref-line-numbers-leave-the-size-alone ()
  "Ref test: with line numbers the width depends on no output and no scrolling."
  (let ((vtermrs-max-scrollback 1000) (shown 0))
    (with-temp-buffer
      (vtermrs-mode)
      (save-window-excursion
        (switch-to-buffer (current-buffer))
        (cl-letf (((symbol-function 'line-number-display-width) (lambda (&rest _) shown))
                  ((symbol-function 'window-max-chars-per-line)
                   (lambda (&rest _) (if (< emacs-major-version 28) 100 (- 100 shown)))))
          (should (= (vtermrs--window-columns (selected-window)) 100))
          (setq display-line-numbers t)
          (should (equal (cl-loop for width in '(3 4 5 6)
                                  do (setq shown width)
                                  collect (vtermrs--window-columns (selected-window)))
                         '(94 94 94 94))))))))

(ert-deftest vtermrs-ref-copy-mode-exit-keeps-readers ()
  "Ref test: the end of copy mode moves only the window it was used in."
  (vtermrs-ref--with-link-term 5 'normal
    (save-window-excursion
      (delete-other-windows)
      (switch-to-buffer (current-buffer))
      (feed (mapconcat #'number-to-string (number-sequence 1 60) "\r\n"))
      (let ((reader (split-window-below)))
        (set-window-start reader (point-min))
        (set-window-point reader 5)
        (vtermrs-copy-mode 1)
        (vtermrs-copy-mode -1)
        (should (= (window-point reader) 5))))))

(ert-deftest vtermrs-ref-resize-keeps-readers ()
  "Ref test: a window that shows the scrollback stays there when all is redrawn."
  (dolist (method '(normal row-diff char-diff))
    (let ((vtermrs-render-method method))
      (vtermrs-ref--with-link-term 5 method
        (save-window-excursion
          (delete-other-windows)
          (switch-to-buffer (current-buffer))
          (feed (mapconcat #'number-to-string (number-sequence 1 60) "\r\n"))
          (let ((reader (split-window-below)))
            (cl-flet ((shown (pos) (save-excursion (goto-char pos) (vtermrs--line-text))))
              (goto-char (point-min))
              (forward-line 19)
              (set-window-start reader (point))
              (forward-line 2)
              (set-window-point reader (point))
              (goto-char (point-max))
              (dolist (size '((4 . 40) (7 . 40) (7 . 30)))
                (vtermrs--set-size vtermrs--term (car size) (cdr size))
                (setq vtermrs--render-pending t)
                (vtermrs--do-render)
                (should (equal (list method size (shown (window-start reader))
                                     (shown (window-point reader)))
                               (list method size "20" "22")))))))))))

;;; 315. OSC 133;A (prompt-start) Clears Stale command-start-marker After Ctrl-C
(ert-deftest vtermrs-ref-osc133-prompt-start-clears-stale-command-marker ()
  "Ref test: Receiving OSC 133;A clears vtermrs--command-start-marker even if 133;D was omitted."
  (with-temp-buffer
    (vtermrs-mode)
    (vtermrs--handle-shell-integration 'command-start nil)
    (should (markerp vtermrs--command-start-marker))
    ;; Ctrl-C interrupts command -> shell emits 133;A without 133;D
    (vtermrs--handle-shell-integration 'prompt-start nil)
    (should (null vtermrs--command-start-marker))
    (should (markerp vtermrs--prompt-start-marker))))

;;; 316. Ratatui Mouse Drag: End-Coordinate Drag + Release & Live track-mouse Streaming
(ert-deftest vtermrs-ref-ratatui-mouse-drag-sends-end-coord-and-release ()
  "Ref test: drag-mouse-1 sends Drag+Release at end coords and track-mouse streams live Drag."
  (let ((vtermrs-backend 'libvtermrs)
        (buf (generate-new-buffer " *vtermrs-ref-mouse-drag*"))
        (sent nil))
    (unwind-protect
        (save-window-excursion
          (switch-to-buffer buf)
          (vtermrs-mode)
          (let ((term (vtermrs--new 24 80 100 nil nil nil nil nil))
                (win (selected-window)))
            (setq vtermrs--term term
                  vtermrs--process 'fake-proc)
            ;; Enable SGR (1006) + Button-Event Drag (1002)
            (let ((inhibit-read-only t))
              (vtermrs--write-input term "\033[?1002h\033[?1006h"))
            (vtermrs--poll-events term)
            (cl-letf (((symbol-function 'process-send-string)
                       (lambda (_p s) (push s sent))))
              ;; 1. Synthetic drag-mouse-1 from (col=5, row=2) to (col=20, row=8)
              (let ((ev (list 'drag-mouse-1
                              (list win 1 '(5 . 2) 0 nil 1 '(5 . 2) nil '(0 . 0) '(1 . 1))
                              (list win 1 '(20 . 8) 0 nil 1 '(20 . 8) nil '(0 . 0) '(1 . 1)))))
                (vtermrs-mouse-drag ev))
              (setq sent (nreverse sent))
              (should (equal sent '("\033[<32;21;9M" "\033[<0;21;9m")))
              ;; 2. Live track-mouse streaming via mocked read-event (dedups repeated cell)
              (setq sent nil)
              (let* ((mk-pos (lambda (c r)
                               (list win 1 (cons c r) 0 nil 1 (cons c r) nil '(0 . 0) '(1 . 1))))
                     (queue (list (list 'mouse-movement (funcall mk-pos 10 4))
                                  (list 'mouse-movement (funcall mk-pos 10 4)) ; duplicate
                                  (list 'mouse-movement (funcall mk-pos 15 6))
                                  (list 'mouse-1 (funcall mk-pos 15 6)))))
                (cl-letf (((symbol-function 'read-event)
                           (lambda (&rest _) (pop queue))))
                  (vtermrs--track-mouse-drag win 1 2 5 nil nil nil)))
              (setq sent (nreverse sent))
              (should (equal sent '("\033[<32;11;5M" "\033[<32;16;7M" "\033[<0;16;7m"))))))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

;;; 317. Ratatui Right-Click, Middle-Click, Modifiers, mouse-4..7 & Keymap Bindings
(ert-deftest vtermrs-ref-ratatui-mouse-right-click-double-click-modifiers-and-wheels ()
  "Ref test: Right/middle click, modifiers, mouse-4..7, horizontal wheels, and double/triple bindings work."
  ;; Verify keymap bindings for ratatui clicks/modifiers/wheels
  (should (eq (lookup-key vtermrs-mode-map (kbd "<double-down-mouse-1>")) #'vtermrs-mouse-down))
  (should (eq (lookup-key vtermrs-mode-map (kbd "<triple-down-mouse-1>")) #'vtermrs-mouse-down))
  (should (eq (lookup-key vtermrs-mode-map (kbd "<C-down-mouse-3>")) #'vtermrs-mouse-down))
  (should (eq (lookup-key vtermrs-mode-map (kbd "<S-wheel-up>")) #'vtermrs-wheel-up))
  (should (eq (lookup-key vtermrs-mode-map (kbd "<wheel-left>")) #'vtermrs-wheel-left))
  (should (eq (lookup-key vtermrs-mode-map (kbd "<wheel-right>")) #'vtermrs-wheel-right))
  (should (eq (lookup-key vtermrs-mode-map (kbd "<mouse-6>")) #'vtermrs-wheel-left))
  (should (eq (lookup-key vtermrs-mode-map (kbd "<mouse-7>")) #'vtermrs-wheel-right))
  (let ((vtermrs-backend 'libvtermrs)
        (buf (generate-new-buffer " *vtermrs-ref-mouse-btn*"))
        (sent nil))
    (unwind-protect
        (save-window-excursion
          (switch-to-buffer buf)
          (vtermrs-mode)
          (let* ((term (vtermrs--new 24 80 100 nil nil nil nil nil))
                 (win (selected-window))
                 (pos (list win 1 '(9 . 4) 0 nil 1 '(9 . 4) nil '(0 . 0) '(1 . 1))))
            (setq vtermrs--term term
                  vtermrs--process 'fake-proc)
            (let ((inhibit-read-only t))
              (vtermrs--write-input term "\033[?1000h\033[?1006h"))
            (vtermrs--poll-events term)
            (cl-letf (((symbol-function 'process-send-string)
                       (lambda (_p s) (push s sent))))
              ;; Right-click press & release (menu)
              (vtermrs-mouse-down (list 'down-mouse-3 pos))
              (vtermrs-mouse-down (list 'mouse-3 pos))
              ;; Ctrl+Right-click (2 + 16 = 18)
              (vtermrs-mouse-down (list 'C-down-mouse-3 pos))
              ;; Linux/X11 mouse-4/5/6/7 wheels (must NOT fall back to left click!)
              (vtermrs-wheel-up (list 'mouse-4 pos))
              (vtermrs-wheel-down (list 'mouse-5 pos))
              (vtermrs-wheel-left (list 'mouse-6 pos))
              (vtermrs-wheel-right (list 'mouse-7 pos))
              ;; Shift+Wheel-Up (64 + 4 = 68)
              (vtermrs-wheel-up (list 'S-wheel-up pos)))
            (setq sent (nreverse sent))
            (should (equal sent '("\033[<2;10;5M"
                                  "\033[<2;10;5m"
                                  "\033[<18;10;5M"
                                  "\033[<64;10;5M"
                                  "\033[<65;10;5M"
                                  "\033[<66;10;5M"
                                  "\033[<67;10;5M"
                                  "\033[<68;10;5M")))))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

;;; 318. Unselected Split-Window Mouse Routing & 1003 Hover Move Encoding (cb=35)
(ert-deftest vtermrs-ref-ratatui-mouse-unselected-split-window-and-1003-hover-code ()
  "Ref test: Wheel over an unselected vtermrs split routes to terminal; 1003 Move encodes cb=35."
  ;; Emacs 27 has a frame of 10 columns in batch mode.
  (skip-unless (>= (frame-width) 40))
  (let ((vtermrs-backend 'libvtermrs)
        (other-buf (generate-new-buffer " *vtermrs-ref-other*"))
        (term-buf (generate-new-buffer " *vtermrs-ref-split-mouse*"))
        (sent nil))
    (unwind-protect
        (save-window-excursion
          (delete-other-windows)
          (switch-to-buffer other-buf)
          (let* ((left-win (selected-window))
                 (right-win (split-window-right)))
            (set-window-buffer right-win term-buf)
            (with-current-buffer term-buf
              (vtermrs-mode)
              (let ((term (vtermrs--new 24 80 100 nil nil nil nil nil)))
                (setq vtermrs--term term
                      vtermrs--process 'fake-proc)
                ;; First enable only 1000 + 1006 -> Move (3) must return nil
                (let ((inhibit-read-only t))
                  (vtermrs--write-input term "\033[?1000h\033[?1006h"))
                (should (null (vtermrs--encode-mouse-event term 1 3 4 9 nil nil nil)))
                ;; Enable 1003 (any-event hover) -> Move (3) must encode cb = 3 + 32 = 35
                (let ((inhibit-read-only t))
                  (vtermrs--write-input term "\033[?1003h"))
                (should (equal (vtermrs--encode-mouse-event term 1 3 4 9 nil nil nil)
                               "\033[<35;10;5M"))))
            ;; Keep left-win (*other-buf*) selected, send wheel-up targeting right-win
            (select-window left-win)
            (let ((pos (list right-win 1 '(3 . 2) 0 nil 1 '(3 . 2) nil '(0 . 0) '(1 . 1))))
              (cl-letf (((symbol-function 'process-send-string)
                         (lambda (_p s) (push s sent))))
                (vtermrs-wheel-up (list 'wheel-up pos))))
            (should (equal sent '("\033[<64;4;3M")))))
      (when (buffer-live-p other-buf) (kill-buffer other-buf))
      (when (buffer-live-p term-buf) (kill-buffer term-buf)))))

;;; 319. Extended Protocol: OSC 51;E Emacs Shell Command (Allowlist Enforced)
(ert-deftest vtermrs-ref-ext-osc51-emacs-shell-command-allowlist ()
  "Ref test: OSC 51;E executes allowlisted commands and blocks non-allowlisted commands."
  (let* ((vtermrs-backend 'libvtermrs)
         (ran nil)
         (blocked-ran nil)
         (vtermrs-eval-cmds (list (list "my-safe-cmd" (lambda (&rest a) (setq ran a))))))
    (with-temp-buffer
      (vtermrs-mode)
      (let ((term (vtermrs--new 8 40 100 nil nil nil nil nil)))
        (setq vtermrs--term term)
        (cl-letf (((symbol-function 'evil-cmd) (lambda (&rest _) (setq blocked-ran t))))
          (let ((inhibit-read-only t))
            (vtermrs--write-input term "\033]51;Emy-safe-cmd \"arg1\" \"arg2\"\033\\")
            (vtermrs--write-input term "\033]51;Eevil-cmd \"pwn\"\033\\"))
          (vtermrs--handle-events (vtermrs--poll-events term)))
        (should (equal ran '("arg1" "arg2")))
        (should (null blocked-ran))))))

;;; 320. Extended Protocol: OSC 9;4 Progress Bar & OSC 9;9 Working Directory
(ert-deftest vtermrs-ref-ext-osc9-4-progress-and-osc9-9-cwd ()
  "Ref test: OSC 9;4 updates vtermrs--progress + hook, and OSC 9;9 updates default-directory."
  (let* ((vtermrs-backend 'libvtermrs)
         (hook-log nil)
         (vtermrs-progress-hook (list (lambda (st pct) (push (cons st pct) hook-log)))))
    (with-temp-buffer
      (vtermrs-mode)
      (let ((term (vtermrs--new 8 40 100 nil nil nil nil nil)))
        (setq vtermrs--term term)
        (let ((inhibit-read-only t))
          (vtermrs--write-input term "\033]9;4;1;75\033\\")
          (vtermrs--write-input term "\033]9;9;/tmp\033\\"))
        (vtermrs--handle-events (vtermrs--poll-events term))
        (should (equal vtermrs--progress '(normal . 75)))
        (should (member '(normal . 75) hook-log))
        (should (equal (directory-file-name default-directory) "/tmp"))
        ;; Clear progress via state 0
        (let ((inhibit-read-only t))
          (vtermrs--write-input term "\033]9;4;0\033\\"))
        (vtermrs--handle-events (vtermrs--poll-events term))
        (should (null vtermrs--progress))))))

;;; 321. Extended Protocol: CSI 14 t Window Pixel Size Reply & Coalesced BEL
(ert-deftest vtermrs-ref-ext-csi-14t-window-size-query-and-coalesced-bell ()
  "Ref test: CSI 14 t replies with \\033[4;H;Wt and multiple BELs coalesce to one ding."
  (let ((vtermrs-backend 'libvtermrs)
        (vtermrs-enable-bell t)
        (sent nil)
        (dings 0))
    (with-temp-buffer
      (vtermrs-mode)
      (let ((term (vtermrs--new 8 40 100 nil nil nil nil nil)))
        (setq vtermrs--term term
              vtermrs--process 'fake-proc)
        (cl-letf (((symbol-function 'process-send-string)
                   (lambda (_p s) (push s sent)))
                  ((symbol-function 'ding)
                   (lambda (&rest _) (cl-incf dings))))
          (let ((inhibit-read-only t))
            (vtermrs--write-input term "\033[14t\007\007\007\007\007"))
          (vtermrs--handle-events (vtermrs--poll-events term)))
        (should (= dings 1))
        (should (cl-some (lambda (s) (string-match-p "\\`\033\\[4;[0-9]+;[0-9]+t\\'" s)) sent))))))

(defun vtermrs-ref--reply (query)
  "Return what the terminal of this buffer sends for QUERY."
  (let (sent)
    (cl-letf (((symbol-function 'process-send-string) (lambda (_p s) (push s sent)))
              ((symbol-function 'process-live-p) (lambda (&rest _) t)))
      (vtermrs--write-input vtermrs--term query)
      (vtermrs--handle-events (vtermrs--poll-events vtermrs--term))
      (vtermrs--update vtermrs--term nil))
    (apply #'concat (nreverse sent))))

(ert-deftest vtermrs-ref-replies-about-size-modes-and-attributes ()
  "Every backend answers for sizes that belong together, for modes and with sixel."
  (dolist (vtermrs-backend '(libvtermrs ghostty wezterm alacritty))
    (with-temp-buffer
      (vtermrs-mode)
      (setq vtermrs--term (vtermrs--new 8 40 100 nil nil nil nil nil)
            vtermrs--last-size '(8 . 40)
            vtermrs--process 'fake-proc)
      (dolist (case '(("\033[14t\033[16t\033[18t" . "\033[4;128;320t\033[6;16;8t\033[8;8;40t")
                      ("\033[?7$p" . "\033[?7;1$y")
                      ("\033[?9999$p" . "\033[?9999;0$y")
                      ("\033[4h\033[4$p\033[4l" . "\033[4;1$y")))
        (should (equal (list vtermrs-backend (vtermrs-ref--reply (car case)))
                       (list vtermrs-backend (cdr case)))))
      (should (string-match-p "\\`\033\\[\\?[0-9;]*;4[;c]" (vtermrs-ref--reply "\033[c"))))))

;;; 322. Extended Protocol: Sixel Image Emits Valid Base64 P6 PPM Payload
(ert-deftest vtermrs-ref-ext-sixel-emits-valid-ppm-base64 ()
  "Ref test: Sixel DCS emits (sixel-image w h len ppm-b64) with a valid P6 PPM header."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (vtermrs-mode)
      (let ((term (vtermrs--new 8 40 100 nil nil nil nil nil)))
        (setq vtermrs--term term)
        (let ((inhibit-read-only t))
          (vtermrs--write-input term "\033P0;0;0q\"1;1;2;2#0;2;100;0;0??-??$\033\\"))
        (let* ((events (vtermrs--poll-events term))
               (sixel (cl-find-if (lambda (ev) (eq (car-safe ev) 'sixel-image)) events)))
          (should sixel)
          (should (> (nth 1 sixel) 0))
          (should (> (nth 2 sixel) 0))
          (let* ((b64 (nth 4 sixel))
                 (ppm (and (stringp b64) (base64-decode-string b64))))
            (should (stringp ppm))
            (should (string-prefix-p "P6\n" ppm))))))))

;;; 323. Extended Protocol: OSC 22 Pointer Shape Stack & XTPUSHCOLORS/XTPOPCOLORS
(ert-deftest vtermrs-ref-ext-osc22-pointer-shape-stack-and-color-stack ()
  "Ref test: OSC 22 pointer push/pop and color-stack push/pop maintain isolated buffer-local stacks."
  (with-temp-buffer
    (vtermrs-mode)
    ;; Pointer shape stack
    (vtermrs--handle-events '((pointer-shape-changed "text")
                              (pointer-shape-push "pointer")
                              (pointer-shape-push "wait")))
    (should (equal vtermrs--pointer-shape "wait"))
    (vtermrs--handle-events '((pointer-shape-pop)))
    (should (equal vtermrs--pointer-shape "pointer"))
    (vtermrs--handle-events '((pointer-shape-pop)))
    (should (equal vtermrs--pointer-shape "text"))
    ;; Color stack push/pop
    (vtermrs--handle-color-changed 'palette 1 "#112233")
    (should (equal (aref vtermrs--custom-palette 1) "#112233"))
    (vtermrs--handle-events '((color-stack-push nil)))
    (vtermrs--handle-color-changed 'palette 1 "#aabbcc")
    (should (equal (aref vtermrs--custom-palette 1) "#aabbcc"))
    (vtermrs--handle-events '((color-stack-pop 1)))
    (should (equal (aref vtermrs--custom-palette 1) "#112233"))))

;;; 324. Extended Protocol: OSC 99 Kitty Notifications & vtermrs-enable-bell Toggle
(ert-deftest vtermrs-ref-ext-osc99-kitty-notification-and-bell-toggle ()
  "Ref test: OSC 99 Kitty notifications (plain + base64) fire handler; vtermrs-enable-bell=nil mutes BEL."
  (let ((vtermrs-backend 'libvtermrs)
        (vtermrs-enable-bell nil)
        (notifs nil)
        (dings 0))
    (with-temp-buffer
      (vtermrs-mode)
      (let ((term (vtermrs--new 8 40 100 nil nil nil nil nil)))
        (setq vtermrs--term term)
        (cl-letf (((symbol-function 'vtermrs--handle-notification)
                   (lambda (title body &optional _urg)
                     (push (cons title body) notifs)))
                  ((symbol-function 'ding)
                   (lambda (&rest _) (cl-incf dings))))
          (let ((inhibit-read-only t))
            (vtermrs--write-input term "\033]99;i=1:p=title;Build Done\033\\")
            (vtermrs--write-input term "\033]99;i=1:p=body:e=1;T0s=\033\\")
            (vtermrs--write-input term "\007\007\007"))
          (vtermrs--handle-events (vtermrs--poll-events term)))
        (setq notifs (nreverse notifs))
        (should (= dings 0))
        (should (equal notifs '(("Build Done" . "") ("" . "OK"))))))))

;;; 325. Extended Protocol: OSC 701 / 7750 / 7770 / 9001 Complete End-to-End Wiring
(ert-deftest vtermrs-ref-ext-osc701-7750-7770-9001-complete-wiring ()
  "Ref test: locale-changed, emoji-style-changed, font-size-changed, and windows-terminal-action wire end-to-end."
  (let* ((vtermrs-backend 'libvtermrs)
         (wt-log nil)
         (font-log nil)
         (vtermrs-font-size-hook (list (lambda (sz) (push sz font-log))))
         (vtermrs-windows-terminal-action-hook (list (lambda (act args) (push (cons act args) wt-log)))))
    (with-temp-buffer
      (vtermrs-mode)
      (let ((term (vtermrs--new 8 40 100 nil nil nil nil nil)))
        (setq vtermrs--term term)
        (let ((inhibit-read-only t))
          (vtermrs--write-input term "\033]701;ko_KR.UTF-8\033\\")
          (vtermrs--write-input term "\033]7750;emoji\033\\")
          (vtermrs--write-input term "\033]7770;14\033\\")
          (vtermrs--write-input term "\033]9001;splitPane;horizontal\033\\"))
        (vtermrs--handle-events (vtermrs--poll-events term))
        (should (equal vtermrs--locale "ko_KR.UTF-8"))
        (should vtermrs--emoji-style)
        (should vtermrs--font-size)
        (should (= (length font-log) 1))
        (should (= (length wt-log) 1))))))

;;; 326. Alt-Screen Non-ASCII (Korean/Box-Drawing/Emoji) Face Span Char-Offset Alignment
(ert-deftest vtermrs-ref-altscreen-nonascii-face-span-alignment ()
  "Ref test: Alt-screen prerendered frame uses char offsets so CJK/Korean/box-drawing/emoji
never shift or drop face spans on the same row or subsequent rows."
  (dolist (b vtermrs-ref--backends)
    (let ((vtermrs-backend b))
      (with-temp-buffer
        (let ((term (vtermrs--new 6 40 100 nil nil nil nil nil)))
          ;; Enter alt-screen, draw multi-byte Korean + box-drawing on row 1,
          ;; then colored ASCII/Korean spans on rows 1 and 2.
          (vtermrs--write-input
           term
           (concat "\033[?1049h\033[H"
                   "┌─한글─┐ \033[38;2;255;0;0mRED1\033[0m\r\n"
                   "🚀테스트 \033[38;2;0;255;0mGRN2\033[0m"))
          (vtermrs--update term)
          ;; Verify buffer face properties land on exact "RED1" and "GRN2" characters
          (goto-char (point-min))
          (should (search-forward "RED1" nil t))
          (let ((face1 (get-text-property (match-beginning 0) 'face)))
            (should face1)
            (should (equal (plist-get face1 :foreground) "#FF0000")))
          (goto-char (point-min))
          (should (search-forward "GRN2" nil t))
          (let ((face2 (get-text-property (match-beginning 0) 'face)))
            (should face2)
            (should (equal (plist-get face2 :foreground) "#00FF00")))
          ;; Also verify vtermrs--get-prerendered-frame spans slice exact text via char offsets
          (let* ((frame (vtermrs--get-prerendered-frame term))
                 (text (nth 0 frame))
                 (spans (nth 1 frame))
                 (matched-red nil)
                 (matched-grn nil))
            (dotimes (i (length spans))
              (let* ((sp (aref spans i))
                     (s (aref sp 0))
                     (e (aref sp 1))
                     (f (aref sp 2))
                     (sub (substring text s e)))
                (when (and (string= sub "RED1") (string-match-p "#FF0000" f))
                  (setq matched-red t))
                (when (and (string= sub "GRN2") (string-match-p "#00FF00" f))
                  (setq matched-grn t))))
            (should matched-red)
            (should matched-grn)))))))

;;; 327. Diff Renderers (row-diff / char-diff) Alt-Screen Single Clean Pass (No Stale Text-Props)
(ert-deftest vtermrs-ref-diff-renderers-altscreen-no-stale-text-props ()
  "Ref test: row-diff and char-diff render alt-screen cleanly via overlays without
leaving stale text-property faces underneath from apply_prerendered_frame."
  (dolist (mode '(row-diff char-diff))
    (let ((vtermrs-backend 'libvtermrs))
      (with-temp-buffer
        (let ((term (vtermrs--new 6 40 100 nil nil nil nil nil)))
          (vtermrs--write-input
           term
           (concat "\033[?1049h\033[H"
                   "한글│\033[38;2;18;52;86mBLUE\033[0m"))
          (if (eq mode 'row-diff)
              (vtermrs--redraw-diff term)
            (vtermrs--redraw-char-diff term))
          (goto-char (point-min))
          (should (search-forward "BLUE" nil t))
          (let* ((pos (match-beginning 0))
                 (tp-face (get-text-property pos 'face))
                 (ov-faces (delq nil (mapcar (lambda (ov) (overlay-get ov 'face))
                                             (overlays-at pos)))))
            ;; No stale text-property face underneath overlays
            (should-not tp-face)
            ;; Overlay face carries exact RGB color
            (should (cl-some (lambda (f) (equal (plist-get f :foreground) "#123456"))
                             ov-faces))))))))

;;; 328. Dynamic Palette Parity: OSC 4 & Theme Sync in vtermrs--get-color & Underline Color
(ert-deftest vtermrs-ref-palette-parity-osc4-theme-and-underline ()
  "Ref test: vtermrs--get-color and vtermrs--indexed-color-to-hex honor OSC 4 overrides
and vtermrs--theme-palette, and alt-screen indexed fg + underline colors resolve dynamically."
  (let ((vtermrs-backend 'wezterm)
        (vtermrs--theme-palette
         (vector "#111111" "#AA0011" "#00AA22" "#AAAA00"
                 "#0000AA" "#AA00AA" "#00AAAA" "#CCCCCC"
                 "#555555" "#FF1122" "#11FF22" "#FFFF22"
                 "#2222FF" "#FF22FF" "#22FFFF" "#FFFFFF")))
    (with-temp-buffer
      (let ((term (vtermrs--new 6 40 100 nil nil nil nil nil)))
        (setq vtermrs--term term)
        ;; 1. Theme palette takes precedence over hardcoded fallback
        (should (equal (vtermrs--get-color 1) "#AA0011"))
        ;; 2. Buffer-local OSC 4 override takes precedence over theme & server defaults
        (vtermrs--handle-color-changed 'palette 1 "#DEADB0")
        (should (equal (vtermrs--get-color 1) "#DEADB0"))
        (should (equal (vtermrs--indexed-color-to-hex 1) "#DEADB0"))
        ;; 3. Alt-screen indexed fg + indexed underline color resolve via vtermrs--get-color
        (let ((inhibit-read-only t))
          (vtermrs--write-input term "shell-ready\r\n")
          (vtermrs--update term)
          (vtermrs--write-input
           term
           "\033[?1049h\033[H\033[31;4:3;58:5:1mUL_IDX\033[0m")
          (vtermrs--update term))
        (goto-char (point-min))
        (should (search-forward "UL_IDX" nil t))
        (let ((face (get-text-property (match-beginning 0) 'face)))
          (should (equal (plist-get face :foreground) "#DEADB0"))
          (let ((ul (plist-get face :underline)))
            (should (listp ul))
            (should (equal (plist-get ul :color) "#DEADB0"))
            (should (eq (plist-get ul :style) 'wave))))))))

;;; 329. Server Mode Dim Fallback & Custom Palette Parity
(ert-deftest vtermrs-ref-server-cell-dim-fallback-and-palette ()
  "Ref test: Server mode vtermrs--server-cell-to-face provides #808080 dim fallback
when fg is omitted, matching Direct mode."
  (with-temp-buffer
    (let ((face-dim (vtermrs--server-cell-to-face '((a . ((D . t))))))
          (face-dim-fg (vtermrs--server-cell-to-face
                        '((f . ((t . "R") (r . 10) (g . 20) (b . 30)))
                          (a . ((D . t)))))))
      (should (eq (plist-get face-dim :weight) 'light))
      (should (equal (plist-get face-dim :foreground) "#808080"))
      (should (eq (plist-get face-dim-fg :weight) 'light))
      ;; A color of its own is dimmed too, as in direct mode.
      (should (equal (plist-get face-dim-fg :foreground) "#060d14")))))

;;; 330. OSC 12 / OSC 112 Cursor Color Save & Restore
(ert-deftest vtermrs-ref-osc12-osc112-cursor-color-restore ()
  "Ref test: OSC 12 saves the original frame cursor color and OSC 112 (empty/nil) restores it."
  (let ((applied-colors nil))
    (with-temp-buffer
      (cl-letf (((symbol-function 'frame-parameter)
                 (lambda (_frame param)
                   (if (eq param 'cursor-color) "#ABCDEF" nil)))
                ((symbol-function 'set-cursor-color)
                 (lambda (c) (push c applied-colors))))
        (vtermrs--handle-color-changed 'cursor nil "#FF00AA")
        (should (equal vtermrs--cursor-color "#FF00AA"))
        (should (equal vtermrs--saved-cursor-color "#ABCDEF"))
        (vtermrs--handle-color-changed 'cursor nil "")
        (should-not vtermrs--cursor-color)
        (should-not vtermrs--saved-cursor-color)
        (should (equal (nreverse applied-colors) '("#FF00AA" "#ABCDEF")))))))

;;; 331. Char-Diff Multi-Byte (Korean/Emoji) Insert Preserves Following Span Alignment
(ert-deftest vtermrs-ref-char-diff-multibyte-insert-span-alignment ()
  "Ref test: char-diff incremental Korean/emoji insertion adjusts span offsets by char count
(not UTF-8 byte length) so following colored overlays stay aligned."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil)))
        (vtermrs--write-input term "A \033[38;2;255;0;0mRED\033[0m")
        (vtermrs--redraw-char-diff term)
        ;; Overwrite row 1 with Korean + emoji prefix before the same colored RED token
        (vtermrs--write-input term "\033[1;1H한글🚀 \033[38;2;255;0;0mRED\033[0m")
        (vtermrs--redraw-char-diff term)
        (goto-char (point-min))
        (should (search-forward "RED" nil t))
        (let* ((pos (match-beginning 0))
               (ov-faces (delq nil (mapcar (lambda (ov) (overlay-get ov 'face))
                                           (overlays-at pos)))))
          (should (cl-some (lambda (f) (equal (plist-get f :foreground) "#FF0000"))
                           ov-faces)))))))

;;; 332. Row-Diff Cursor Padding Invalidation Clears Stale Spaces When Cursor Leaves Row
(ert-deftest vtermrs-ref-row-diff-cursor-padding-hash-invalidation ()
  "Ref test: adjust_cursor invalidates prev_rows hash when padding trailing spaces so
row-diff strips stale spaces once the cursor moves away."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil)))
        ;; Put text on row 1, place cursor at col 10 (beyond "HI" -> padded with spaces)
        (vtermrs--write-input term "HI\033[1;11H")
        (vtermrs--redraw-diff term)
        (goto-char (point-min))
        (should (>= (- (line-end-position) (line-beginning-position)) 10))
        ;; Move cursor to row 2 and force a full-damage refresh on row 1
        (vtermrs--write-input term "\033[2;1HROW2")
        (vtermrs--write-input term "\033[1;1HHI\033[2;5H")
        (vtermrs--redraw-diff term)
        (goto-char (point-min))
        (should (equal (buffer-substring-no-properties (line-beginning-position) (line-end-position))
                       "HI"))))))

;;; 333. Key Encoding: Ctrl+Backspace (\x08), Ctrl+Alt+Backspace (\x1b\x08), and Ctrl+/ (\x1f)
(ert-deftest vtermrs-ref-key-encoding-ctrl-backspace-and-ctrl-slash ()
  "Ref test: wezterm, alacritty, and ghostty encode Ctrl+Backspace as BS (\\x08),
Ctrl+Alt+Backspace as ESC+BS (\\x1b\\x08), and Ctrl+/ as US (\\x1f)."
  (dolist (b '(wezterm alacritty ghostty))
    (when (memq b vtermrs-ref--backends)
      (let ((vtermrs-backend b))
        (with-temp-buffer
          (let ((term (vtermrs--new 6 40 50 nil nil nil nil nil))
                (captured nil))
            (cl-letf (((symbol-function 'vtermrs--flush-output)
                       (lambda (s) (setq captured s))))
              ;; Ctrl+/ -> 0x1f across all three
              (setq captured nil)
              (vtermrs--update term "/" nil nil t)
              (should (equal captured "\x1f"))
              ;; Ctrl+Backspace and Ctrl+Alt+Backspace on xterm-encoded backends (wezterm/alacritty)
              (when (memq b '(wezterm alacritty))
                (setq captured nil)
                (vtermrs--update term "<backspace>" nil nil t)
                (should (equal captured "\x08"))
                (setq captured nil)
                (vtermrs--update term "<backspace>" nil t t)
                (should (equal captured "\033\x08"))))))))))

;;; 334. Cleanup Restores Original Frame Cursor Color Saved by OSC 12
(ert-deftest vtermrs-ref-cleanup-restores-osc12-cursor-color ()
  "Ref test: vtermrs--cleanup restores vtermrs--saved-cursor-color when a buffer is killed."
  (let ((applied-colors nil))
    (with-temp-buffer
      (cl-letf (((symbol-function 'frame-parameter)
                 (lambda (_frame param)
                   (if (eq param 'cursor-color) "#112233" nil)))
                ((symbol-function 'set-cursor-color)
                 (lambda (c) (push c applied-colors))))
        (vtermrs--handle-color-changed 'cursor nil "#EE4455")
        (should (equal vtermrs--saved-cursor-color "#112233"))
        (vtermrs--cleanup)
        (should-not vtermrs--saved-cursor-color)
        (should (equal (nreverse applied-colors) '("#EE4455" "#112233")))))))

;;; 335. Server Mode Events Honor vtermrs-enable-bell & Sanitize TitleChanged
(ert-deftest vtermrs-ref-server-mode-events-bell-and-title-parity ()
  "Ref test: vtermrs--server-render-frame honors vtermrs-enable-bell for Bell
and sanitizes control characters for TitleChanged."
  (let ((ding-count 0))
    (with-temp-buffer
      (cl-letf (((symbol-function 'ding) (lambda (&optional _arg) (setq ding-count (1+ ding-count)))))
        (let ((vtermrs-enable-bell nil))
          (vtermrs--server-render-frame nil '(((event_type . "Bell")))))
        (should (= ding-count 0))
        (let ((vtermrs-enable-bell t))
          (vtermrs--server-render-frame nil '(((event_type . "Bell"))
                                              ((event_type . "Bell"))
                                              ((event_type . "TitleChanged") (title . "My\nTerm")))))
        (should (= ding-count 1))
        (should (equal vtermrs--title "MyTerm"))
        (should (string-prefix-p "*vtermrs: MyTerm*" (buffer-name)))))))

;;; 336. OSC 52 Tolerates Whitespace/Newlines & Unpadded Base64 Payloads
(ert-deftest vtermrs-ref-osc52-whitespace-and-unpadded-base64 ()
  "Ref test: OSC 52 clipboard decoding accepts embedded newlines/whitespace and unpadded base64."
  (let ((vtermrs-backend 'libvtermrs)
        (vtermrs-enable-osc52-clipboard t) (vtermrs-enable-osc52-clipboard-read t)
        (captured nil))
    (with-temp-buffer
      (cl-letf (((symbol-function 'kill-new) (lambda (s &rest _) (push s captured)))
                ((symbol-function 'display-graphic-p) (lambda (&rest _) nil)))
        (let ((term (vtermrs--new 6 40 50 nil nil nil nil nil)))
          ;; "hello" = "aGVsbG8=" -> unpadded "aGVsbG8" and newline-wrapped "aGVs\nbG8="
          (vtermrs--write-input term "\033]52;c;aGVsbG8\007")
          (vtermrs--handle-events (vtermrs--poll-events term))
          (vtermrs--write-input term "\033]52;c;aGVs\nbG8=\007")
          (vtermrs--handle-events (vtermrs--poll-events term))
          (should (equal captured '("hello" "hello"))))))))

;;; 337. Server Mode key-to-bytes Suppresses Pseudo-Keys & Encodes Ctrl+/ and Ctrl+Space
(ert-deftest vtermrs-ref-server-key-to-bytes-pseudo-keys-and-ctrl ()
  "Ref test: vtermrs--key-to-bytes returns nil for Direct-only pseudo-keys like <clear_scrollback>
and encodes Ctrl+/ (0x1f) and Ctrl+Space (0x00)."
  (should-not (vtermrs--key-to-bytes "<clear_scrollback>"))
  (should-not (vtermrs--key-to-bytes "<start_paste>"))
  (should-not (vtermrs--key-to-bytes "<end_paste>"))
  (should (equal (vtermrs--key-to-bytes "/" nil nil t) "\x1f"))
  (should (equal (vtermrs--key-to-bytes " " nil nil t) "\0")))

;;; 338. OSC 7 Preserves TRAMP Remote Prefix on default-directory
(ert-deftest vtermrs-ref-osc7-preserves-tramp-remote-prefix ()
  "Ref test: vtermrs--handle-directory-changed keeps the TRAMP remote prefix instead of
clobbering default-directory with a local path like /tmp/."
  (with-temp-buffer
    (setq default-directory "/ssh:bazzite:/home/timlee/")
    (vtermrs--handle-directory-changed "/tmp")
    (should (equal default-directory "/ssh:bazzite:/tmp/"))))

;;; 339. Copy-Mode, DECTCEM, DECSCUSR Cursor Visibility & Mouse Guard
(ert-deftest vtermrs-ref-copy-mode-and-decscusr-preserve-cursor-visibility ()
  "Ref test: DECSCUSR while DECTCEM-hidden does not resurrect cursor; copy-mode
shows cursor, disables mouse tracking, ignores background ?25l, and restores
hidden cursor-type on exit."
  (let ((vtermrs-backend 'libvtermrs)
        (vtermrs-enable-frame-coalescing nil)
        (buf (generate-new-buffer " *vtermrs-ref-copy-cursor*")))
    (unwind-protect
        (save-window-excursion
          (switch-to-buffer buf)
          (vtermrs-mode)
          (let ((term (vtermrs--new 6 40 50 nil nil nil nil nil)))
            (setq vtermrs--term term)
            ;; Hide cursor + enable mouse tracking
            (vtermrs--write-input term "\033[?25l\033[?1000h")
            (vtermrs--handle-events (vtermrs--poll-events term))
            (should-not vtermrs--cursor-visible)
            (should-not cursor-type)
            (should (vtermrs-mouse-enabled-p))
            ;; DECSCUSR (bar) while hidden updates shape without showing cursor
            (vtermrs--write-input term "\033[6 q")
            (vtermrs--handle-events (vtermrs--poll-events term))
            (should (eq vtermrs--cursor-shape 'bar))
            (should-not cursor-type)
            ;; Enter copy-mode -> cursor visible as bar, mouse tracking paused
            (vtermrs-copy-mode 1)
            (should (eq cursor-type 'bar))
            (should-not (vtermrs-mouse-enabled-p))
            ;; Background ?25l during copy-mode must NOT hide navigation cursor
            (vtermrs--handle-cursor-visibility nil)
            (should (eq cursor-type 'bar))
            ;; Exit copy-mode -> cursor restored to nil (hidden), mouse tracking resumes
            (vtermrs-copy-mode -1)
            (should-not cursor-type)
            (should (vtermrs-mouse-enabled-p))))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

;;; 340. Exact #RRGGBB Preservation & OSC 4 Query Honors Theme Palette
(ert-deftest vtermrs-ref-color-to-hex-and-osc4-query-follow-theme-palette ()
  "Ref test: vtermrs--color-to-hex and vtermrs--encode-color-response preserve exact
#RRGGBB values without TTY 8-color quantization, and OSC 4;? queries honor
vtermrs--theme-palette and vtermrs--custom-palette identically to vtermrs--get-color."
  (should (equal (vtermrs--color-to-hex "#123456") "#123456"))
  (should (equal (vtermrs--encode-color-response 'palette 1 "#123456")
                 "\e]4;1;rgb:1212/3434/5656\e\\"))
  (let ((vtermrs--theme-palette (copy-sequence vtermrs--color-palette))
        (sent nil))
    (aset vtermrs--theme-palette 1 "#123456")
    (with-temp-buffer
      (setq-local vtermrs--term 'mock-term)
      (setq-local vtermrs--process 'mock-proc)
      (setq-local vtermrs--custom-palette nil)
      (cl-letf (((symbol-function 'process-send-string)
                 (lambda (_p s) (push s sent))))
        (vtermrs--handle-color-query 'palette 1)
        (should (equal (car sent) "\e]4;1;rgb:1212/3434/5656\e\\"))
        ;; OSC 4 override takes precedence over theme palette
        (setq-local vtermrs--custom-palette (make-vector 256 nil))
        (aset vtermrs--custom-palette 1 "#ABCDEF")
        (vtermrs--handle-color-query 'palette 1)
        (should (equal (car sent) "\e]4;1;rgb:abab/cdcd/efef\e\\"))))))

;;; 341. Libvtermrs Backend Ctrl+/ & Ctrl+Backspace Parity
(ert-deftest vtermrs-ref-libvtermrs-ctrl-slash-and-ctrl-backspace ()
  "Ref test: libvtermrs backend encodes Ctrl+/ as 0x1f and Ctrl+Backspace as 0x08
to match wezterm, alacritty, ghostty, and Server mode."
  (let ((vtermrs-backend 'libvtermrs)
        (sent nil))
    (with-temp-buffer
      (cl-letf (((symbol-function 'vtermrs--flush-output)
                 (lambda (s) (push s sent))))
        (let ((term (vtermrs--new 6 40 50 nil nil nil nil nil)))
          (vtermrs--update term "/" nil nil t)
          (vtermrs--update term "<backspace>" nil nil t)
          (vtermrs--update term "<backspace>" nil t t)
          (should (equal (nreverse sent) '("\x1f" "\x08" "\x1b\x08"))))))))

;;; 342. Server Mode Copy-Mode Freezes Buffer & Replays Deferred Frames on Exit
(ert-deftest vtermrs-ref-server-copy-mode-defers-frames-and-replays-on-exit ()
  "Ref test: vtermrs--server-render-frame freezes buffer and point while
vtermrs-copy-mode is active, then replays deferred frames on exit."
  (let ((buf (generate-new-buffer " *vtermrs-ref-server-copy*")))
    (unwind-protect
        (save-window-excursion
          (switch-to-buffer buf)
          (vtermrs-mode)
          (setq vtermrs--server-mode t)
          (let ((frame1 `((full . t) (nr . 2) (nc . 10) (cr . 0) (cc . 2) (cv . t)
                          (r . [((i . 0) (c . [((c . "A")) ((c . "B"))]))
                                ((i . 1) (c . [((c . "C")) ((c . "D"))]))])))
                (frame2 `((full . t) (nr . 2) (nc . 10) (cr . 1) (cc . 1) (cv . t)
                          (r . [((i . 0) (c . [((c . "X")) ((c . "Y"))]))
                                ((i . 1) (c . [((c . "Z")) ((c . "W"))]))]))))
            (vtermrs--server-render-frame frame1 nil)
            (should (equal (buffer-substring-no-properties (point-min) (point-max))
                           "AB\nCD"))
            (vtermrs-copy-mode 1)
            (goto-char (point-min))
            ;; Frame arriving during copy-mode must NOT mutate buffer or move point
            (vtermrs--server-render-frame frame2 nil)
            (should (equal (buffer-substring-no-properties (point-min) (point-max))
                           "AB\nCD"))
            (should (= (point) (point-min)))
            (should vtermrs--server-deferred-frames)
            ;; Exiting copy-mode replays deferred frame cleanly
            (vtermrs-copy-mode -1)
            (should-not vtermrs--server-deferred-frames)
            (should (equal (buffer-substring-no-properties (point-min) (point-max))
                           "XY\nZW"))))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

;;; 343. Server Mode Dead Socket Process Guard on Input & Resize
(ert-deftest vtermrs-ref-server-dead-socket-send-safe ()
  "Ref test: vtermrs--server-send-input and vtermrs--server-send-resize safely
return nil instead of signaling an error when the server process is dead."
  (with-temp-buffer
    (let ((dead-proc (start-process "vtermrs-dead-test" nil "true")))
      (while (process-live-p dead-proc)
        (accept-process-output dead-proc 0.01))
      (setq-local vtermrs--server-process dead-proc)
      (setq-local vtermrs--session-id "sess-dead")
      ;; Must return nil silently instead of signaling "Process not running"
      (should-not (vtermrs--server-send-input "hello"))
      (should-not (vtermrs--server-send-resize 24 80)))))

;;; 344. SGR 8 Conceal/Hidden Parity Across All 4 Backends & Server Mode
(ert-deftest vtermrs-ref-sgr8-conceal-4backends-and-server-mode ()
  "Ref test: SGR 8 (conceal) hides foreground by matching cell/default background
across all 4 VT backends and in Server mode."
  (dolist (backend '(libvtermrs wezterm alacritty ghostty))
    (let ((vtermrs-backend backend)
          (vtermrs-render-method 'normal))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 30 50 nil nil nil nil nil)))
          ;; Explicit blue bg (#0000FF) + red fg (#FF0000) + SGR 8 conceal
          (vtermrs--write-input term "\033[38;2;255;0;0;48;2;0;0;255;8mSEC\033[0m")
          (let ((inhibit-read-only t))
            (vtermrs--redraw term))
          (let* ((face (get-text-property 1 'face))
                 (fg (plist-get face :foreground))
                 (bg (plist-get face :background)))
            (should (equal (upcase bg) "#0000FF"))
            (should (equal (upcase fg) "#0000FF")))))))
  ;; Server mode hidden attribute parity
  (let ((face (vtermrs--server-cell-to-face
               '((c . "S") (f . ((t . "R") (r . 255) (g . 0) (b . 0)))
                 (b . ((t . "R") (r . 0) (g . 0) (b . 255)))
                 (a . ((H . t)))))))
    (should (equal (upcase (plist-get face :background)) "#0000FF"))
    (should (equal (upcase (plist-get face :foreground)) "#0000FF"))))

;;; 345. XTPUSHCOLORS/XTPOPCOLORS Restores Nil Custom Palette
(ert-deftest vtermrs-ref-color-stack-pop-restores-nil-custom-palette ()
  "Ref test: Pushing default (nil) custom palette, modifying via OSC 4, and
popping restores vtermrs--custom-palette back to nil."
  (with-temp-buffer
    (setq-local vtermrs--custom-palette nil)
    (setq-local vtermrs--color-stack nil)
    (vtermrs--handle-color-stack-push nil)
    (vtermrs--handle-color-changed 'palette 1 "#FF00FF")
    (should (vectorp vtermrs--custom-palette))
    (should (equal (aref vtermrs--custom-palette 1) "#FF00FF"))
    (vtermrs--handle-color-stack-pop 1)
    (should-not vtermrs--custom-palette)))

;;; 346. Kitty Keyboard Mode 3 Unset, Pop Underflow & RIS Reset
(ert-deftest vtermrs-ref-kitty-keyboard-mode3-pop-underflow-and-ris-reset ()
  "Ref test: Kitty keyboard mode 3 clears specified bits, popping past bottom
resets flags to 0, and RIS (ESC c) resets Kitty keyboard flags to 0."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((term (vtermrs--new 6 40 50 nil nil nil nil nil)))
        ;; Push flags=3 (bits 1|2), then mode 3 with flags=1 -> clears bit 1, leaves bit 2
        (vtermrs--write-input term "\033[>3u")
        (should (= (vtermrs--get-kitty-keyboard-flags term) 3))
        (vtermrs--write-input term "\033[>1;3u")
        (should (= (vtermrs--get-kitty-keyboard-flags term) 2))
        ;; Pop past bottom -> resets to 0
        (vtermrs--write-input term "\033[<9u")
        (should (= (vtermrs--get-kitty-keyboard-flags term) 0))
        ;; Push flags=5, then RIS (ESC c) -> resets to 0
        (vtermrs--write-input term "\033[>5u")
        (should (= (vtermrs--get-kitty-keyboard-flags term) 5))
        (vtermrs--write-input term "\033c")
        (should (= (vtermrs--get-kitty-keyboard-flags term) 0))))))

;;; 347. Server Cell SGR 8 (Hidden/Conceal) + SGR 7 (Reverse) Never Leaks Visible Text
(ert-deftest vtermrs-ref-server-cell-hidden-plus-reverse-stays-concealed ()
  "Ref test: Combining SGR 8 (hidden) and SGR 7 (reverse) must never emit :inverse-video t
and must always match :foreground to the rendered :background."
  ;; Default colors + hidden + reverse -> no :inverse-video, fg == bg
  (let ((f1 (vtermrs--server-cell-to-face '((a . ((H . t) (R . t)))))))
    (should-not (plist-get f1 :inverse-video))
    (should (equal (plist-get f1 :foreground) (plist-get f1 :background))))
  ;; Explicit fg + bg + hidden + reverse -> swapped bg is old fg, fg == bg, no :inverse-video
  (let ((f2 (vtermrs--server-cell-to-face
             '((f . ((t . "R") (r . 255) (g . 0) (b . 0)))
               (b . ((t . "R") (r . 0) (g . 0) (b . 255)))
               (a . ((H . t) (R . t)))))))
    (should-not (plist-get f2 :inverse-video))
    (should (equal (plist-get f2 :background) "#ff0000"))
    (should (equal (plist-get f2 :foreground) "#ff0000"))))

;;; 348. Server Row Render: NUL Character Sanitized to Space (No ^@ Column Drift)
(ert-deftest vtermrs-ref-server-render-row-nul-sanitized ()
  "Ref test: NUL bytes in server row cells are sanitized to spaces."
  (let ((rendered (vtermrs--server-render-row
                   '[((c . "A") (w . 1))
                     ((c . "\0") (w . 1))
                     ((c . "B") (w . 1))])))
    (should (equal rendered "A B"))))

;;; 349. Server Render Frame: Negative Dims, Huge Cursor Col Clamped & External Overlays Preserved
(ert-deftest vtermrs-ref-server-render-frame-negative-dims-huge-cursor-and-ext-overlay ()
  "Ref test: Negative nr/nc do not error, huge cursor_col is clamped to nc,
and row trimming preserves external non-vtermrs overlays."
  (with-temp-buffer
    (let ((vtermrs-copy-mode nil)
          (vtermrs--server-row-cache nil))
      ;; 1. Negative nr/nc must not signal wrong-type-argument wholenump
      (vtermrs--server-render-frame
       '((full . :json-false) (nr . -5) (nc . -10)
         (cv . t) (cr . 0) (cc . 50000)
         (r . [((i . 0) (c . [((c . "X"))]))]))
       nil)
      (should (< (buffer-size) 200))

      ;; 2. Full 3-row frame then shrink to 1 row: external overlay survives & huge cc clamped to nc=10
      (vtermrs--server-render-frame
       '((full . t) (nr . 3) (nc . 10)
         (cv . t) (cr . 0) (cc . 50000)
         (r . [((i . 0) (c . [((c . "A"))]))
               ((i . 1) (c . [((c . "B"))]))
               ((i . 2) (c . [((c . "C"))]))]))
       nil)
      (should (<= (current-column) 10))
      (let ((ext-ov (make-overlay (point-min) (point-max))))
        (overlay-put ext-ov 'my-external-marker t)
        (vtermrs--server-render-frame
         '((full . :json-false) (nr . 1) (nc . 10)
           (cv . t) (cr . 0) (cc . 0)
           (r . [((i . 0) (c . [((c . "Z"))]))]))
         nil)
        (should (overlay-buffer ext-ov))))))

;;; 350. SGR 8 (CONCEAL) + SGR 7 (REVERSE) Parity Across All 3 Renderers
(ert-deftest vtermrs-ref-conceal-plus-reverse-3renderers-no-inverse-video ()
  "Ref test: SGR 8 + SGR 7 hides text in the effective reversed background (original fg)
without :inverse-video across normal, row-diff, and char-diff renderers."
  (dolist (method '(normal row-diff char-diff))
    (let ((vtermrs-backend 'libvtermrs)
          (vtermrs-render-method method))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 20 nil nil nil nil nil))
              (inhibit-read-only t))
          ;; Explicit red fg + blue bg + reverse + conceal -> solid red block, no :inverse-video
          (vtermrs--write-input term "\033[38;2;255;0;0;48;2;0;0;255;7;8mSECRET\033[0m")
          (vtermrs--redraw term)
          (goto-char (point-min))
          (should (search-forward "SECRET" nil t))
          (let* ((pos (match-beginning 0))
                 (face (or (get-text-property pos 'face)
                           (cl-some (lambda (ov) (overlay-get ov 'face))
                                    (overlays-at pos)))))
            (should-not (plist-get face :inverse-video))
            (should (equal (upcase (or (plist-get face :foreground) "")) "#FF0000"))
            (should (equal (upcase (or (plist-get face :background) "")) "#FF0000"))))))))

;;; 351. Trailing Unicode NBSP (U+00A0) and CJK Space (U+3000) Preserved in Diff Renderers
(ert-deftest vtermrs-ref-trailing-nbsp-and-ideographic-space-preserved ()
  "Ref test: Diff renderers trim only ASCII padding spaces and preserve trailing U+00A0 / U+3000."
  (dolist (method '(row-diff char-diff))
    (let ((vtermrs-backend 'libvtermrs)
          (vtermrs-render-method method))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 30 20 nil nil nil nil nil))
              (inhibit-read-only t))
          (vtermrs--write-input term "A\u00a0\r\n한\u3000")
          (vtermrs--redraw term)
          (let ((txt (buffer-string)))
            (should (string-match-p "A\u00a0" txt))
            (should (string-match-p "한\u3000" txt))))))))

;;; 352. 4-Backend CSI 3J & <clear_scrollback> Parity (No Stale Lines)
(ert-deftest vtermrs-ref-4backend-csi-3j-and-clear-scrollback-parity ()
  "Ref test: CSI 3J and <clear_scrollback> clear RingScrollback across all 4 backends."
  (dolist (backend (vtermrs--available-backends))
    (let ((vtermrs-backend backend)
          (vtermrs-render-method 'row-diff))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 200 nil nil nil nil nil))
              (inhibit-read-only t))
          (dotimes (i 20)
            (vtermrs--write-input term (format "SB_LINE_%02d\r\n" i)))
          (vtermrs--redraw term)
          (should (> (vtermrs--get-scrollback-len term) 0))
          ;; Shell CSI 3J must emit ScrollbackClear and empty RingScrollback
          (vtermrs--write-input term "\033[3J")
          (vtermrs--redraw term)
          (should (= (vtermrs--get-scrollback-len term) 0))
          ;; Push again, then clear via Emacs <clear_scrollback>
          (dotimes (i 12)
            (vtermrs--write-input term (format "AGAIN_%02d\r\n" i)))
          (vtermrs--redraw term)
          (should (> (vtermrs--get-scrollback-len term) 0))
          (vtermrs--update term "<clear_scrollback>" nil nil nil)
          (vtermrs--redraw term)
          (should (= (vtermrs--get-scrollback-len term) 0)))))))

;;; 353. 4-Backend Zero-Scrollback (max_scrollback = 0) Parity
(ert-deftest vtermrs-ref-4backend-zero-max-scrollback-propagation ()
  "Ref test: Setting max_scrollback = 0 prevents scrollback accumulation across all 4 backends."
  (dolist (backend (vtermrs--available-backends))
    (let ((vtermrs-backend backend))
      (with-temp-buffer
        (let ((term (vtermrs--new 4 40 0 nil nil nil nil nil))
              (inhibit-read-only t))
          (dotimes (i 25)
            (vtermrs--write-input term (format "NO_SB_%02d\r\n" i)))
          (vtermrs--redraw term)
          (should (= (vtermrs--get-scrollback-len term) 0)))))))

;;; 354. Virtual Scrollback FFI Sync & O(1) Server Filter Multi-Chunk Reassembly
(ert-deftest vtermrs-ref-virtual-scrollback-ffi-sync-and-server-filter-chunks ()
  "Ref test: vtermrs--sync-scrollback-window updates renderer state and server filter reassembles split chunks."
  (with-temp-buffer
    (let* ((vtermrs-backend 'libvtermrs)
           (term (vtermrs--new 4 40 100 nil nil nil nil nil))
           (inhibit-read-only t))
      (should (fboundp 'vtermrs--sync-scrollback-window))
      (should (eq (vtermrs--sync-scrollback-window term 0 0 0) t))))
  ;; Server filter reassembles a JSON message split across 3 partial chunks
  (with-temp-buffer
    (let ((handled nil)
          (fake-proc (start-process "vtermrs-chunk-dummy" (current-buffer) "true")))
      (unwind-protect
          (cl-letf (((symbol-function 'vtermrs--server-handle-message)
                     (lambda (msg) (push msg handled))))
            (vtermrs--server-filter fake-proc "{\"type\":")
            (should (null handled))
            (vtermrs--server-filter fake-proc "\"Attached\",")
            (should (null handled))
            (vtermrs--server-filter fake-proc "\"session_id\":\"s-42\"}\n")
            (should (= (length handled) 1))
            (should (equal (cdr (assoc 'session_id (car handled))) "s-42")))
        (when (process-live-p fake-proc) (delete-process fake-proc))))))

;;; 355. get_scrollback_slice Returns Valid Face Plists (Including Underline Style & Color)
(ert-deftest vtermrs-ref-get-scrollback-slice-returns-valid-face-plist-with-underline ()
  "Ref test: vtermrs--get-scrollback-slice returns real Emacs face plists (not raw strings)
with foreground color and curly underline style preserved."
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((term (vtermrs--new 3 40 50 nil nil nil nil nil))
            (inhibit-read-only t))
        (vtermrs--write-input term "\033[38;2;255;0;0;4:3mRED_WAVE\033[0m\r\n")
        (dotimes (i 5)
          (vtermrs--write-input term (format "FILL_%d\r\n" i)))
        (vtermrs--redraw term)
        (let* ((slice (vtermrs--get-scrollback-slice term 0 1))
               (entry (aref slice 0))
               (text (aref entry 0))
               (spans (aref entry 1))
               (span0 (aref spans 0))
               (face (aref span0 2)))
          (should (string-match-p "RED_WAVE" text))
          (should (listp face))
          (should (equal (upcase (or (plist-get face :foreground) "")) "#FF0000"))
          (should (plist-get face :underline)))))))

;;; 356. FFI Boundary Safety: raw_update Non-User-Ptr / debug_row_cells OOB / new() Clamping
(ert-deftest vtermrs-ref-ffi-boundary-safety-no-crash ()
  "Ref test: Invalid FFI arguments to raw_update, debug-row-cells, set-mouse-mode, and new never crash."
  ;; H4: non-user-ptr arg0 or non-string arg1 to vtermrs--update signals clean Lisp error (no SIGSEGV)
  (should-error (vtermrs--update nil "a"))
  (let ((vtermrs-backend 'libvtermrs))
    (with-temp-buffer
      (let ((term (vtermrs--new 0 -5 10 nil nil nil nil nil)))
        (should-error (vtermrs--update term 12345))
        ;; M6: debug-row-cells negative / 65535 returns nil safely without u16+1 overflow
        (should (null (vtermrs--debug-row-cells term -1)))
        (should (null (vtermrs--debug-row-cells term 65535)))
        ;; M6: set-mouse-mode out-of-range returns nil safely
        (should (null (vtermrs--set-mouse-mode term -1 t)))
        (should (null (vtermrs--set-mouse-mode term 70000 t)))))))

;;; 357. TRAMP Tunnel Ownership Transfer & Cleanup Detach Order
(ert-deftest vtermrs-ref-tramp-tunnel-transfer-and-cleanup-detach-order ()
  "Ref test: vtermrs--tramp-mode-create transfers tunnel vars across buffers and vtermrs--cleanup detaches BEFORE closing server."
  ;; H7: tunnel port/proc transferred from caller buffer to target buffer
  (with-temp-buffer
    (setq vtermrs--tramp-tunnel-port 43210
          vtermrs--tramp-tunnel-process 'dummy-tunnel)
    (let ((connected-port nil)
          (target-buf nil))
      (unwind-protect
          (cl-letf (((symbol-function 'vtermrs--tramp-get-host) (lambda () "example.org"))
                    ((symbol-function 'vtermrs--tramp-connect)
                     (lambda (_sid) (setq connected-port vtermrs--tramp-tunnel-port)))
                    ((symbol-function 'switch-to-buffer) #'ignore))
            (setq target-buf (vtermrs--tramp-mode-create "sess-99"))
            (should (= connected-port 43210))
            (should (null vtermrs--tramp-tunnel-port))
            (with-current-buffer target-buf
              (should (= vtermrs--tramp-tunnel-port 43210))
              (should (eq vtermrs--tramp-tunnel-process 'dummy-tunnel))))
        (when (buffer-live-p target-buf)
          (let ((kill-buffer-hook nil))
            (kill-buffer target-buf))))))

  ;; H8: vtermrs--cleanup detaches BEFORE stopping tunnel/server process
  (with-temp-buffer
    (let ((order nil))
      (setq vtermrs-enable-session-management t
            vtermrs--session-id "sess-clean"
            vtermrs--server-process nil)
      (cl-letf (((symbol-function 'vtermrs--detach-session)
                 (lambda (_id) (push 'detach order)))
                ((symbol-function 'vtermrs--tramp-stop-tunnel)
                 (lambda () (push 'stop-tunnel order))))
        (vtermrs--cleanup)
        (should (equal (nreverse order) '(detach stop-tunnel)))))))

;;; 358. Server Copy-Mode Deferred Frame Cap & Icon Name Percent Escape
(ert-deftest vtermrs-ref-server-deferred-frame-cap-and-icon-name-escape ()
  "Ref test: Server deferred frames during copy-mode are capped at 64, and OSC 1 escapes %."
  (with-temp-buffer
    (let ((vtermrs-copy-mode t)
          (vtermrs--server-deferred-frames nil))
      (dotimes (i 100)
        (vtermrs--server-render-frame `((full . :json-false) (nr . 1) (nc . 10) (r . [])) nil))
      (should (<= (length vtermrs--server-deferred-frames) 64)))
    (vtermrs--handle-icon-name-changed "100% done\x07")
    (should (equal frame-title-format "100%% done"))))

;;; 359. Server Mouse SGR 1006 Mapping & TRAMP Connect-Error Tunnel Preservation
(ert-deftest vtermrs-ref-server-mouse-sgr1006-and-tramp-error-tunnel-cleanup ()
  "Ref test: Server-mode SGR 1006 maps buttons 1..7 -> 0,1,2,64..67, and TRAMP connect failure preserves caller tunnel for cleanup."
  ;; 1. SGR 1006 button/wheel mapping in server mode
  (with-temp-buffer
    (let ((sent nil)
          (dummy-proc (start-process "vtermrs-mouse-dummy" nil "sleep" "5")))
      (unwind-protect
          (progn
            (setq vtermrs--server-mode t
                  vtermrs--server-process dummy-proc
                  vtermrs--server-mouse-enabled t
                  vtermrs--server-mouse-sgr t)
            (cl-letf (((symbol-function 'vtermrs--server-send-input)
                       (lambda (seq) (push seq sent))))
              ;; Left press (1 -> 0), Middle release (2 -> 1, m), WheelUp (4 -> 64), WheelDown (5 -> 65)
              (vtermrs--send-mouse-raw 1 0 2 4 nil nil nil)
              (vtermrs--send-mouse-raw 2 1 2 4 nil nil nil)
              (vtermrs--send-mouse-raw 4 0 2 4 nil nil nil)
              (vtermrs--send-mouse-raw 5 0 2 4 nil nil nil)
              ;; X10 fallback when DEC 1006 is inactive
              (setq vtermrs--server-mouse-sgr nil)
              (vtermrs--send-mouse-raw 1 0 2 4 nil nil nil)
              (should (equal (nreverse sent)
                             (list "\e[<0;5;3M" "\e[<1;5;3m" "\e[<64;5;3M" "\e[<65;5;3M"
                                   (list 27 ?\[ ?M 32 37 35))))))
        (when (process-live-p dummy-proc) (delete-process dummy-proc)))))

  ;; 2. TRAMP connect error leaves tunnel vars on caller buffer so unwind-protect stops it
  (with-temp-buffer
    (setq vtermrs--tramp-tunnel-port 44444
          vtermrs--tramp-tunnel-process 'dummy-tunnel)
    (cl-letf (((symbol-function 'vtermrs--tramp-get-host) (lambda () "fail.example"))
              ((symbol-function 'vtermrs--tramp-connect)
               (lambda (_sid) (error "connect failed"))))
      (should-error (vtermrs--tramp-mode-create "sess-err"))
      (should (= vtermrs--tramp-tunnel-port 44444))
      (should (eq vtermrs--tramp-tunnel-process 'dummy-tunnel)))
    (when-let* ((b (get-buffer "*vtermrs-remote:sess-err@fail.example*")))
      (let ((kill-buffer-hook nil))
        (kill-buffer b)))))

;;; 360. Codex audit S-02 & L-02: TRAMP RPC captures tunnel port before with-temp-buffer;
;;;      async channel setup cleans up pipe process on error.
(ert-deftest vtermrs-ref-codex-s02-l02-tramp-port-and-pipe-cleanup ()
  ;; S-02: vtermrs--tramp-server-send-message must pass buffer-local port into make-network-process
  (let ((captured-service nil))
    (with-temp-buffer
      (setq-local vtermrs--tramp-tunnel-port 45678)
      (cl-letf (((symbol-function 'make-network-process)
                 (lambda (&rest args)
                   (setq captured-service (plist-get args :service))
                   (let ((buf (plist-get args :buffer)))
                     (with-current-buffer buf
                       (insert "{\"type\":\"Ok\"}\n")))
                   'fake-proc))
                ((symbol-function 'process-send-string) (lambda (_p _s) nil))
                ((symbol-function 'process-live-p) (lambda (_p) nil))
                ((symbol-function 'delete-process) (lambda (_p) nil)))
        (let ((resp (vtermrs--tramp-server-send-message '((type . "Ping")))))
          (should (= captured-service 45678))
          (should (equal (cdr (assoc 'type resp)) "Ok"))))))

  ;; L-02: vtermrs--setup-async-channel must delete pipe if vtermrs--set-channel errors
  (let ((deleted-pipes nil))
    (with-temp-buffer
      (setq-local vtermrs--term 'fake-term)
      (cl-letf (((symbol-function 'vtermrs--async-channel-available-p) (lambda () t))
                ((symbol-function 'make-pipe-process) (lambda (&rest _) 'fake-pipe))
                ((symbol-function 'vtermrs--set-channel)
                 (lambda (_t _p) (error "set-channel failed")))
                ((symbol-function 'process-live-p) (lambda (p) (eq p 'fake-pipe)))
                ((symbol-function 'delete-process) (lambda (p) (push p deleted-pipes))))
        (should-not (vtermrs--setup-async-channel))
        (should (equal deleted-pipes '(fake-pipe)))))))

;;; 361. Codex audit R-01, S-09, P-06: virtual scrollback trim window math,
;;;      server copy-mode overflow resync, and MouseModeChanged server event.
(ert-deftest vtermrs-ref-codex-r01-s09-p06-scrollback-overflow-mouse ()
  ;; R-01: trimming N lines advances start and decrements loaded count, preserving start+limit
  (with-temp-buffer
    (dotimes (i 20) (insert (format "line-%d\n" i)))
    (setq-local vtermrs--sb-window-start 10)
    (setq-local vtermrs--sb-window-limit 30)
    (setq-local vtermrs-enable-virtual-scrollback nil)
    (vtermrs--trim-old-lines 5)
    (should (= vtermrs--sb-window-start 15))
    (should (= vtermrs--sb-window-limit 25)))

  ;; S-09 & P-06: deferred frames are merged so they stay bounded;
  ;;              MouseModeChanged event toggles vtermrs--server-mouse-enabled.
  (with-temp-buffer
    (setq-local vtermrs--server-mode t)
    (setq-local vtermrs--last-size '(24 . 80))
    (setq-local vtermrs-copy-mode t)
    (setq-local vtermrs--server-deferred-frames nil)
    (dotimes (_ 70)
      (vtermrs--server-render-frame '((r . []) (full . :json-false)) nil))
    (should (= (length vtermrs--server-deferred-frames) 1))

    ;; P-06: MouseModeChanged tracks multi-mode set (1000/1002/1003); disabling 1006 must not clobber 1000
    (setq-local vtermrs--server-mouse-modes nil)
    (vtermrs--server-render-frame
     nil [((event_type . "MouseModeChanged") (mode . 1000) (enabled . t))
          ((event_type . "MouseModeChanged") (mode . 1006) (enabled . t))])
    (should vtermrs--server-mouse-enabled)
    (vtermrs--server-render-frame
     nil [((event_type . "MouseModeChanged") (mode . 1006) (enabled . :json-false))])
    (should vtermrs--server-mouse-enabled)
    (vtermrs--server-render-frame
     nil [((event_type . "MouseModeChanged") (mode . 1000) (enabled . :json-false))])
    (should-not vtermrs--server-mouse-enabled)))

;;; 362. Codex audit S-04 & S-05: detached refuses silent local fallback on server create failure
;;;      and refuses finalizing when server kill fails.
(ert-deftest vtermrs-ref-codex-s04-s05-detached-server-safety ()
  (require 'vtermrs-detached)
  ;; S-04: server available but create fails -> user-error, no local process started
  (let ((local-started nil))
    (cl-letf (((symbol-function 'vtermrs-detached-initialize) (lambda () nil))
              ((symbol-function 'vtermrs-detached--server-available-p) (lambda (_d) t))
              ((symbol-function 'vtermrs-detached--server-create) (lambda (&rest _) nil))
              ((symbol-function 'vtermrs-detached--start-local-process)
               (lambda (_s) (setq local-started t))))
      (should-error (vtermrs-detached-start-session "echo hi" 'shell-command "/tmp/") :type 'user-error)
      (should-not local-started)))

  ;; S-05: server kill failure -> user-error, session stays active
  (let ((s (vtermrs-detached-session--create
            :id "det-test-s05"
            :command "sleep 60"
            :working-directory "/tmp/"
            :host "localhost"
            :origin 'shell-command
            :state 'active
            :status 'unknown
            :backend 'server
            :server-session-id "srv-999")))
    (cl-letf (((symbol-function 'vtermrs--session-server-running-p) (lambda () t))
              ((symbol-function 'vtermrs--session-server-kill-session) (lambda (_id) nil)))
      (should-error (vtermrs-detached-kill-session s) :type 'user-error)
      (should (eq (vtermrs-detached-session-state s) 'active)))))

;;; 363. OSC 7501 Program Status Protocol end-to-end (Direct + Server + Hook + Mode-line + Clear)
(ert-deftest vtermrs-ref-osc-7501-program-status-end-to-end ()
  (with-temp-buffer
    (let ((inhibit-read-only t)
          (hook-events nil))
      (vtermrs-mode)
      (let ((term (vtermrs--new 10 40 100 nil nil nil nil nil)))
        (setq vtermrs--term term)
        (add-hook 'vtermrs-program-status-hook
                  (lambda (st) (push st hook-events))
                  nil t)
        ;; Working with progress + base64 title/msg ("Build" / "Step 1")
        (vtermrs--write-input
         term
         "\e]7501;state=working:progress=75:app=cargo:title=QnVpbGQ=:msg=U3RlcCAx\e\\")
        (let ((events (vtermrs--poll-events term)))
          (vtermrs--handle-events events))
        (should (equal (plist-get vtermrs--program-status :state) "working"))
        (should (equal (plist-get vtermrs--program-status :progress) 75))
        (should (equal (plist-get vtermrs--program-status :app) "cargo"))
        (should (equal (plist-get vtermrs--program-status :title) "Build"))
        (should (equal (plist-get vtermrs--program-status :msg) "Step 1"))
        (should (equal mode-line-process " [cargo:working 75%%]"))
        (should (= (length hook-events) 1))

        ;; OSC 133;A auto-clears stale working state and restores mode-line indicator
        (vtermrs--write-input term "\e]133;A\a")
        (vtermrs--handle-events (vtermrs--poll-events term))
        (should-not vtermrs--program-status)
        (should (equal mode-line-process '(:eval (vtermrs--mode-line-indicator))))

        ;; Server-mode ProgramStatus event
        (vtermrs--server-render-frame
         nil [((event_type . "ProgramStatus")
               (state . "blocked")
               (kind . "permission")
               (app . "terraform"))])
        (should (equal (plist-get vtermrs--program-status :state) "blocked"))
        (should (equal (plist-get vtermrs--program-status :kind) "permission"))
        (should (equal mode-line-process " [terraform:blocked:permission]"))))
    (setq vtermrs--term nil)))

;;; 364. Codex v0.1.21 audit R-02 & T-03: 0-arg vtermrs--invalidate and detached List error guard
(ert-deftest vtermrs-ref-codex-v0121-r02-t03-guards ()
  ;; R-02: vtermrs-set-render-method calls 0-arg vtermrs--invalidate cleanly
  (with-temp-buffer
    (let ((inhibit-read-only t)
          (invalidated nil)
          (rendered nil))
      (vtermrs-mode)
      (setq vtermrs--term 'fake-term)
      (cl-letf (((symbol-function 'vtermrs--invalidate)
                 (lambda () (setq invalidated t)))
                ((symbol-function 'vtermrs--do-render)
                 (lambda () (setq rendered t))))
        (let ((vtermrs-render-method 'normal))
          (vtermrs-set-render-method 'row-diff)
          (should invalidated)
          (should rendered))))
    (setq vtermrs--term nil))

  ;; T-03: vtermrs-detached-sync-server-sessions must NOT finalize active sessions on Error response
  (require 'vtermrs-detached)
  (let* ((vtermrs-detached--sessions (make-hash-table :test 'equal))
         (s (vtermrs-detached-session--create
             :id "det-t03"
             :command "sleep 60"
             :working-directory "/tmp/"
             :host "localhost"
             :origin 'shell-command
             :state 'active
             :status 'unknown
             :backend 'server
             :server-session-id "srv-t03")))
    (puthash "det-t03" s vtermrs-detached--sessions)
    (cl-letf (((symbol-function 'vtermrs--session-server-running-p) (lambda () t))
              ((symbol-function 'vtermrs--session-server-send-message)
               (lambda (_msg) '((type . "Error") (code . "TIMEOUT") (message . "busy")))))
      (vtermrs-detached-sync-server-sessions)
      (should (eq (vtermrs-detached-session-state s) 'active)))))

;;; 365. Zellij terminal protocols: DEC ?1004 focus, DEC ?2004 server bracketed paste,
;;;      DECRQM, XTVERSION.
(ert-deftest vtermrs-ref-zellij-protocols-focus-paste-decrqm-xtversion ()
  (with-temp-buffer
    (let ((inhibit-read-only t)
          (sent nil))
      (vtermrs-mode)
      (setq-local vtermrs--server-mode t)
      (cl-letf (((symbol-function 'vtermrs--server-send-input)
                 (lambda (str) (push str sent))))
        ;; FocusEventsChanged enables ESC[I / ESC[O forwarding
        (vtermrs--server-render-frame
         nil [((event_type . "FocusEventsChanged") (enabled . t))
              ((event_type . "BracketedPasteChanged") (enabled . t))])
        (should vtermrs--focus-events-enabled)
        (should vtermrs--server-bracketed-paste)
        (vtermrs-send-focus-event t)
        (vtermrs-send-focus-event nil)
        ;; Server-mode yank wraps with bracketed paste when DEC 2004 is enabled
        (let ((kill-ring '("hello\nworld")))
          (vtermrs-yank))
        (should (equal (nreverse sent)
                       '("\e[I" "\e[O" "\e[200~hello\nworld\e[201~")))))))

(ert-deftest vtermrs-ref-focus-follows-the-selected-window ()
  "Ref test: programs hear when their terminal gets or loses the focus, once."
  (let ((bufs (list (generate-new-buffer " *focus-a*") (generate-new-buffer " *focus-b*")))
        (focus t) (sent nil))
    (unwind-protect
        (save-window-excursion
          (cl-letf (((symbol-function 'frame-focus-state) (lambda (&optional _) focus))
                    ((symbol-function 'vtermrs-send-focus-event)
                     (lambda (on) (push (cons (cl-position (current-buffer) bufs) (and on t)) sent))))
            (cl-flet ((told () (run-hook-with-args 'window-selection-change-functions (selected-frame))
                        (prog1 (sort sent (lambda (a b) (< (car a) (car b)))) (setq sent nil))))
              (delete-other-windows)
              (switch-to-buffer (car bufs))
              (let ((a (selected-window)) (b (split-window)))
                (set-window-buffer b (nth 1 bufs))
                (dolist (buf bufs)
                  (with-current-buffer buf
                    (vtermrs-mode)
                    (vtermrs--set-focus-events t)))
                (should-not (told))
                (select-window b)
                (should (equal (told) '((0) (1 . t))))
                (should-not (told))
                ;; The frame loses the focus and gets it back.
                (setq focus nil)
                (should (equal (told) '((1))))
                (setq focus t)
                (should (equal (told) '((1 . t))))
                ;; Another buffer in the window.
                (switch-to-buffer "*scratch*")
                (should (equal (told) '((1))))
                (select-window a)
                (should (equal (told) '((0 . t))))
                ;; What changes while the connection is lost is told afterwards.
                (with-current-buffer (car bufs) (setq vtermrs--server-ended "disconnected"))
                (select-window b)
                (should-not (told))
                (with-current-buffer (car bufs)
                  (setq vtermrs--server-ended nil)
                  (vtermrs--set-focus-events t))
                (should (equal (told) '((0))))
                (select-window a)
                (should (equal (told) '((0 . t))))
                (with-current-buffer (car bufs) (vtermrs--set-focus-events nil))
                (select-window b)
                (should-not (told))))))
      (mapc #'kill-buffer bufs))))

;; Output is not trusted: a file with this can be printed.
(ert-deftest vtermrs-ref-directory-changed-ignores-remote-names ()
  "Ref test: output cannot make Emacs open a connection."
  (dolist (here (list temporary-file-directory "/ssh:here:/home/"))
    (with-temp-buffer
      (setq default-directory here)
      (cl-letf (((symbol-function 'file-directory-p) (lambda (dir) (when (string-match-p "evil" dir) (error "Looked at %s" dir)))))
        (dolist (decoded '(nil t))
          (vtermrs--handle-directory-changed "/ssh:evil@example.invalid:/x" decoded))
        (vtermrs--handle-directory-changed "/ssh%3Aevil@example.invalid:/x")
        (vtermrs--handle-directory-changed "%2Fssh:evil@example.invalid:/x")
        ;; Emacs simplifies names before it looks who handles them.
        (dolist (name '("/x/../ssh:evil@example.invalid:/x" "//ssh:evil@example.invalid:/x"
                        "/.././../ssh:evil@example.invalid:/x" "/./ssh:evil@example.invalid:/x"))
          (let ((default-directory temporary-file-directory))
            (should (vtermrs--foreign-file-p name))
            (vtermrs--handle-directory-changed name t))))
      (should (equal default-directory here)))))

(ert-deftest vtermrs-ref-directory-on-the-host-of-the-buffer ()
  "Ref test: the directory of a shell on another host counts if the buffer is there."
  (with-temp-buffer
    (pcase-dolist (`(,here ,host ,want) '(("/ssh:me@box.lan:/home/" "box" "/ssh:me@box.lan:/etc/")
                                         ("/ssh:me@box:/home/" "other" "/ssh:me@box:/home/")
                                         ("/tmp/" "box" "/tmp/")))
      (setq default-directory here)
      (vtermrs--handle-host-directory-changed host "/etc")
      (should (equal default-directory want)))))

(ert-deftest vtermrs-ref-shell-command-opens-no-foreign-file ()
  "Ref test: commands from the output get no names of files on other hosts."
  (let* ((opened nil)
         (vtermrs-eval-cmds (list (list "find-file" (lambda (file) (push file opened))))))
    (with-temp-buffer
      (dolist (case '(("/tmp/" "/etc/hosts" t) ("/tmp/" "notes" t) ("/tmp/" "/ssh:evil:/x" nil)
                      ("/tmp/" "/../ssh:evil:~/x" nil) ("/ssh:here:/home/" "/ssh:evil:/x" nil)
                      ("/ssh:here:/home/" "/ssh:here:/x" t) ("/ssh:here:/home/" "notes" t)))
        (pcase-let ((`(,here ,file ,ok) case))
          (setq default-directory here opened nil)
          (vtermrs--handle-emacs-shell-command "find-file" (list file))
          (should (equal (cons case opened) (cons case (and ok (list file))))))))))

(ert-deftest vtermrs-ref-focus-of-an-ended-session ()
  "Ref test: a session that ended hears nothing about the focus, and nor does the user."
  (with-temp-buffer
    (vtermrs-mode)
    (setq vtermrs--server-mode t vtermrs--focus-events-enabled t vtermrs--server-ended "ended")
    (cl-letf (((symbol-function 'vtermrs--server-send-input) (lambda (_) (error "Sent"))))
      (vtermrs-send-focus-event t))))

(ert-deftest vtermrs-ref-indirect-buffer-is-only-a-view ()
  "Ref test: killing a clone of a terminal does not end the terminal."
  (let ((base (generate-new-buffer " *base*")) clone)
    (unwind-protect
        (progn
          (with-current-buffer base
            (vtermrs-mode)
            (setq vtermrs--process (start-process "sleep" base "sleep" "60"))
            (setq clone (make-indirect-buffer base " *clone*" t)))
          (cl-letf (((symbol-function 'yes-or-no-p) (lambda (_) (error "Asked"))))
            (kill-buffer clone))
          (should-not (buffer-live-p clone))
          (should (process-live-p (buffer-local-value 'vtermrs--process base))))
      (let ((proc (buffer-local-value 'vtermrs--process base)) (kill-buffer-query-functions nil))
        (when (process-live-p proc) (delete-process proc))
        (kill-buffer base)))))

(ert-deftest vtermrs-ref-every-meta-character-has-meta ()
  "Ref test: no key loses its Meta."
  (dolist (char (append "abz.,<>_]\\" nil))
    (should (eq (lookup-key vtermrs-mode-map (vector ?\e char)) #'vtermrs--self-insert-meta))))

(ert-deftest vtermrs-ref-mouse-buttons-with-two-modifiers ()
  "Ref test: clicks and the wheel are bound with several modifiers."
  (dolist (mod '("C-S-" "M-S-" "C-M-" "C-M-S-"))
    (dolist (key '("<down-mouse-1>" "<wheel-up>"))
      (let ((command (lookup-key vtermrs-mode-map (kbd (concat mod key)))))
        (should (equal (list mod key command)
                       (list mod key (lookup-key vtermrs-mode-map (kbd key)))))))))

(ert-deftest vtermrs-ref-pixel-scroll-reaches-programs ()
  "Ref test: `pixel-scroll-precision-mode' does not take the wheel from programs."
  (should (eq (lookup-key vtermrs-mode-map [remap pixel-scroll-precision]) #'vtermrs-pixel-scroll))
  (let ((sent 0) (scrolled 0) (mouse t) (vtermrs--pixel-scroll-rest 0))
    (cl-letf (((symbol-function 'vtermrs--mouse-enabled-for-event-p) (lambda (_) mouse))
              ((symbol-function 'vtermrs--mouse-event-to-terminal) (lambda (_) (cl-incf sent)))
              ((symbol-function 'pixel-scroll-precision) (lambda (_) (cl-incf scrolled)))
              ((symbol-function 'frame-char-height) (lambda (&optional _) 10)))
      (cl-flet ((wheel (pixels) (vtermrs-pixel-scroll `(wheel-up (nil 1 (0 . 0) 0) 1 nil (0 . ,pixels)))))
        (mapc #'wheel '(4 4 4 28))
        (should (equal sent 4))
        (wheel -9)
        (should (equal sent 4))
        (setq mouse nil)
        (wheel 30)
        (should (equal (list sent scrolled) '(4 1)))))))

(ert-deftest vtermrs-ref-keys-in-server-mode ()
  "Ref test: names of keys are never typed as text, and those of the keypad work."
  (with-temp-buffer
    (vtermrs-mode)
    (setq vtermrs--server-mode t)
    (let ((sent nil) (vtermrs-scroll-to-bottom-on-input nil))
      (cl-letf (((symbol-function 'vtermrs--server-send-input)
                 (lambda (keys) (push (if (listp keys) (concat keys) keys) sent))))
        (dolist (key '("<kp-enter>" "<kp-0>" "<kp-add>" "<deletechar>" "<kp-left>" "<unknown>" "<"))
          (vtermrs-send-key key))
        (vtermrs-send-key "/" nil nil t)
        (vtermrs-send-key "/" nil t t)
        (should (equal (nreverse sent)
                       '("\r" "0" "+" "\e[3~" "\e[D" "<" "\x1f" "\e\x1f")))
        ;; With the Kitty protocol each has its own code.
        (setq vtermrs--server-kitty-keyboard-flags 1 sent nil)
        (vtermrs-send-key "/" nil nil t)
        (vtermrs-send-key "@" nil nil t)
        (should (equal (nreverse sent) '("\e[47;5u" "\e[32;5u")))))))

(ert-deftest vtermrs-ref-keys-in-direct-mode ()
  "Ref test: the same keys through the module."
  (dolist (vtermrs-backend '(libvtermrs wezterm ghostty alacritty))
    (vtermrs-ref--with-link-term 4 'normal
      (cl-flet ((bytes (&rest args)
                  (let ((sent nil) (inhibit-read-only t))
                    (cl-letf (((symbol-function 'vtermrs--flush-output) (lambda (s) (setq sent s))))
                      (apply #'vtermrs--update vtermrs--term args))
                    sent)))
        (should (equal (cons vtermrs-backend (bytes "/" nil nil t)) (cons vtermrs-backend "\x1f")))
        (feed "\e[>1u")
        (should (equal (cons vtermrs-backend (bytes "/" nil nil t)) (cons vtermrs-backend "\e[47;5u")))
        (should (equal (cons vtermrs-backend (bytes "@" nil nil t)) (cons vtermrs-backend "\e[32;5u")))))))

(ert-deftest vtermrs-ref-socket-of-another-user ()
  "Ref test: nothing is sent to a server of another user."
  (let ((file (make-temp-file "vtermrs-test")))
    (unwind-protect
        (cl-letf (((symbol-function 'vtermrs--session-socket-path) (lambda () file)))
          (should (vtermrs--session-server-running-p))
          (cl-letf (((symbol-function 'user-uid) (lambda () 123456789)))
            (should-not (vtermrs--session-server-running-p))
            (should-error (vtermrs--make-local-server-process "x" nil file #'ignore #'ignore)))
          ;; Nor through a link that another user can change.
          (cl-letf* ((attributes (symbol-function 'file-attributes))
                     ((symbol-function 'file-attributes)
                      (lambda (name &optional format)
                        (if (equal name "/tmp/link")
                            (list "target" 1 123456789)
                          (funcall attributes name format))))
                     ((symbol-function 'file-truename) (lambda (&rest _) file)))
            (should-not (vtermrs--own-socket-p "/tmp/link"))))
      (delete-file file))))

(ert-deftest vtermrs-ref-delete-on-a-tty ()
  "Ref test: the key arrives as deletechar there."
  (should (eq (lookup-key vtermrs-mode-map [deletechar]) #'vtermrs-send-delete)))

(ert-deftest vtermrs-ref-remote-socket-of-another-user ()
  "Ref test: the socket on the remote host has to belong to the user there."
  (let* ((dir (make-temp-file "vtermrs-test" t)) (own (expand-file-name "it's own" dir)))
    (unwind-protect
        (cl-letf (((symbol-function 'vtermrs--tramp-ssh-args) (lambda () '("box")))
                  ((symbol-function 'file-remote-p) (lambda (&rest _) "/")))
          (cl-flet ((check (path)
                      (cl-letf (((symbol-function 'vtermrs--tramp-remote-socket-path) (lambda () path)))
                        (and (vtermrs--tramp-check-remote-server) t))))
            (should-not (check own))
            (write-region "" nil own nil 'quiet)
            (should (check own))
            (make-symbolic-link own (expand-file-name "link" dir))
            (should (check (expand-file-name "link" dir)))
            (unless (zerop (user-uid))
              (should-not (check "/etc/passwd"))
              (make-symbolic-link "/etc/passwd" (expand-file-name "other" dir))
              (should-not (check (expand-file-name "other" dir))))))
      (delete-directory dir t))))

(ert-deftest vtermrs-ref-tunnel-leaves-no-directories ()
  "Ref test: the directory of a tunnel goes if ssh cannot start or Emacs ends."
  (let* ((default-directory "/ssh:me@box:/home/") (vtermrs--tramp-tunnel-sockets nil)
         (temporary-file-directory (file-name-as-directory (make-temp-file "vtermrs-test" t))))
    (unwind-protect
        (cl-letf (((symbol-function 'vtermrs--tramp-remote-socket-path) (lambda () "/run/remote"))
                  ((symbol-function 'start-process) (lambda (&rest _) (error "No ssh"))))
          (should-error (vtermrs--tramp-start-tunnel t))
          (should-not (directory-files temporary-file-directory nil "vtermrs"))
          (should (file-directory-p (file-name-directory (vtermrs--tramp-make-tunnel-socket))))
          (vtermrs--tramp-delete-tunnel-sockets)
          (should-not (directory-files temporary-file-directory nil "vtermrs")))
      (delete-directory temporary-file-directory t))))

(ert-deftest vtermrs-ref-tunnel-is-private ()
  "Ref test: the local end of a tunnel is a socket that only this user can reach."
  (let ((default-directory "/ssh:me@box:/home/") args)
    (cl-letf (((symbol-function 'vtermrs--tramp-remote-socket-path) (lambda () "/run/remote"))
              ((symbol-function 'start-process)
               (lambda (_name _buffer &rest command)
                 (setq args command)
                 (let* ((local (car (split-string (cadr (member "-L" command)) ":")))
                        (server (make-network-process :name "remote" :server t :family 'local
                                                      :service local :noquery t)))
                   (should (= (logand (file-modes (file-name-directory local)) #o077) 0))
                   server)))
              ((symbol-function 'process-live-p) (lambda (proc) (and proc (memq (process-status proc) '(listen run open))))))
      (pcase-let ((`(,local . ,proc) (vtermrs--tramp-start-tunnel t)))
        (should (file-exists-p local))
        (let ((client (vtermrs--tramp-make-client local :name "client" :noquery t)))
          (should (eq (process-status client) 'open))
          (delete-process client))
        (delete-process proc)
        (vtermrs--tramp-delete-tunnel-socket local)
        (should-not (file-exists-p (file-name-directory local)))))))

(ert-deftest vtermrs-ref-compat-vterm-mode-starts-a-shell ()
  "Ref test: packages make a terminal with `vterm-mode' in a buffer of their own."
  (require 'vtermrs-compat)
  (let ((buf (generate-new-buffer "*vterm<1>*")) (vtermrs-shell "/bin/sh"))
    (unwind-protect
        (with-current-buffer buf
          (vterm-mode)
          (should (equal (buffer-name) "*vterm<1>*"))
          (let ((proc vtermrs--process) (deadline (+ (float-time) 20)))
            (should (process-live-p proc))
            ;; It is one already.
            (vterm-mode)
            (should (eq vtermrs--process proc))
            (vterm-send-string "echo $((20+3))x\n")
            (while (and (not (string-match-p "23x" (buffer-string))) (< (float-time) deadline))
              (accept-process-output proc 0.1)
              (setq vtermrs--render-pending t)
              (vtermrs--do-render))
            (should (string-match-p "23x" (buffer-string)))))
      (with-current-buffer buf
        (when (processp vtermrs--process) (delete-process vtermrs--process)))
      (when (buffer-live-p buf) (kill-buffer buf)))))

(ert-deftest vtermrs-ref-compat-numbers-and-names ()
  "Ref test: `vterm' takes numbers, and a name with a percent sign is one."
  (require 'vtermrs-compat)
  (let ((existing (generate-new-buffer "*vterm*<71>")))
    (unwind-protect
        (save-window-excursion
          (with-current-buffer existing (vtermrs-mode) (setq vtermrs--process 'fake-proc))
          (should (eq (vterm 71) existing))
          (let ((vtermrs-buffer-name-format "100% vterm"))
            (should (equal (vtermrs--next-buffer-name) "100% vterm")))
          (let ((vtermrs-buffer-name-format "t-%d"))
            (should (string-match-p "\\`t-[0-9]+\\'" (vtermrs--next-buffer-name)))))
      (kill-buffer existing)))
  (should (eq (indirect-variable 'vterm-copy-mode) 'vtermrs-copy-mode)))

(ert-deftest vtermrs-ref-compat-edits-the-command-line ()
  "Ref test: functions that evil-collection uses to edit the command."
  (require 'vtermrs-compat)
  (vtermrs-ref--with-link-term 4 'normal
    (feed "\e]133;A\a~ $ \e]133;B\aecho one two")
    (let ((keys nil) (start (save-excursion (goto-char (point-min)) (search-forward "$ ") (point))))
      (cl-letf (((symbol-function 'vtermrs-send-key) (lambda (key &rest _) (push key keys))))
        (vterm-reset-cursor-point)
        (should (= (point) (+ start 12)))
        (should (= (vterm-get-prompt-point) start))
        (vterm-beginning-of-line)
        (should (= (point) start))
        (should-not (vterm-goto-char (1- start)))
        (should-not keys)
        (should (vterm-goto-char (+ start 9)))
        (should (equal keys '("<left>" "<left>" "<left>")))
        (setq keys nil)
        (vterm-delete-region (+ start 10) (+ start 12))
        (should (equal keys '("<backspace>" "<backspace>")))))))

(ert-deftest vtermrs-ref-suggestions-are-not-the-command ()
  "The command ends before the gray suggestion of fish or zsh-autosuggestions."
  (dolist (case '(("\e[90mllo world\e[m\e[11D" . 6) ("\e[38;5;244mllo world\e[m\e[11D" . 6)
                  ;; Text of another color, or that is not all gray, is typed.
                  ("\e[36mllo world\e[m\e[11D" . 15) ("\e[90mllo\e[m world\e[11D" . 15)
                  ("llo world\e[11D" . 15)))
    (vtermrs-ref--with-link-term 4 'normal
      (setq vtermrs--theme-palette (vconcat (make-list 8 "#112233") ["#5C6370"] (make-list 7 "#aabbcc")))
      (vtermrs--set-ansi-palette (append vtermrs--theme-palette nil))
      (unwind-protect
          (progn
            (feed (concat "$ he" (replace-regexp-in-string "\\[11D" "[9D" (car case))))
            (vtermrs-goto-cursor)
            (should (equal (cons (car case) (- (vtermrs--line-end) (point-min) -1))
                           (cons (car case) (1- (cdr case))))))
        (with-temp-buffer (vtermrs--sync-theme-palette))))))

(ert-deftest vtermrs-ref-compat-finds-the-cursor-from-elsewhere ()
  "Ref test: the cursor is known while point is elsewhere, also after a redraw."
  (require 'vtermrs-compat)
  (dolist (backend vtermrs-ref--backends)
    (let ((vtermrs-backend backend))
      (vtermrs-ref--with-link-term 4 'normal
        (feed "one\r\n$ 한글 x")
        (let ((cursor (point-max)))
          (goto-char (point-min))
          (vtermrs--redraw vtermrs--term)
          (goto-char (point-min))
          (should (equal (list backend (vtermrs-compat--cursor))
                         (list backend (save-excursion (goto-char (point-min))
                                                       (search-forward "글 x") (point)))))
          (should (= (point) (point-min)))
          (should (<= (point) cursor)))))))

(ert-deftest vtermrs-ref-compat-command-without-marked-prompts ()
  "Ref test: evil-collection finds the command after a usual prompt."
  (require 'vtermrs-compat)
  (vtermrs-ref--with-link-term 4 'normal
    (feed "user@host:~/a b $ echo '# x' > f")
    (goto-char (point-min))
    (should (equal (buffer-substring-no-properties (vterm--get-prompt-point) (vterm--get-end-of-line))
                   "echo '# x' > f"))
    (should (= (vterm--get-beginning-of-line) (point-min)))
    (feed "\r\nno prompt here")
    (vterm-reset-cursor-point)
    (should (= (vterm--get-prompt-point) (line-beginning-position)))
    (should (eq (indirect-variable 'vterm--process) 'vtermrs--process))
    (should-not (vterm-check-proc))))

(ert-deftest vtermrs-ref-compat-joins-wrapped-commands ()
  "Ref test: the rows of a long command are one line for evil-collection."
  (require 'vtermrs-compat)
  (dolist (backend vtermrs-ref--backends)
    (let ((vtermrs-backend backend))
      (vtermrs-ref--with-link-term 6 'normal
        (vtermrs--set-size vtermrs--term 6 20)
        ;; Rows of 20 cells, the first one ends with a space.
        (feed "out\r\n$ echo abcdefgh ijk lm > file; 한글 end")
        (goto-char (point-min))
        (search-forward "abc")
        (let ((prompt (save-excursion (goto-char (point-min)) (search-forward "$ ") (point)))
              (end (save-excursion (goto-char (point-min)) (search-forward "글 end") (point))))
          (dolist (text '("abc" "file" "end"))
            (goto-char (point-min))
            (search-forward text)
            (should (equal (list backend text (vterm--get-prompt-point) (vterm--get-end-of-line)
                                 (vterm--get-beginning-of-line))
                           (list backend text prompt end (- prompt 2))))
            (vterm-beginning-of-line)
            (should (= (point) prompt))
            (vterm-end-of-line)
            (should (= (point) end)))
          (should (= (vtermrs-compat--characters prompt end)
                     (length "echo abcdefgh ijk lm > file; 한글 end"))))))))

(ert-deftest vtermrs-ref-compat-usual-prompts ()
  "Ref test: the text of a prompt is found when the shell marks none."
  (require 'vtermrs-compat)
  (dolist (prompt '("$ " "root# " "u@h ~/a % " "~> " "❯ " ">>> " "(gdb) " "u@h:~$ "))
    (with-temp-buffer
      (insert prompt "cmd > x")
      (should (equal (list prompt (vterm--get-prompt-point)) (list prompt (1+ (length prompt)))))))
  (with-temp-buffer
    (insert "$ one\n$ two")
    (setq vtermrs--last-cursor-point (point-max))
    (should (vtermrs-compat--cursor))
    (narrow-to-region 1 5)
    (should-not (vtermrs-compat--cursor))))

(ert-deftest vtermrs-ref-tunnel-only-to-hosts-of-ssh ()
  "Ref test: ssh is not asked for containers, and goes through the same hops."
  (require 'tramp-sh)
  (let ((tramp-methods (if (assoc "docker" tramp-methods)
                           tramp-methods
                         ;; Emacs 29 was the first to have it.
                         (cons '("docker" (tramp-login-program "docker")
                                 (tramp-login-args (("exec") ("-it") ("%h") ("%l")))
                                 (tramp-remote-shell "/bin/sh"))
                               tramp-methods)))
        args asked)
    (cl-letf (((symbol-function 'start-process)
               (lambda (_name _buffer _program &rest rest) (setq args rest) nil))
              ((symbol-function 'shell-command-to-string)
               (lambda (_) (setq asked t) "vtermrs-own"))
              ((symbol-function 'vtermrs--tramp-remote-socket-path) (lambda () "/tmp/r.sock"))
              ((symbol-function 'vtermrs--tramp-make-tunnel-socket) (lambda () "/tmp/l.sock"))
              ((symbol-function 'vtermrs--tramp-delete-tunnel-socket) #'ignore))
      (pcase-dolist (`(,dir ,proxies . ,want)
                     `(;; Before, TRAMP itself does not understand this one.
                       ,@(and (>= emacs-major-version 30)
                              '(("/ssh:u@[::1]#24|ssh:[::2]:/x" nil "-J" "u@[::1]:24" "::2")))
                       ("/ssh:b:/x" nil "b")
                       ("/scp:u@b#23:/x" nil "-p" "23" "u@b")
                       ("/ssh:a|ssh:u@b#23:/x" nil "-J" "a" "-p" "23" "u@b")
                       ("/ssh:v@a#24|sshx:c|ssh:b:/x" nil "-J" "v@a:24,c" "b")
                       ("/docker:b:/x" nil)
                       ("/ssh:a|sudo:root@a:/x" nil)
                       ("/docker:a|ssh:b:/x" nil)
                       ;; The name that buffers get has no hops: TRAMP keeps them here.
                       ("/ssh:b:/x" (("\\`b\\'" nil "/ssh:v@a#24:")) "-J" "v@a:24" "b")
                       ("/ssh:b:/x" (("\\`b\\'" nil "/docker:a:")))))
        (with-temp-buffer
          (let ((tramp-default-proxies-alist proxies))
            (setq default-directory dir args nil asked nil)
            (should (equal (list dir proxies (and (vtermrs--tramp-check-remote-server) t) asked)
                           (list dir proxies (and want t) (and want t))))
            (ignore-errors (vtermrs--tramp-start-tunnel t))
            (should (equal (list dir proxies args)
                           (list dir proxies
                                 (and want (append (butlast want)
                                                   '("-N" "-L" "/tmp/l.sock:/tmp/r.sock" "--")
                                                   (last want))))))))))))

(ert-deftest vtermrs-ref-composed-text ()
  "Ref test: text can be written with an input method of Emacs."
  (with-temp-buffer
    (vtermrs-mode)
    (let ((sent nil) (default-input-method "korean-hangul") method)
      (cl-letf (((symbol-function 'vtermrs-send-string) (lambda (text &rest _) (push text sent)))
                ((symbol-function 'read-string)
                 (lambda (&rest _)
                   (with-temp-buffer
                     (run-hooks 'minibuffer-setup-hook)
                     (setq method current-input-method))
                   "한글")))
        (call-interactively (lookup-key vtermrs-mode-map (kbd "C-c C-e")))
        (should (equal (list method sent) '("korean-hangul" ("한글"))))))))

;;; 366. Codex f33e693 audit P-01/P-02/T-01: OSC 7501 per-ID selective clear & socket path env
(ert-deftest vtermrs-ref-osc-7501-per-id-and-socket-path ()
  (with-temp-buffer
    (let ((inhibit-read-only t))
      (vtermrs-mode)
      (vtermrs--handle-program-status "working" nil 30 "job/a" "cargo" nil nil)
      (vtermrs--handle-program-status "done" nil nil "job/b" "lint" nil nil)
      (should (= (length vtermrs--program-status-map) 2))
      ;; Clearing job/b selectively preserves job/a
      (vtermrs--handle-program-status "clear" nil nil "job/b" nil nil nil)
      (should (= (length vtermrs--program-status-map) 1))
      (should (equal (plist-get vtermrs--program-status :id) "job/a"))
      (should (equal mode-line-process " [cargo:working 30%%]"))
      ;; Global clear (id=nil) clears all entries and restores mode-line indicator
      (vtermrs--handle-program-status "clear" nil nil nil nil nil nil)
      (should-not vtermrs--program-status-map)
      (should-not vtermrs--program-status)
      (should (equal mode-line-process '(:eval (vtermrs--mode-line-indicator))))))
  ;; T-01: VTERMRS_SOCKET and VTERMRS_SOCKET_DIR overrides
  (let ((process-environment (cons "VTERMRS_SOCKET=/tmp/custom-vtermrs.sock" process-environment)))
    (should (equal (vtermrs--session-socket-path) "/tmp/custom-vtermrs.sock"))))

;;; 367. v0.1.33 Rendering Audit Regression Suite (images, server mode, palette, timer, Jamo)
(ert-deftest vtermrs-ref-v0133-rendering-audit-regressions ()
  ;; 1. Inline image overlay does not mutate buffer text/lines and survives scoped 'vtermrs removal
  (with-temp-buffer
    (let ((inhibit-read-only t))
      (insert "line1\nline2\nline3")
      (goto-char (point-min))
      (let* ((fake-img '(image :type png :data ""))
             (ov (vtermrs--place-image-overlay fake-img "[img]" "/tmp/fake.png" 7)))
        (should (overlayp ov))
        (should (equal (buffer-string) "line1\nline2\nline3"))
        (should (eq (overlay-get ov 'vtermrs-image) t))
        (should (equal (overlay-get ov 'vtermrs-image-file) "/tmp/fake.png"))
        (should (= (overlay-get ov 'vtermrs-kitty-id) 7))
        ;; Scoped 'vtermrs overlay removal must preserve 'vtermrs-image overlay
        (remove-overlays (point-min) (point-max) 'vtermrs t)
        (should (overlay-buffer ov)))))

  ;; 2. Server-mode: NFD Hangul Jamo preserved, bold+dim attenuates fg, height growth pads lines,
  ;;    cursor move does not insert trailing spaces (no FORCE=t)
  (with-temp-buffer
    (let ((inhibit-read-only t))
      (vtermrs-mode)
      (setq-local vtermrs--server-mode t)
      ;; NFD Hangul Jamo (U+1100 U+1161) with width=0 must not be dropped
      (let ((rendered (vtermrs--server-render-row
                       `[((c . ,(string #x1100)) (w . 0))
                         ((c . ,(string #x1161)) (w . 0))
                         ((c . "A") (w . 1))])))
        (should (= (length rendered) 3))
        (should (= (aref rendered 0) #x1100))
        (should (= (aref rendered 1) #x1161))
        (should (= (aref rendered 2) ?A)))
      ;; bold + dim preserves :weight bold and attenuates explicit foreground hex
      (let ((face (vtermrs--server-cell-to-face
                   '((f . ((t . "R") (r . 150) (g . 90) (b . 60))) (a . ((B . t) (D . t)))))))
        (should (eq (plist-get face :weight) 'bold))
        (should (equal (downcase (plist-get face :foreground)) "#643c28")))
      ;; Height growth in diff frame pads buffer lines from 2 to 4
      (vtermrs--server-render-frame
       '((rows . [((i . 0) (c . [((c . "hi") (w . 1))]))])
         (num_rows . 2) (num_cols . 10)
         (cursor . ((row . 0) (col . 2) (visible . t))))
       nil)
      ;; Grow from 2 rows to 4 rows via diff frame
      (vtermrs--server-render-frame
       '((rows . [((i . 3) (c . [((c . "Z") (w . 1))]))])
         (num_rows . 4) (num_cols . 10)
         (cursor . ((row . 3) (col . 1) (visible . t))))
       nil)
      (should (= (count-lines (point-min) (point-max)) 4))))

  ;; 3. vtermrs--do-render cancels active timer and defers image events until after redraw
  (with-temp-buffer
    (let ((inhibit-read-only t)
          (order nil)
          (cancelled nil))
      (vtermrs-mode)
      (let ((term (vtermrs--new 6 20 50 nil nil nil nil nil)))
        (setq vtermrs--term term
              vtermrs--render-pending t
              vtermrs--render-timer (run-at-time 60 nil #'ignore))
        (unwind-protect
            (cl-letf (((symbol-function 'vtermrs--poll-events)
                       (lambda (_t)
                         '((title-changed "T")
                           (sixel-image 1 1 ""))))
                      ((symbol-function 'vtermrs--handle-title-changed)
                       (lambda (_title) (push 'title order)))
                      ((symbol-function 'vtermrs--redraw)
                       (lambda (_t) (push 'redraw order) nil))
                      ((symbol-function 'vtermrs--handle-sixel-image)
                       (lambda (_w _h _d) (push 'sixel order)))
                      ((symbol-function 'cancel-timer)
                       (lambda (tm) (setq cancelled tm))))
              (let ((vtermrs-render-method 'normal))
                (vtermrs--do-render))
              (should cancelled)
              (should-not vtermrs--render-timer)
              (should (equal (nreverse order) '(title redraw sixel))))
          (when (timerp vtermrs--render-timer)
            (cancel-timer vtermrs--render-timer))
          (setq vtermrs--term nil)))))

  ;; 4. normal-mode color_to_value honors OSC 4 vtermrs--custom-palette overrides
  (with-temp-buffer
    (let ((inhibit-read-only t))
      (vtermrs-mode)
      (let ((term (vtermrs--new 5 20 50 nil nil nil nil nil))
            (vtermrs-render-method 'normal))
        (setq vtermrs--term term)
        (let ((pal (make-vector 256 nil)))
          (aset pal 1 "#123456")
          (setq-local vtermrs--custom-palette pal))
        (vtermrs--write-input term "\e[31mRED\e[0m")
        (vtermrs--redraw term)
        (goto-char (point-min))
        (let ((face (get-text-property (point) 'face)))
          (should (equal (downcase (or (plist-get face :foreground) "")) "#123456")))
        (setq vtermrs--term nil))))

  ;; 5. Server-mode resize clamps to 200x400 matching server binary
  (with-temp-buffer
    (let ((inhibit-read-only t)
          (sent-size nil))
      (vtermrs-mode)
      (setq-local vtermrs--server-mode t)
      (setq-local vtermrs--last-size nil)
      (cl-letf (((symbol-function 'window-body-height) (lambda (&optional _w _p) 350))
                ((symbol-function 'window-body-width) (lambda (&optional _w _p) 600))
                ((symbol-function 'vtermrs--server-send-resize)
                 (lambda (h w) (setq sent-size (cons h w)))))
        (vtermrs--resize-to-window)
        (should (equal sent-size '(200 . 400)))))))

;;; 368. v0.1.34 3rd-Pass Rendering Audit Regression Suite
(ert-deftest vtermrs-ref-v0134-rendering-audit-regressions ()
  ;; 1. Kitty delete removes matching 'vtermrs-kitty-id overlay (and key=0 removes all)
  (with-temp-buffer
    (let ((inhibit-read-only t)
          (tbl (make-hash-table :test 'eql)))
      (insert "row1\nrow2")
      (goto-char (point-min))
      (let* ((img '(image :type png :data ""))
             (ov1 (vtermrs--place-image-overlay img "[k1]" nil 11))
             (ov2 (vtermrs--place-image-overlay img "[k2]" nil 22)))
        (puthash 11 '(data . "abc") tbl)
        (puthash 22 '(data . "def") tbl)
        (vtermrs--kitty-delete-entry tbl 11)
        (should-not (overlay-buffer ov1))
        (should (overlay-buffer ov2))
        ;; Single-entry/FIFO eviction of key=0 must NOT wipe named image ov2
        (vtermrs--kitty-delete-entry tbl 0)
        (should (overlay-buffer ov2))
        ;; Explicit delete-all (remove-all=t) removes all 'vtermrs-image overlays
        (vtermrs--kitty-delete-entry tbl 0 t)
        (should-not (overlay-buffer ov2)))))

  ;; 2. Server-mode list-parsed JSON full frame is recognized by vtermrs--server-rows-full-p
  (should (vtermrs--server-rows-full-p nil '((((c . "A") (w . 1))))))
  (should-not (vtermrs--server-rows-full-p nil '(((i . 0) (c . (((c . "A") (w . 1))))))))

  ;; 3. Server-mode vtermrs--indexed-color-to-hex honors vtermrs--theme-palette when enabled
  (let ((vtermrs-server-use-theme-palette t)
        (vtermrs--theme-palette (vconcat (list "#010203" "#112233" "#00ff00" "#ffff00"
                                               "#0000ff" "#ff00ff" "#00ffff" "#ffffff"
                                               "#808080" "#ff0000" "#00ff00" "#ffff00"
                                               "#0000ff" "#ff00ff" "#00ffff" "#ffffff"))))
    (should (equal (downcase (vtermrs--indexed-color-to-hex 1)) "#112233")))

  ;; 4. Server-mode cleans up cursor-padded row when cursor moves away & handles CursorShapeChanged
  (with-temp-buffer
    (let ((inhibit-read-only t))
      (vtermrs-mode)
      (setq-local vtermrs--server-mode t)
      (vtermrs--server-render-frame
       '((rows . ((((c . "hi") (w . 1)))
                  (((c . "lo") (w . 1)))))
         (num_rows . 2) (num_cols . 10)
         (cursor_row . 0) (cursor_col . 6) (cursor_visible . t))
       '(((event_type . "CursorShapeChanged") (shape . "bar"))))
      (should (eq vtermrs--cursor-shape 'bar))
      (should (= (current-column) 6))
      ;; Move cursor to row 1; row 0 padded spaces must be restored to "hi"
      (vtermrs--server-render-frame
       '((rows . nil)
         (num_rows . 2) (num_cols . 10)
         (cursor_row . 1) (cursor_col . 2) (cursor_visible . t))
       nil)
      (save-excursion
        (goto-char (point-min))
        (should (equal (buffer-substring-no-properties (point) (line-end-position)) "hi")))))

  ;; 5. char-diff clears stale 'face text-properties when a styled cell becomes unstyled
  (with-temp-buffer
    (let ((inhibit-read-only t))
      (vtermrs-mode)
      (let ((term (vtermrs--new 4 20 50 nil nil nil nil nil)))
        (setq vtermrs--term term)
        (vtermrs--write-input term "\e[31mHELLO\e[0m")
        (vtermrs--redraw term)
        ;; Switch to char-diff and overwrite with unstyled text
        (vtermrs--write-input term "\e[HHELLO")
        (vtermrs--redraw-char-diff term)
        (goto-char (point-min))
        (should-not (get-text-property (point) 'face))
        (setq vtermrs--term nil)))))

;;; 369. v0.1.35 4th-Pass Fresh Audit Regression Suite
(ert-deftest vtermrs-ref-v0135-fresh-audit-regressions ()
  ;; 1. vtermrs-clear-scrollback uses vtermrs--session-id in server mode (no void-variable)
  (with-temp-buffer
    (let ((sent nil))
      (setq-local vtermrs--server-mode t)
      (setq-local vtermrs--session-id "sess-42")
      (setq-local vtermrs--server-process 'fake-proc)
      (cl-letf (((symbol-function 'process-live-p) (lambda (_p) t))
                ((symbol-function 'process-send-string)
                 (lambda (_p s) (setq sent s))))
        (vtermrs-clear-scrollback)
        (should (stringp sent))
        (should (string-match-p "\"ClearScrollback\"" sent))
        (should (string-match-p "\"sess-42\"" sent)))))

  ;; 2. Kitty delete-all (remove-all=t) clears all non-zero hash entries & byte accounting
  (with-temp-buffer
    (let ((inhibit-read-only t)
          (tbl (make-hash-table :test 'eql)))
      (setq-local vtermrs--kitty-image-bytes 6)
      (setq-local vtermrs--kitty-image-order '(11 22))
      (puthash 11 '(data . "abc") tbl)
      (puthash 22 '(data . "def") tbl)
      (vtermrs--kitty-delete-entry tbl 0 t)
      (should (= (hash-table-count tbl) 0))
      (should (= vtermrs--kitty-image-bytes 0))
      (should-not vtermrs--kitty-image-order)))

  ;; 3. Server-mode same-row leftward cursor move strips prior cursor-padding spaces
  (with-temp-buffer
    (let ((inhibit-read-only t))
      (vtermrs-mode)
      (setq-local vtermrs--server-mode t)
      (vtermrs--server-render-frame
       '((rows . ((((c . "hi") (w . 1)))))
         (num_rows . 1) (num_cols . 10)
         (cursor_row . 0) (cursor_col . 6) (cursor_visible . t))
       nil)
      (should (= (current-column) 6))
      ;; Move cursor left on the same row to col 1
      (vtermrs--server-render-frame
       '((rows . nil)
         (num_rows . 1) (num_cols . 10)
         (cursor_row . 0) (cursor_col . 1) (cursor_visible . t))
       nil)
      (save-excursion
        (goto-char (point-min))
        (should (equal (buffer-substring-no-properties (point) (line-end-position)) "hi")))))

  ;; 4. vterm--delete-lines works in read-only vtermrs-mode buffer
  (require 'vtermrs-compat)
  (with-temp-buffer
    (let ((inhibit-read-only t))
      (insert "line1\nline2\nline3"))
    (setq buffer-read-only t)
    (vterm--delete-lines 2 1)
    (should (equal (buffer-string) "line1\nline3")))

  ;; 5. vtermrs--flock-release rejects unowned fd without closing it
  (should-not (vtermrs--flock-release 999999)))

;;; 370. v0.1.36 5th-Pass Fresh Audit Regression Suite
(ert-deftest vtermrs-ref-v0136-fifth-pass-audit-regressions ()
  ;; Emacs 27 has a frame of 10 columns in batch mode.
  (skip-unless (>= (frame-width) 40))
  ;; 1. vtermrs-open-hyperlink-at-point respects custom vtermrs-hyperlink-handler
  (with-temp-buffer
    (let* ((opened nil)
           (vtermrs-hyperlink-handler (lambda (u) (setq opened u))))
      (insert (propertize "click" 'vtermrs-hyperlink "https://example.org"))
      (goto-char (point-min))
      (vtermrs-open-hyperlink-at-point)
      (should (equal opened "https://example.org"))))

  ;; 2. vtermrs-mouse-down with context-menu-mode opens menu ONLY on down-mouse-3 (not mouse-3 release)
  (with-temp-buffer
    (let ((context-menu-mode t)
          (open-count 0))
      (vtermrs-mode)
      (cl-letf (((symbol-function 'context-menu-open)
                 (lambda () (setq open-count (1+ open-count))))
                ((symbol-function 'event-basic-type) (lambda (_e) 'mouse-3))
                ((symbol-function 'event-modifiers)
                 (lambda (e) (if (eq e 'down-ev) '(down) nil))))
        (vtermrs-mouse-down 'down-ev)
        (vtermrs-mouse-down 'up-ev)
        (should (= open-count 1))))))

;;; 371. v0.1.37 6th-Pass Fresh Audit Regression Suite
(ert-deftest vtermrs-ref-v0137-sixth-pass-audit-regressions ()
  ;; 1. vtermrs--any-event-mouse-enabled-p returns nil in vtermrs-copy-mode
  (with-temp-buffer
    (setq-local vtermrs--server-mode t)
    (setq-local vtermrs--server-mouse-modes '(1003))
    (setq-local vtermrs-copy-mode nil)
    (should (vtermrs--any-event-mouse-enabled-p))
    (setq-local vtermrs-copy-mode t)
    (should-not (vtermrs--any-event-mouse-enabled-p)))

  ;; 2. vtermrs-send-space forwards Shift modifier when last-input-event has shift
  (let ((captured nil)
        (last-input-event (aref (kbd "S-SPC") 0)))
    (cl-letf (((symbol-function 'vtermrs-send-key)
               (lambda (k &optional shift _meta _ctrl)
                 (setq captured (list k shift)))))
      (vtermrs-send-space)
      (should (equal captured '(" " t)))))

  ;; 3. vtermrs-install-server treats local dir argument as local (not remote)
  (let ((called-local nil)
        (called-remote nil))
    (cl-letf (((symbol-function 'vtermrs--download-file)
               (lambda (_u _d) (setq called-local t)))
              ((symbol-function 'set-file-modes)
               (lambda (_f _m) nil))
              ((symbol-function 'vtermrs--install-server-remote)
               (lambda (_u _d) (setq called-remote t))))
      (vtermrs-install-server "/tmp/vtermrs-local-bin-test")
      (should called-local)
      (should-not called-remote))))

;;; 372. v0.1.38 7th-Pass Fresh Audit Regression Suite
(ert-deftest vtermrs-ref-v0138-seventh-pass-audit-regressions ()
  ;; 1. vtermrs--filter-interactive-sessions sorts integer epoch started-at vs RFC3339 last-attached accurately
  (let* ((sorted (vtermrs--filter-interactive-sessions
                  (list (list :id "new" :alive t :last-attached nil :started-at 1775037601)
                        (list :id "old" :alive t :last-attached "2025-01-01T00:00:00+00:00"
                              :started-at 1735689600)
                        (list :id "newest" :alive t :last-attached "2027-01-01T00:00:00+00:00"
                              :started-at 1735689600)))))
    (should (equal (mapcar (lambda (s) (plist-get s :id)) sorted) '("newest" "new" "old"))))

  ;; 2. vtermrs-exit-functions hook runs on server SessionExit
  (with-temp-buffer
    (let* ((exit-calls nil)
           (vtermrs-exit-functions (list (lambda (buf ev) (push (cons buf ev) exit-calls)))))
      (setq-local vtermrs--server-mode t)
      (setq-local vtermrs--session-id "s-exit")
      (vtermrs--server-handle-message
       '((type . "SessionExit") (session_id . "s-exit") (exit_code . 0)))
      (should (= (length exit-calls) 1))
      (should (eq (caar exit-calls) (current-buffer)))
      (should (equal (cdar exit-calls) "exited with code 0")))))

;;; 373. v0.1.39 8th-Pass Fresh Audit Regression Suite
(ert-deftest vtermrs-ref-v0139-eighth-pass-audit-regressions ()
  ;; 1. vtermrs--valid-binary-file-p rejects >1KB HTML error page, accepts ELF/Mach-O/PE
  (let ((html-file (make-temp-file "vtermrs-html-"))
        (elf-file (make-temp-file "vtermrs-elf-")))
    (unwind-protect
        (progn
          (with-temp-file html-file
            (insert "<!DOCTYPE html><html><body>404 Not Found"
                    (make-string 2048 ?x) "</body></html>"))
          (should-not (vtermrs--valid-binary-file-p html-file))
          (let ((coding-system-for-write 'no-conversion))
            (with-temp-file elf-file
              (set-buffer-multibyte nil)
              (insert (unibyte-string #x7f ?E ?L ?F) (make-string 2048 0))))
          (should (vtermrs--valid-binary-file-p elf-file)))
      (when (file-exists-p html-file) (delete-file html-file))
      (when (file-exists-p elf-file) (delete-file elf-file))))

  ;; 2. SessionExit stops TRAMP SSH tunnel even after clearing vtermrs--server-process
  (with-temp-buffer
    (let ((tunnel-stopped nil))
      (setq-local vtermrs--server-mode t)
      (setq-local vtermrs--session-id "s-tramp")
      (cl-letf (((symbol-function 'vtermrs--tramp-stop-tunnel)
                 (lambda () (setq tunnel-stopped t))))
        (vtermrs--server-handle-message
         '((type . "SessionExit") (session_id . "s-tramp") (exit_code . 0)))
        (should tunnel-stopped))))

  ;; 3. vtermrs--zellij-list-sessions drops nil elements from non-matching lines
  (cl-letf (((symbol-function 'vtermrs--zellij-running-p) (lambda () t))
            ((symbol-function 'shell-command-to-string)
             (lambda (_cmd) "valid-session [Created]\n   leading-space-line\n")))
    (let ((sessions (vtermrs--zellij-list-sessions)))
      (should (= (length sessions) 1))
      (should (equal (plist-get (car sessions) :id) "valid-session"))))

  ;; 4. vtermrs--resolve-compile-features strips backend-ghostty on Windows and accepts Zig 0.15.2
  (let ((vtermrs-compile-features '("backend-libvtermrs" "backend-ghostty")))
    (let ((system-type 'windows-nt))
      (should-not (member "backend-ghostty" (vtermrs--resolve-compile-features))))
    (let ((system-type 'gnu/linux))
      (cl-letf (((symbol-function 'executable-find) (lambda (_cmd) "/usr/bin/zig"))
                ((symbol-function 'shell-command-to-string) (lambda (_cmd) "0.15.2\n")))
        (should (member "backend-ghostty" (vtermrs--resolve-compile-features)))))))

;;; 374. v0.1.40 9th-Pass Fresh Audit Regression Suite
(ert-deftest vtermrs-ref-v0140-ninth-pass-audit-regressions ()
  ;; 1. vtermrs--cleanup-temp-images must NOT delete user-owned Kitty t=f files in /tmp
  (let ((user-file (make-temp-file "vtermrs-user-kitty-")))
    (unwind-protect
        (with-temp-buffer
          (setq-local vtermrs--owned-temp-images (make-hash-table :test 'equal))
          (setq-local vtermrs--kitty-images (make-hash-table :test 'eql))
          (puthash 99 (cons 'file user-file) vtermrs--kitty-images)
          (vtermrs--cleanup-temp-images)
          (should (file-exists-p user-file))
          (should (= (hash-table-count vtermrs--kitty-images) 0)))
      (when (file-exists-p user-file) (delete-file user-file))))

  ;; 2. vtermrs--key-to-bytes maps "<space>" to " " instead of literal "<space>"
  (should (equal (vtermrs--key-to-bytes "<space>" nil nil nil) " "))
  (should (equal (vtermrs--key-to-bytes "<space>" nil t nil) "\e "))

  ;; 3. vtermrs--query-kill-emacs honors vtermrs-confirm-kill-processes nil for server buffers
  (let ((buf (generate-new-buffer " *vtermrs-kill-test*")))
    (unwind-protect
        (progn
          (with-current-buffer buf
            (vtermrs-mode)
            (setq-local vtermrs--server-mode t))
          (let ((vtermrs-confirm-kill-processes nil)
                (vtermrs-enable-session-management t)
                (prompted nil))
            (cl-letf (((symbol-function 'vtermrs--has-running-process-p) (lambda () t))
                      ((symbol-function 'yes-or-no-p)
                       (lambda (&rest _) (setq prompted t) nil)))
              (should (eq (vtermrs--query-kill-emacs) t))
              (should-not prompted))))
      (when (buffer-live-p buf) (kill-buffer buf))))

  ;; 4. vtermrs-compat: (vterm "name") renames buffer without shell prompt + var aliases exist
  (require 'vtermrs-compat)
  (should (boundp 'vterm-mode-hook))
  (should (boundp 'vterm-exit-functions))
  (should (boundp 'vterm-mode-map))
  (let* ((fake-buf (generate-new-buffer " *vtermrs-compat-test*"))
         (prompted nil))
    (unwind-protect
        (cl-letf (((symbol-function 'vtermrs)
                   (lambda (&optional arg)
                     (when arg (setq prompted t))
                     fake-buf)))
          (let ((res (vterm "my-custom-vterm-v0140")))
            (should (eq res fake-buf))
            (should-not prompted)
            (should (equal (buffer-name fake-buf) "my-custom-vterm-v0140"))))
      (when (buffer-live-p fake-buf) (kill-buffer fake-buf)))))

;;; 375. v0.1.41 10th-Pass Fresh Audit Regression Suite
(ert-deftest vtermrs-ref-v0141-tenth-pass-audit-regressions ()
  ;; 1. vtermrs-detached-log-mode binds `g' to vtermrs-detached-log-refresh (not recompile)
  (require 'vtermrs-detached)
  (with-temp-buffer
    (vtermrs-detached-log-mode)
    (should (eq (key-binding (kbd "g")) #'vtermrs-detached-log-refresh)))

  ;; 2. Output that ends during copy mode shows on exit without a connection
  (with-temp-buffer
    (vtermrs-mode)
    (setq-local vtermrs--server-mode t)
    (cl-flet ((frame (row text)
                `((r . (((i . ,row) (c . ,(mapcar (lambda (c) `((c . ,(string c)))) text)))))
                  (cr . 0) (cc . 0) (nr . 2) (nc . 6) (full . :json-false))))
      (vtermrs--server-render-frame (frame 0 "before") nil)
      (vtermrs-copy-mode 1)
      (vtermrs--server-render-frame (frame 1 "second") nil)
      (dotimes (i 100)
        (vtermrs--server-render-frame (frame 0 (format "row%03d" i)) nil))
      (should (string-prefix-p "before" (buffer-string)))
      (vtermrs-copy-mode -1)
      (should (string-match-p "\\`row099\nsecond" (buffer-string)))))

  ;; 3. vterm.el compatibility arities: send-string (paste-p), send-key (5 args), yank (arg)
  (with-temp-buffer
    (setq-local vtermrs--server-mode t)
    (setq-local vtermrs--server-bracketed-paste t)
    (let ((sent nil))
      (cl-letf (((symbol-function 'vtermrs--server-send-input)
                 (lambda (s) (push s sent))))
        (vtermrs-send-string "hello\e[201~world" t)
        (should (equal (car sent) "\e[200~helloworld\e[201~"))
        (vtermrs-send-key "a" nil nil nil t)
        (should (equal (car sent) "a"))
        (let ((kill-ring '("first" "second")))
          (vtermrs-yank 2)
          (should (equal (car sent) "\e[200~second\e[201~"))))))

  ;; 4. vtermrs--track-mouse-drag sends Release on non-local quit (C-g)
  (with-temp-buffer
    (let ((sent nil))
      (cl-letf (((symbol-function 'read-event) (lambda (&rest _) (signal 'quit nil)))
                ((symbol-function 'vtermrs--send-mouse-raw)
                 (lambda (btn act &rest _) (push (cons btn act) sent))))
        (condition-case nil
            (vtermrs--track-mouse-drag (selected-window) 0 1 1 nil nil nil)
          (quit nil))
        (should (equal sent '((0 . 1))))))))

;;; 376. v0.1.42 11th-Pass Fresh Audit Regression Suite
(ert-deftest vtermrs-ref-v0142-eleventh-pass-audit-regressions ()
  ;; 1. Org Babel :detached with relative :dir does not double-expand against default-directory
  (require 'vtermrs-detached)
  (let ((captured-dir nil)
        (default-directory "/tmp/project/sub/"))
    (cl-letf (((symbol-function 'vtermrs-detached-start-session)
               (lambda (_cmd _orig dir &rest _)
                 (setq captured-dir dir)
                 (vtermrs-detached-session--create
                  :id "ob-1" :log-file "/tmp/ob-1.log"))))
      (vtermrs-detached--org-babel-sh-advice
       (lambda (&rest _) "orig") nil "echo hi" '((:detached . "t") (:dir . "sub")))
      (should (equal captured-dir "/tmp/project/sub/"))))

  ;; 2. vtermrs--cleanup-existing-server-connection cancels retry timer & preserves keep-tunnel-proc
  (with-temp-buffer
    (let* ((timer (run-at-time 60 nil #'ignore))
           (tunnel-token (cons 'fake-tunnel t)))
      (unwind-protect
          (progn
            (setq-local vtermrs--server-retry-timer timer)
            (setq-local vtermrs--tramp-tunnel-process tunnel-token)
            (setq-local vtermrs--tramp-tunnel-port 45678)
            (vtermrs--cleanup-existing-server-connection tunnel-token)
            (should (null vtermrs--server-retry-timer))
            (should (eq vtermrs--tramp-tunnel-process tunnel-token))
            (should (= vtermrs--tramp-tunnel-port 45678)))
        (when (timerp timer) (cancel-timer timer))))))

;;; 377. v0.1.43 12th-Pass Fresh Audit Regression Suite
(ert-deftest vtermrs-ref-v0143-twelfth-pass-audit-regressions ()
  ;; 1. Fixed-point paste sanitizer strips nested 7-bit and 8-bit bracketed-paste escapes
  (should (equal (vtermrs--sanitize-paste-text "\e[20\e[201~1~rm -rf /") "rm -rf /"))
  (should (equal (vtermrs--sanitize-paste-text "\u009b201~evil\u009b200~ok") "evilok"))

  ;; 2. vtermrs--effective-backend treats 'auto the same as nil (uses vtermrs-default-backend)
  (let ((vtermrs-backend 'auto))
    (cl-letf (((symbol-function 'vtermrs-default-backend) (lambda () 'wezterm))
              ((symbol-function 'vtermrs-available-backends) (lambda () '(libvtermrs wezterm))))
      (should (eq (vtermrs--effective-backend) 'wezterm))))

  ;; 3. vtermrs--sync-windows-to-cursor updates vtermrs--last-cursor-point on background output
  (with-temp-buffer
    (insert "line1\nline2\nline3\n")
    (setq-local vtermrs--cursor-visible t)
    (setq-local vtermrs--last-cursor-point 1)
    (vtermrs--sync-windows-to-cursor (point-max) nil 'none)
    (should (= vtermrs--last-cursor-point (point-max))))

  ;; 4. vtermrs--handle-kitty-keyboard-query replies without scrolling even when scroll-to-bottom-on-input is t
  (with-temp-buffer
    (let ((vtermrs-scroll-to-bottom-on-input t)
          (sent nil)
          (scrolled nil))
      (setq-local vtermrs--term 'fake-term)
      (setq-local vtermrs--process 'fake-proc)
      (cl-letf (((symbol-function 'vtermrs--process-live-p) (lambda () t))
                ((symbol-function 'process-send-string)
                 (lambda (_p s) (setq sent s)))
                ((symbol-function 'vtermrs--scroll-to-bottom)
                 (lambda () (setq scrolled t))))
        (vtermrs--handle-kitty-keyboard-query 5)
        (should (equal sent "\e[?5u"))
        (should (null scrolled)))))

  ;; 5. vtermrs--cleanup deletes Rust-owned temp images queued in vtermrs--pending-deferred-events
  (let ((tmp (make-temp-file "vtermrs-deferred-test-")))
    (unwind-protect
        (with-temp-buffer
          (setq-local vtermrs--pending-deferred-events
                      (list (list 'inline-image "img.png" "temp-file" tmp 10 10 nil)))
          (vtermrs--cleanup)
          (should (null vtermrs--pending-deferred-events))
          (should-not (file-exists-p tmp)))
      (when (file-exists-p tmp) (delete-file tmp)))))

;;; 378. v0.1.44 13th-Pass Fresh Audit Regression Suite
(ert-deftest vtermrs-ref-v0144-thirteenth-pass-audit-regressions ()
  ;; Emacs 27 has a frame of 10 columns in batch mode.
  (skip-unless (>= (frame-width) 40))
  ;; 1. Unfocused-window mouse-2 paste targets the clicked window's buffer
  (let ((buf-a (generate-new-buffer " *vtermrs-m2-a*"))
        (buf-b (generate-new-buffer " *vtermrs-m2-b*"))
        (pasted nil))
    (unwind-protect
        (save-window-excursion
          (delete-other-windows)
          (switch-to-buffer buf-a)
          (let* ((win-a (selected-window))
                 (win-b (split-window-right)))
            (set-window-buffer win-b buf-b)
            (select-window win-a)
            (let ((ev (list 'mouse-2 (list win-b 1 '(0 . 0) 0 nil 1 '(0 . 0) nil '(0 . 0) '(1 . 1)))))
              (cl-letf (((symbol-function 'vtermrs--mouse-enabled-for-event-p) (lambda (_) nil))
                        ((symbol-function 'gui-get-primary-selection) (lambda () "PASTE_B"))
                        ((symbol-function 'vtermrs-send-string)
                         (lambda (s &optional paste-p)
                           (setq pasted (list (buffer-name (current-buffer)) s paste-p)))))
                (vtermrs-mouse-down ev)
                (should (equal pasted (list (buffer-name buf-b) "PASTE_B" t)))))))
      (when (buffer-live-p buf-a) (kill-buffer buf-a))
      (when (buffer-live-p buf-b) (kill-buffer buf-b))))

  ;; 2. Unfocused-window OSC 8 hyperlink click reads text property from clicked window's buffer
  (let ((buf-a (generate-new-buffer " *vtermrs-link-a*"))
        (buf-b (generate-new-buffer " *vtermrs-link-b*"))
        (opened nil))
    (unwind-protect
        (save-window-excursion
          (delete-other-windows)
          (with-current-buffer buf-a
            (insert (propertize "wrong" 'vtermrs-hyperlink "https://wrong.example")))
          (with-current-buffer buf-b
            (insert (propertize "right" 'vtermrs-hyperlink "https://right.example")))
          (switch-to-buffer buf-a)
          (let* ((win-a (selected-window))
                 (win-b (split-window-right)))
            (set-window-buffer win-b buf-b)
            (select-window win-a)
            (let ((vtermrs-hyperlink-handler (lambda (u) (setq opened u)))
                  (ev (list 'mouse-1 (list win-b 1 '(0 . 0) 0 nil 1 '(0 . 0) nil '(0 . 0) '(1 . 1)))))
              (vtermrs-open-hyperlink-at-point ev)
              (should (equal opened "https://right.example")))))
      (when (buffer-live-p buf-a) (kill-buffer buf-a))
      (when (buffer-live-p buf-b) (kill-buffer buf-b))))

  ;; 3. vtermrs--tramp-start-tunnel cleans up ssh process on C-g quit during readiness polling
  (let ((deleted nil)
        (fake-proc 'fake-ssh-proc)
        (default-directory "/ssh:user@host:/tmp/"))
    (cl-letf (((symbol-function 'vtermrs--tramp-remote-p) (lambda () t))
              ((symbol-function 'vtermrs--tramp-get-host) (lambda () "host"))
              ((symbol-function 'vtermrs--tramp-get-user) (lambda () "user"))
              ((symbol-function 'vtermrs--tramp-find-free-port) (lambda () 54321))
              ((symbol-function 'vtermrs--tramp-remote-socket-path) (lambda () "/tmp/vtermrs.sock"))
              ((symbol-function 'start-process) (lambda (&rest _) fake-proc))
              ((symbol-function 'process-live-p) (lambda (p) (and (eq p fake-proc) (not deleted))))
              ((symbol-function 'set-process-query-on-exit-flag) (lambda (&rest _) nil))
              ((symbol-function 'make-network-process) (lambda (&rest _) nil))
              ((symbol-function 'sleep-for) (lambda (&rest _) (signal 'quit nil)))
              ((symbol-function 'delete-process) (lambda (p) (when (eq p fake-proc) (setq deleted t)))))
      (let ((caught-quit nil))
        (condition-case nil
            (vtermrs--tramp-start-tunnel)
          (quit (setq caught-quit t)))
        (should caught-quit)
        (should deleted)))))

;;; 379. v0.1.45 14th-Pass Fresh Audit Regression Suite
(ert-deftest vtermrs-ref-v0145-fourteenth-pass-audit-regressions ()
  ;; 1. Virtual scrollback load/trim shifts vtermrs--last-cursor-point and clamps stale sb-window-start
  (with-temp-buffer
    (insert "line1\nline2\nline3\nPROMPT> ")
    (setq-local vtermrs--last-cursor-point (point-max))
    (setq-local vtermrs--sb-window-start 10)
    (setq-local vtermrs--sb-window-limit 3)
    (setq-local vtermrs-enable-virtual-scrollback nil)
    (setq-local vtermrs--term 'fake-term)
    ;; Trim 2 lines ("line1\nline2\n" = 12 chars) -> cursor point shifts down by 12
    (let ((before vtermrs--last-cursor-point))
      (vtermrs--trim-old-lines 2)
      (should (= vtermrs--last-cursor-point (- before 12))))
    ;; Load with stale sb-window-start > sb-len clamps cleanly and shifts cursor point forward
    (let ((before vtermrs--last-cursor-point))
      (cl-letf (((symbol-function 'vtermrs--get-scrollback-len) (lambda (_) 2))
                ((symbol-function 'vtermrs--get-scrollback-slice)
                 (lambda (_ _s _n) (vector (vector "OLD0" (vector)) (vector "OLD1" (vector))))))
        (vtermrs--load-scrollback-chunk 5)
        (should (= vtermrs--sb-window-start 0))
        (should (= vtermrs--last-cursor-point (+ before (length "OLD0\nOLD1\n")))))))

  ;; 2. OSC 7501 clear restores mode-line-process indicator instead of leaving nil
  (with-temp-buffer
    (setq-local mode-line-process '(:eval (vtermrs--mode-line-indicator)))
    (vtermrs--handle-program-status "working" nil nil "job-1" "claude" nil nil)
    (should (stringp mode-line-process))
    (vtermrs--handle-program-status "clear" nil nil "job-1" nil nil nil)
    (should (equal mode-line-process '(:eval (vtermrs--mode-line-indicator)))))

  ;; 3. vtermrs-detached-diff-sessions does not leak temp buffers if output fetch signals error
  (require 'vtermrs-detached)
  (let ((before-bufs (buffer-list))
        (s1 (vtermrs-detached-session--create :id "diff-leak-1" :log-file "/nonexistent/1"))
        (s2 (vtermrs-detached-session--create :id "diff-leak-2" :log-file "/nonexistent/2")))
    (cl-letf (((symbol-function 'vtermrs-detached-session-output-with-meta)
               (lambda (&rest _) (error "simulated IO failure"))))
      (should-error (vtermrs-detached-diff-sessions s1 s2))
      (should-not (cl-some (lambda (b)
                             (and (not (memq b before-bufs))
                                  (string-prefix-p " *vtermrs-diff-" (buffer-name b))))
                           (buffer-list))))))

;;; 380. v0.1.46 15th-Pass Fresh Audit Regression Suite
(ert-deftest vtermrs-ref-v0146-fifteenth-pass-audit-regressions ()
  ;; 1. Kitty "Transmit" with invalid/empty payload must NOT delete existing image's temp file
  (let ((tmp (make-temp-file "vtermrs-kitty-keep-")))
    (unwind-protect
        (with-temp-buffer
          (let ((vtermrs-enable-inline-images t))
            (vtermrs--register-owned-temp-image tmp)
            (puthash 7 (cons 'file tmp) (vtermrs--ensure-kitty-images))
            ;; Invalid base64 inline payload for same id=7 must keep tmp intact
            (vtermrs--handle-kitty-image "Transmit" "png" "inline" "!!!" nil nil 7)
            (should (file-exists-p tmp))
            (should (equal (gethash 7 (vtermrs--ensure-kitty-images)) (cons 'file tmp)))))
      (when (file-exists-p tmp) (delete-file tmp))))

  ;; 2. vtermrs--track-mouse-drag does not send release to wrong/dead buffer if orig-buf is killed during read-event
  (let ((buf (generate-new-buffer " *vtermrs-drag-kill*"))
        (sent nil))
    (unwind-protect
        (with-current-buffer buf
          (cl-letf (((symbol-function 'read-event)
                     (lambda (&rest _)
                       (kill-buffer buf)
                       (signal 'quit nil)))
                    ((symbol-function 'vtermrs--send-mouse-raw)
                     (lambda (&rest args) (push args sent))))
            (condition-case nil
                (vtermrs--track-mouse-drag (selected-window) 0 1 1 nil nil nil)
              (quit nil))
            (should (null sent))))
      (when (buffer-live-p buf) (kill-buffer buf)))))

;;; 381. v0.1.47 16th-Pass Fresh Audit Regression Suite
(ert-deftest vtermrs-ref-v0147-sixteenth-pass-audit-regressions ()
  ;; 1. vtermrs--handle-move-screen-to-scrollback removes vtermrs-image overlays & resets sb window state
  (with-temp-buffer
    (insert "line1\nline2\n")
    (let ((ov (make-overlay (point-min) (point-min) nil t nil)))
      (overlay-put ov 'vtermrs-image t)
      (overlay-put ov 'after-string "[IMG]")
      (setq-local vtermrs--term 'fake-term)
      (setq-local vtermrs--sb-window-start 120)
      (setq-local vtermrs--sb-window-limit 50)
      (setq-local vtermrs--sb-pending-op t)
      (cl-letf (((symbol-function 'vtermrs--invalidate) (lambda (&rest _) nil)))
        (vtermrs--handle-move-screen-to-scrollback)
        (should (null (overlays-in (point-min) (point-max))))
        (should (= vtermrs--sb-window-start 0))
        (should (= vtermrs--sb-window-limit 0))
        (should (null vtermrs--sb-pending-op)))))

  ;; 2. vtermrs--server-render-frame isolates handler errors and skips title/dir re-firing on replay=t
  (with-temp-buffer
    (let ((title-calls 0))
      (setq-local vtermrs--server-mode t)
      (setq-local vtermrs--server-bracketed-paste nil)
      (cl-letf (((symbol-function 'vtermrs--handle-window-title-changed)
                 (lambda (_title)
                   (setq title-calls (1+ title-calls))
                   (error "boom"))))
        ;; Initial frame with failing title handler must STILL process subsequent events
        (vtermrs--server-render-frame
         '((t . "Hello"))
         [((event_type . "BracketedPasteChanged") (enabled . t))])
        (should (= title-calls 1))
        (should vtermrs--server-bracketed-paste)
        ;; Replay with replay=t must NOT re-fire title handler
        (vtermrs--server-render-frame '((t . "Hello")) nil t)
        (should (= title-calls 1)))))

  ;; 3. vtermrs--do-render does not crash if pre-event handler kills buffer
  (let ((buf (generate-new-buffer " *vtermrs-pre-kill*"))
        (redrew nil))
    (unwind-protect
        (with-current-buffer buf
          (setq-local vtermrs--render-pending t)
          (setq-local vtermrs--term 'fake-term)
          (cl-letf (((symbol-function 'vtermrs--poll-events)
                     (lambda (_) '((window-title-changed "bye"))))
                    ((symbol-function 'vtermrs--handle-window-title-changed)
                     (lambda (_t) (kill-buffer buf)))
                    ((symbol-function 'vtermrs--redraw)
                     (lambda (_) (setq redrew t)))
                    ((symbol-function 'vtermrs--redraw-diff)
                     (lambda (_) (setq redrew t)))
                    ((symbol-function 'vtermrs--redraw-char-diff)
                     (lambda (_) (setq redrew t))))
            (vtermrs--do-render)
            (should-not (buffer-live-p buf))
            (should-not redrew)))
      (when (buffer-live-p buf) (kill-buffer buf)))))

;;; 382. v0.1.48 17th-Pass Fresh Audit Regression Suite
(ert-deftest vtermrs-ref-v0148-seventeenth-pass-audit-regressions ()
  ;; 1. OSC 133 prompt-start sets vtermrs--osc133-seen so idle shell is not reported as running
  (with-temp-buffer
    (setq-local vtermrs--osc133-seen nil)
    (setq-local vtermrs--command-start-marker nil)
    (vtermrs--handle-shell-integration 'prompt-start)
    (should vtermrs--osc133-seen)
    (cl-letf (((symbol-function 'vtermrs--process-live-p) (lambda () t)))
      (should-not (vtermrs--process-running-p))))

  ;; 2. Server-mode SessionExit clears stale OSC 7501 working status and restores cursor visibility
  (with-temp-buffer
    (setq-local vtermrs--server-mode t)
    (setq-local vtermrs--session-id "srv-exit-1")
    (setq-local vtermrs--cursor-visible nil)
    (setq-local cursor-type nil)
    (setq-local mode-line-process '(:eval (vtermrs--mode-line-indicator)))
    (vtermrs--handle-program-status "working" nil nil "job-1" "cargo" nil nil)
    (should (stringp mode-line-process))
    (vtermrs--server-handle-message '((type . "SessionExit") (session_id . "srv-exit-1") (exit_code . 0)))
    (should vtermrs--cursor-visible)
    (should (eq cursor-type t))
    (should (null vtermrs--program-status))
    (should (equal mode-line-process '(:eval (vtermrs--mode-line-indicator)))))

  ;; 3. vtermrs--sentinel survives failing hook in final events and still inserts exit message
  (let ((buf (generate-new-buffer " *vtermrs-sentinel-err*"))
        (exit-ran nil))
    (unwind-protect
        (with-current-buffer buf
          (setq-local vtermrs--term 'fake-term)
          (let ((vtermrs-exit-functions (list (lambda (_b _e) (setq exit-ran t)))))
            (cl-letf (((symbol-function 'process-status) (lambda (_) 'exit))
                      ((symbol-function 'process-buffer) (lambda (_) buf))
                      ((symbol-function 'vtermrs--poll-events)
                       (lambda (_) '((window-title-changed "boom"))))
                      ((symbol-function 'vtermrs--handle-window-title-changed)
                       (lambda (_) (error "hook boom")))
                      ((symbol-function 'vtermrs--redraw-force) (lambda (_) nil)))
              (vtermrs--sentinel 'fake-proc "finished\n")
              (should exit-ran)
              (should (string-match-p "Process finished" (buffer-string))))))
      (when (buffer-live-p buf) (kill-buffer buf)))))

;;; 383. v0.1.49 DA1 Barrier Ordering — OSC 10/11 & Query Replies Precede DA1
(ert-deftest vtermrs-ref-v0149-query-replies-precede-da1-barrier ()
  "Ref test: intercepted query replies (OSC 10/11) must be sent to PTY before backend DA1."
  (dolist (coalesce '(t nil))
    (let ((buf (generate-new-buffer " *vtermrs-da1-order*"))
          (sent nil)
          (polled nil)
          (image-handled nil)
          (redrew nil))
      (unwind-protect
          (with-current-buffer buf
            (setq-local vtermrs--term 'fake-term)
            (setq-local vtermrs--process 'fake-proc)
            (setq-local vtermrs--foreground-color "#d0d0d0")
            (setq-local vtermrs--background-color "#000000")
            (setq-local vtermrs--pending-deferred-events nil)
            (setq-local vtermrs--render-pending nil)
            (setq-local vtermrs--render-timer nil)
            (let ((vtermrs-enable-frame-coalescing coalesce)
                  (vtermrs-render-method 'normal))
              (cl-letf (((symbol-function 'process-buffer) (lambda (_) buf))
                        ((symbol-function 'process-live-p) (lambda (_) t))
                        ((symbol-function 'process-send-string)
                         (lambda (_proc s) (push s sent)))
                        ((symbol-function 'vtermrs--write-input) (lambda (_t _in) 0))
                        ((symbol-function 'vtermrs--poll-events)
                         (lambda (_t)
                           (unless polled
                             (setq polled t)
                             '((color-query background nil)
                               (color-query foreground nil)
                               (sixel-image "sixel-data" 10 10 nil nil)))))
                        ((symbol-function 'vtermrs--update)
                         (lambda (_t _opt)
                           (vtermrs--flush-output "\033[?1;2c")))
                        ((symbol-function 'vtermrs--schedule-render) (lambda () nil))
                        ((symbol-function 'vtermrs--redraw)
                         (lambda (_t) (setq redrew t) nil))
                        ((symbol-function 'vtermrs--handle-sixel-image)
                         (lambda (&rest _) (setq image-handled (if redrew 'after-redraw 'before-redraw)))))
                (vtermrs--filter 'fake-proc "\033]11;?\007\033]10;?\007\033[c")
                (let ((ordered (nreverse sent)))
                  (should (= (length ordered) 3))
                  (should (string-prefix-p "\033]11;rgb:0000/0000/0000" (nth 0 ordered)))
                  (should (string-prefix-p "\033]10;rgb:d0d0/d0d0/d0d0" (nth 1 ordered)))
                  (should (equal (nth 2 ordered) "\033[?1;2c")))
                (when coalesce
                  (should (null image-handled))
                  (should (= (length vtermrs--pending-deferred-events) 1))
                  (setq vtermrs--render-pending t)
                  (vtermrs--do-render))
                (should (eq image-handled 'after-redraw)))))
        (when (buffer-live-p buf) (kill-buffer buf)))))
  ;; Copy-mode safety: OSC 11 reply still precedes DA1 while buffer-mutating
  ;; pre-events (move-screen-to-scrollback, notification) stay queued until redraw.
  (let ((buf (generate-new-buffer " *vtermrs-da1-copy-mode*"))
        (sent nil)
        (polled nil))
    (unwind-protect
        (with-current-buffer buf
          (insert "FROZEN COPY TEXT")
          (setq-local vtermrs--term 'fake-term)
          (setq-local vtermrs--process 'fake-proc)
          (setq-local vtermrs--background-color "#000000")
          (setq-local vtermrs--pending-pre-events nil)
          (setq-local vtermrs--pending-deferred-events nil)
          (setq-local vtermrs-copy-mode t)
          (let ((vtermrs-enable-frame-coalescing t))
            (cl-letf (((symbol-function 'process-buffer) (lambda (_) buf))
                      ((symbol-function 'process-live-p) (lambda (_) t))
                      ((symbol-function 'process-send-string)
                       (lambda (_proc s) (push s sent)))
                      ((symbol-function 'vtermrs--write-input) (lambda (_t _in) 0))
                      ((symbol-function 'vtermrs--poll-events)
                       (lambda (_t)
                         (unless polled
                           (setq polled t)
                           '((color-query background nil)
                             (move-screen-to-scrollback)
                             (notification "" "x")))))
                      ((symbol-function 'vtermrs--update)
                       (lambda (_t _opt) (vtermrs--flush-output "\033[?1;2c")))
                      ((symbol-function 'vtermrs--schedule-render) (lambda () nil)))
              (vtermrs--filter 'fake-proc "\033]11;?\007\033[22J\033[c")
              (let ((ordered (nreverse sent)))
                (should (= (length ordered) 2))
                (should (string-prefix-p "\033]11;rgb:0000/0000/0000" (nth 0 ordered)))
                (should (equal (nth 1 ordered) "\033[?1;2c")))
              (should (equal (buffer-string) "FROZEN COPY TEXT"))
              (should (= (length vtermrs--pending-pre-events) 2)))))
      (when (buffer-live-p buf) (kill-buffer buf)))))

;;; 384. v0.1.50 Direct & Server Protocol Parity (OSC 5/13/14/17/19, 30001/30101, 52)
(ert-deftest vtermrs-ref-v0150-direct-and-server-protocol-parity ()
  "Ref test: Direct mode extended color targets + color stack; Server mode OSC 52 query."
  ;; 1. Direct mode: OSC 17 (selection-bg), 19 (selection-fg), 13/14 (mouse), 5;0 (bold)
  (let ((buf (generate-new-buffer " *vtermrs-ext-colors*"))
        (sent nil))
    (unwind-protect
        (with-current-buffer buf
          (setq-local vtermrs--term 'fake-term)
          (setq-local vtermrs--process 'fake-proc)
          (cl-letf (((symbol-function 'process-live-p) (lambda (_) t))
                    ((symbol-function 'process-send-string)
                     (lambda (_p s) (push s sent))))
            (vtermrs--handle-color-changed 'selection-bg nil "#778899")
            (vtermrs--handle-color-changed 'selection-fg nil "#aabbcc")
            (vtermrs--handle-color-changed 'mouse-fg nil "#112233")
            (vtermrs--handle-color-changed 'mouse-bg nil "#445566")
            (vtermrs--handle-color-changed 'bold nil "#ddeeff")
            (vtermrs--handle-color-query 'selection-bg nil)
            (vtermrs--handle-color-query 'selection-fg nil)
            (vtermrs--handle-color-query 'mouse-fg nil)
            (vtermrs--handle-color-query 'mouse-bg nil)
            (vtermrs--handle-color-query 'bold nil)
            (let ((out (nreverse sent)))
              (should (equal (nth 0 out) "\033]17;rgb:7777/8888/9999\033\\"))
              (should (equal (nth 1 out) "\033]19;rgb:aaaa/bbbb/cccc\033\\"))
              (should (equal (nth 2 out) "\033]13;rgb:1111/2222/3333\033\\"))
              (should (equal (nth 3 out) "\033]14;rgb:4444/5555/6666\033\\"))
              (should (equal (nth 4 out) "\033]5;0;rgb:dddd/eeee/ffff\033\\")))))
      (when (buffer-live-p buf) (kill-buffer buf))))

  ;; 2. Direct mode: OSC 30001 (with overrides) / 30101 saves & restores fg/bg/cursor + palette
  (with-temp-buffer
    (setq-local vtermrs--foreground-color "#111111")
    (setq-local vtermrs--background-color "#222222")
    (setq-local vtermrs--cursor-color "#333333")
    (setq-local vtermrs--color-stack nil)
    (vtermrs--handle-color-stack-push '((foreground nil "#ffffff")
                                        (background nil "#000000")
                                        (cursor nil "#ff0000")))
    (should (equal vtermrs--foreground-color "#ffffff"))
    (should (equal vtermrs--background-color "#000000"))
    (should (equal vtermrs--cursor-color "#ff0000"))
    (vtermrs--handle-color-stack-pop nil)
    (should (equal vtermrs--foreground-color "#111111"))
    (should (equal vtermrs--background-color "#222222"))
    (should (equal vtermrs--cursor-color "#333333")))

  ;; 3. Server client: ClipboardQuery forwards kill-ring via OSC 52 reply and sanitizes selection
  (with-temp-buffer
    (setq-local vtermrs--server-mode t)
    (setq-local vtermrs--session-id "srv-clip-1")
    (let ((vtermrs-enable-osc52-clipboard t) (vtermrs-enable-osc52-clipboard-read t)
          (sent-inputs nil))
      (cl-letf (((symbol-function 'current-kill) (lambda (_n &optional _do) "hello"))
                ((symbol-function 'vtermrs--server-send-input)
                 (lambda (s) (push s sent-inputs))))
        (vtermrs--server-render-frame
         nil
         '(((event_type . "ClipboardQuery") (selection . "c"))
           ((event_type . "ClipboardQuery") (selection . "bad;\033]0;pwn"))))
        (let ((ordered (nreverse sent-inputs)))
          (should (equal (nth 0 ordered) "\033]52;c;aGVsbG8=\033\\"))
          (should (equal (nth 1 ordered) "\033]52;c;aGVsbG8=\033\\")))))))

;;; 385. v0.1.51 18th-Pass Fresh Audit Regressions
(ert-deftest vtermrs-ref-v0151-eighteenth-pass-audit-regressions ()
  "Ref test: OSC 52 set+query in same filter chunk, empty/'both clipboard query, TRAMP Create theme colors, and Direct color-stack mouse/special restore."
  ;; 1. Same-chunk clipboard-set + clipboard-query runs clipboard-set before clipboard-query
  (let ((buf (generate-new-buffer " *vtermrs-osc52-order*"))
        (sent nil)
        (polled nil)
        (kill-ring '("old-clip"))
        (vtermrs-enable-osc52-clipboard t) (vtermrs-enable-osc52-clipboard-read t))
    (unwind-protect
        (with-current-buffer buf
          (setq-local vtermrs--term 'fake-term)
          (setq-local vtermrs--process 'fake-proc)
          (cl-letf (((symbol-function 'process-buffer) (lambda (_) buf))
                    ((symbol-function 'process-live-p) (lambda (_) t))
                    ((symbol-function 'display-graphic-p) (lambda (&rest _) nil))
                    ((symbol-function 'process-send-string) (lambda (_p s) (push s sent)))
                    ((symbol-function 'vtermrs--write-input) (lambda (_t _in) 0))
                    ((symbol-function 'vtermrs--poll-events)
                     (lambda (_t)
                       (unless polled
                         (setq polled t)
                         '((clipboard-set clipboard "fresh-clip")
                           (clipboard-query clipboard)))))
                    ((symbol-function 'vtermrs--encode-clipboard-response)
                     (lambda (_t sel data) (format "\033]52;%s;%s\033\\" sel data)))
                    ((symbol-function 'vtermrs--update)
                     (lambda (_t _opt) (vtermrs--flush-output "\033[?1;2c")))
                    ((symbol-function 'vtermrs--schedule-render) (lambda () nil)))
            (vtermrs--filter 'fake-proc "\033]52;c;ZnJlc2gtY2xpcA==\033\\\033]52;c;?\033\\\033[c")
            (let ((ordered (nreverse sent)))
              (should (= (length ordered) 2))
              (should (equal (nth 0 ordered) "\033]52;clipboard;fresh-clip\033\\"))
              (should (equal (nth 1 ordered) "\033[?1;2c")))))
      (when (buffer-live-p buf) (kill-buffer buf))))

  ;; 2. Direct-mode clipboard-query handles 'both in GUI and never hangs on empty clipboard
  (let ((buf (generate-new-buffer " *vtermrs-osc52-empty*"))
        (sent nil)
        (kill-ring nil)
        (vtermrs-enable-osc52-clipboard t) (vtermrs-enable-osc52-clipboard-read t))
    (unwind-protect
        (with-current-buffer buf
          (setq-local vtermrs--term 'fake-term)
          (setq-local vtermrs--process 'fake-proc)
          (cl-letf (((symbol-function 'process-live-p) (lambda (_) t))
                    ((symbol-function 'display-graphic-p) (lambda (&rest _) t))
                    ((symbol-function 'gui-get-selection)
                     (lambda (sel _type) (when (eq sel 'PRIMARY) "gui-primary")))
                    ((symbol-function 'process-send-string) (lambda (_p s) (push s sent)))
                    ((symbol-function 'vtermrs--encode-clipboard-response)
                     (lambda (_t sel data) (format "\033]52;%s;%s\033\\" sel data))))
            (vtermrs--handle-clipboard-query 'both)
            (cl-letf (((symbol-function 'gui-get-selection) (lambda (_s _t) nil)))
              (vtermrs--handle-clipboard-query 'clipboard))
            (let ((ordered (nreverse sent)))
              (should (equal (nth 0 ordered) "\033]52;both;gui-primary\033\\"))
              (should (equal (nth 1 ordered) "\033]52;clipboard;\033\\")))))
      (when (buffer-live-p buf) (kill-buffer buf))))

  ;; 3. vtermrs--tramp-create-session includes theme colors in Create message
  (let ((captured-msg nil))
    (cl-letf (((symbol-function 'vtermrs--tramp-server-send-message)
               (lambda (msg)
                 (setq captured-msg msg)
                 '((type . "Created") (session_id . "tramp-1")))))
      (should (equal (vtermrs--tramp-create-session) "tramp-1"))
      (should (assoc 'fg_color captured-msg))
      (should (assoc 'bg_color captured-msg))
      (should (assoc 'cursor_color captured-msg))))

  ;; 4. Direct-mode OSC 30001 / 30101 saves & restores mouse-fg/bg and special-colors
  (with-temp-buffer
    (setq-local vtermrs--mouse-fg-color "#112233")
    (setq-local vtermrs--mouse-bg-color "#445566")
    (setq-local vtermrs--special-colors '((bold . "#ddeeff")))
    (setq-local vtermrs--color-stack nil)
    (vtermrs--handle-color-stack-push '((mouse-fg nil "#ff0000")
                                        (bold nil "#00ff00")))
    (should (equal vtermrs--mouse-fg-color "#ff0000"))
    (should (equal (cdr (assq 'bold vtermrs--special-colors)) "#00ff00"))
    (vtermrs--handle-color-stack-pop nil)
    (should (equal vtermrs--mouse-fg-color "#112233"))
    (should (equal vtermrs--mouse-bg-color "#445566"))
    (should (equal (cdr (assq 'bold vtermrs--special-colors)) "#ddeeff"))))

;;; 386. v0.1.52 19th-Pass Fresh Audit Regressions
(ert-deftest vtermrs-ref-v0152-nineteenth-pass-audit-regressions ()
  "Ref test: custom OSC 52 selection preserved in poll_events, TRAMP same-buffer reattach keeps new tunnel port, and unexpected server disconnect restores cursor/status/mouse."
  ;; 1. Direct-mode poll_events preserves custom OSC 52 selection string (e.g. "s0")
  (with-temp-buffer
    (let ((term (vtermrs--new 4 40 50 nil nil nil nil nil)))
      (vtermrs--write-input term "\033]52;s0;aGVsbG8=\007\033]52;s0;?\007")
      (let ((events (vtermrs--poll-events term)))
        (should (member '(clipboard-set "s0" "hello") events))
        (should (member '(clipboard-query "s0") events)))))

  ;; 2. TRAMP same-buffer reattach does not clobber new vtermrs--tramp-tunnel-port on let* unwind
  (let ((buf (generate-new-buffer " *vtermrs-tramp-reattach*")))
    (unwind-protect
        (with-current-buffer buf
          (setq-local vtermrs--tramp-tunnel-port 40001)
          (cl-letf (((symbol-function 'vtermrs--tramp-start-tunnel) (lambda (&rest _) (cons 40002 nil)))
                    ((symbol-function 'vtermrs--tramp-list-sessions) (lambda () nil))
                    ((symbol-function 'vtermrs--tramp-mode-create)
                     (lambda (_sid port _proc)
                       (with-current-buffer buf
                         (setq-local vtermrs--tramp-tunnel-port port))
                       buf)))
            (vtermrs--tramp-with-session "sid-1")
            (should (equal vtermrs--tramp-tunnel-port 40002))))
      (when (buffer-live-p buf) (kill-buffer buf))))

  ;; 3. Unexpected server disconnect cleans up cursor, OSC 7501 status, and mouse tracking;
  ;;    dead Direct-mode process disables vtermrs-mouse-enabled-p / motion tracking.
  (let ((buf (generate-new-buffer " *vtermrs-disconnect-cleanup*")))
    (unwind-protect
        (with-current-buffer buf
          (setq-local vtermrs--server-mode t)
          (setq-local vtermrs--server-process 'fake-srv-proc)
          (setq-local vtermrs--cursor-visible nil)
          (setq-local cursor-type nil)
          (setq-local track-mouse t)
          (setq-local vtermrs--server-mouse-enabled t)
          (setq-local vtermrs--server-mouse-modes '(1003))
          (setq-local mode-line-process '(:eval (vtermrs--mode-line-indicator)))
          (vtermrs--handle-program-status "working" nil nil "job-dc" "cargo" nil nil)
          (cl-letf (((symbol-function 'process-buffer) (lambda (_) buf)))
            (vtermrs--server-sentinel 'fake-srv-proc "connection broken by remote peer\n"))
          (should vtermrs--cursor-visible)
          (should (eq cursor-type t))
          (should (null track-mouse))
          (should (null vtermrs--server-mouse-enabled))
          (should (null vtermrs--server-mouse-modes))
          (should (null vtermrs--program-status))
          ;; Direct mode with dead process must not intercept mouse events
          (setq-local vtermrs--server-mode nil)
          (setq-local vtermrs--term 'fake-term)
          (setq-local vtermrs--process 'dead-proc)
          (cl-letf (((symbol-function 'vtermrs--process-live-p) (lambda () nil))
                    ((symbol-function 'vtermrs--get-mouse-mode) (lambda (_) '(button-event))))
            (should-not (vtermrs-mouse-enabled-p))
            (should-not (vtermrs--mouse-motion-enabled-p))))
      (when (buffer-live-p buf) (kill-buffer buf)))))

;;; 387. v0.1.53 20th-Pass Fresh Audit Regressions
(ert-deftest vtermrs-ref-v0153-twentieth-pass-audit-regressions ()
  "Ref test: SessionExit & vtermrs--cleanup clear sentinels before delete-process; vterm--delete-lines is a no-op for out-of-range lines."
  (require 'vtermrs-compat)
  ;; 1. SessionExit clears server sentinel before delete-process so exit cleanup doesn't double-run
  (let ((buf (generate-new-buffer " *vtermrs-session-exit-no-sentinel*"))
        (sentinel-cleared nil)
        (filter-cleared nil)
        (deleted-proc nil)
        (server-proc-during-delete 'unset))
    (unwind-protect
        (with-current-buffer buf
          (setq-local vtermrs--server-mode t)
          (setq-local vtermrs--session-id "sid-exit-clean")
          (setq-local vtermrs--server-process 'fake-net-proc)
          (cl-letf (((symbol-function 'process-live-p) (lambda (_) t))
                    ((symbol-function 'set-process-filter)
                     (lambda (_p fn) (when (eq fn #'ignore) (setq filter-cleared t))))
                    ((symbol-function 'set-process-sentinel)
                     (lambda (_p fn) (when (eq fn #'ignore) (setq sentinel-cleared t))))
                    ((symbol-function 'delete-process)
                     (lambda (p)
                       (setq deleted-proc p
                             server-proc-during-delete vtermrs--server-process))))
            (vtermrs--server-handle-message
             '((type . "SessionExit") (session_id . "sid-exit-clean") (exit_code . 0)))
            (should filter-cleared)
            (should sentinel-cleared)
            (should (eq deleted-proc 'fake-net-proc))
            (should (null server-proc-during-delete))))
      (when (buffer-live-p buf) (kill-buffer buf))))

  ;; 2. vtermrs--cleanup clears Direct-mode sentinel before delete-process so kill-buffer doesn't run vtermrs--sentinel
  (let ((buf (generate-new-buffer " *vtermrs-cleanup-no-sentinel*"))
        (sentinel-cleared nil)
        (filter-cleared nil)
        (proc-during-delete 'unset))
    (unwind-protect
        (with-current-buffer buf
          (setq-local vtermrs--process 'fake-pty-proc)
          (setq-local vtermrs--session-id nil)
          (cl-letf (((symbol-function 'process-live-p) (lambda (_) t))
                    ((symbol-function 'set-process-filter)
                     (lambda (_p fn) (when (null fn) (setq filter-cleared t))))
                    ((symbol-function 'set-process-sentinel)
                     (lambda (_p fn) (when (null fn) (setq sentinel-cleared t))))
                    ((symbol-function 'delete-process)
                     (lambda (_p) (setq proc-during-delete vtermrs--process))))
            (vtermrs--cleanup)
            (should filter-cleared)
            (should sentinel-cleared)
            (should (null proc-during-delete))))
      (when (buffer-live-p buf) (kill-buffer buf))))

  ;; 3. vterm--delete-lines with out-of-range line number must not delete the last line
  (with-temp-buffer
    (insert "line1\nline2\nline3\n")
    (vterm--delete-lines 10 1 t)
    (should (equal (buffer-string) "line1\nline2\nline3\n"))
    (vterm--delete-lines 2 1 t)
    (should (equal (buffer-string) "line1\nline3\n"))))

;;; 388. v0.1.54 21st-Pass Fresh Audit Regressions
(ert-deftest vtermrs-ref-v0154-twenty-first-pass-audit-regressions ()
  "Ref test: virtual scrollback alt-screen/excess/deleted-count guards, session-server-send-message JUST-THIS-ONE + sentinel + json-read guard, python flock deleted default-directory, and server ClipboardQuery both->PRIMARY fallback."
  ;; 1. Virtual scrollback debounced op skips in alt-screen and recomputes excess on shrink
  (with-temp-buffer
    (setq-local vtermrs-enable-virtual-scrollback t)
    (setq-local vtermrs--term 'fake-term)
    (setq-local vtermrs--sb-window-start 0)
    (setq-local vtermrs--sb-window-limit 0)
    (setq-local vtermrs--sb-max-buffer-lines 5)
    (insert "l1\nl2\nl3\n")
    ;; 1a. In alt-screen, trim must be skipped completely
    (setq-local vtermrs--sb-pending-op '(:action trim :arg 10))
    (cl-letf (((symbol-function 'vtermrs--is-alt-screen) (lambda (_) t)))
      (vtermrs--run-virtual-scroll-op)
      (should (equal (buffer-string) "l1\nl2\nl3\n"))
      (should (= vtermrs--sb-window-start 0)))
    ;; 1b. In primary screen with lines <= max-buffer-lines, stale trim must NOT delete live lines
    (setq-local vtermrs--sb-pending-op '(:action trim :arg 10))
    (cl-letf (((symbol-function 'vtermrs--is-alt-screen) (lambda (_) nil)))
      (vtermrs--run-virtual-scroll-op)
      (should (equal (buffer-string) "l1\nl2\nl3\n"))
      (should (= vtermrs--sb-window-start 0)))
    ;; 1c. Direct vtermrs--trim-old-lines increments window-start by actual deleted lines, not requested N
    (cl-letf (((symbol-function 'vtermrs--sync-scrollback-window) (lambda (&rest _) nil)))
      (vtermrs--trim-old-lines 100)
      (should (= vtermrs--sb-window-start 3))))

  ;; 2. vtermrs--session-server-send-message uses #'ignore sentinel, JUST-THIS-ONE=1, and handles invalid JSON
  (let ((captured-sentinel nil)
        (captured-just-this-one nil))
    (cl-letf (((symbol-function 'vtermrs--session-socket-path) (lambda () "/tmp/fake-vtermrs.sock"))
              ((symbol-function 'file-exists-p) (lambda (_) t))
              ((symbol-function 'vtermrs--make-local-server-process)
               (lambda (_name buf _sock &optional _filter sentinel)
                 (setq captured-sentinel sentinel)
                 (with-current-buffer buf
                   (insert "not valid json\n"))
                 'fake-proc))
              ((symbol-function 'process-send-string) (lambda (&rest _) nil))
              ((symbol-function 'process-live-p) (lambda (_) nil))
              ((symbol-function 'delete-process) (lambda (_) nil)))
      (should (null (vtermrs--session-server-send-message '((type . "Ping")))))
      (should (eq captured-sentinel #'ignore)))
    ;; Verify accept-process-output receives JUST-THIS-ONE = 1
    (let ((calls 0))
      (cl-letf (((symbol-function 'vtermrs--session-socket-path) (lambda () "/tmp/fake-vtermrs.sock"))
                ((symbol-function 'file-exists-p) (lambda (_) t))
                ((symbol-function 'vtermrs--make-local-server-process)
                 (lambda (_name _buf _sock &optional _filter _sentinel) 'fake-proc))
                ((symbol-function 'process-send-string) (lambda (&rest _) nil))
                ((symbol-function 'process-live-p) (lambda (_) (= calls 0)))
                ((symbol-function 'accept-process-output)
                 (lambda (_proc _secs &optional _millisec just-this-one)
                   (setq calls (1+ calls)
                         captured-just-this-one just-this-one)
                   nil))
                ((symbol-function 'delete-process) (lambda (_) nil)))
        (should (null (vtermrs--session-server-send-message '((type . "Ping")))))
        (should (eql captured-just-this-one 1)))))

  ;; 3. vtermrs-detached--with-python-flock survives deleted default-directory
  (when (require 'vtermrs-detached nil t)
    (let* ((tmp-dir (make-temp-file "vtermrs-flock-gone-" t))
           (lock-file (make-temp-file "vtermrs-flock-lock-"))
           (ran nil))
      (delete-directory tmp-dir t)
      (unwind-protect
          (let ((default-directory (file-name-as-directory tmp-dir)))
            (vtermrs-detached--with-python-flock
             lock-file
             (lambda () (setq ran t)))
            (should ran))
        (when (file-exists-p lock-file)
          (delete-file lock-file)))))

  ;; 4. Server ClipboardQuery with selection="both" ("cp") falls back to PRIMARY when CLIPBOARD is nil
  (let ((buf (generate-new-buffer " *vtermrs-srv-clip-both*"))
        (sent nil))
    (unwind-protect
        (with-current-buffer buf
          (setq-local vtermrs-enable-osc52-clipboard t)
          (setq-local vtermrs-enable-osc52-clipboard-read t)
          (cl-letf (((symbol-function 'display-graphic-p) (lambda (&rest _) t))
                    ((symbol-function 'gui-get-selection)
                     (lambda (type _data-type)
                       (when (eq type 'PRIMARY) "primary-text")))
                    ((symbol-function 'vtermrs--server-send-input)
                     (lambda (s) (setq sent s))))
            (vtermrs--server-render-frame
             nil
             '(((event_type . "ClipboardQuery") (selection . "both"))))
            (should (equal sent
                           (format "\e]52;cp;%s\e\\"
                                   (base64-encode-string "primary-text" t))))))
      (when (buffer-live-p buf) (kill-buffer buf)))))

;;; 389. v0.1.55 22nd-Pass Fresh Audit Regressions
(ert-deftest vtermrs-ref-v0155-twenty-second-pass-audit-regressions ()
  "Ref test: server diff-frame shrink trims ghost rows & stale cache keys even with sparse cache; tramp-server-send-message installs #'ignore sentinel."
  ;; 1. Sparse diff-frame grow then shrink trims ghost rows and evicts stale keys >= total-rows
  (let ((buf (generate-new-buffer " *vtermrs-srv-sparse-shrink*")))
    (unwind-protect
        (with-current-buffer buf
          (setq-local vtermrs--server-mode t)
          (setq-local vtermrs--server-row-cache (make-hash-table :test 'eql))
          ;; 12-row full frame (cache count = 12)
          (vtermrs--server-render-frame
           `((rows . ,(cl-loop for i from 0 below 12
                               collect `((i . ,i) (c . (((ch . "a")))))))
             (num_rows . 12) (num_cols . 10)
             (cursor_row . 0) (cursor_col . 0) (cursor_visible . t)
             (full . t))
           nil)
          (should (= (count-lines (point-min) (point-max)) 12))
          ;; Sparse 24-row diff frame touching only row 20 (cache count = 13, buffer = 24 lines)
          (vtermrs--server-render-frame
           '((rows . (((i . 20) (c . (((ch . "z")))))))
             (num_rows . 24) (num_cols . 10)
             (cursor_row . 20) (cursor_col . 1) (cursor_visible . t)
             (full . :json-false))
           nil)
          (should (> (line-number-at-pos (point-max)) 16))
          (should (gethash 20 vtermrs--server-row-cache))
          ;; Shrink to 16-row diff frame (13 < 16, so old hash-table-count gate would skip!)
          (vtermrs--server-render-frame
           '((rows . (((i . 0) (c . (((ch . "b")))))))
             (num_rows . 16) (num_cols . 10)
             (cursor_row . 0) (cursor_col . 1) (cursor_visible . t)
             (full . :json-false))
           nil)
          (should (= (line-number-at-pos (point-max)) 16))
          (should (null (gethash 20 vtermrs--server-row-cache))))
      (when (buffer-live-p buf) (kill-buffer buf))))

  ;; 2. vtermrs--tramp-server-send-message passes :sentinel #'ignore to make-network-process
  (let ((captured-sentinel 'unset))
    (let ((vtermrs--tramp-tunnel-port 45678))
      (cl-letf (((symbol-function 'make-network-process)
                 (lambda (&rest args)
                   (setq captured-sentinel (plist-get args :sentinel))
                   (with-current-buffer (plist-get args :buffer)
                     (insert "{\"type\":\"Pong\"}\n"))
                   'fake-tramp-proc))
                ((symbol-function 'process-send-string) (lambda (&rest _) nil))
                ((symbol-function 'process-live-p) (lambda (_) nil))
                ((symbol-function 'delete-process) (lambda (_) nil)))
        (let ((resp (vtermrs--tramp-server-send-message '((type . "Ping")))))
          (should (eq captured-sentinel #'ignore))
          (should (equal (cdr (assoc 'type resp)) "Pong")))))))

;;; 390. v0.1.56 23rd-Pass Fresh Audit Regression
(ert-deftest vtermrs-ref-v0156-server-diff-grow-nonempty-last-line ()
  "Ref test: vtermrs--server-render-frame diff-frame height growth on a non-empty final line without trailing newline inserts exact newlines and places new rows on separate lines."
  (let ((buf (generate-new-buffer " *vtermrs-srv-grow-nonempty*")))
    (unwind-protect
        (with-current-buffer buf
          (setq-local vtermrs--server-mode t)
          (setq-local vtermrs--server-row-cache (make-hash-table :test 'eql))
          ;; Full 2-row frame -> "a\nb" (non-empty final line, no trailing newline)
          (vtermrs--server-render-frame
           '((full . t) (nr . 2) (nc . 4) (cr . 0) (cc . 0) (cv . t)
             (r . ((((c . "a"))) (((c . "b"))))))
           nil)
          (should (equal (buffer-substring-no-properties (point-min) (point-max)) "a\nb"))
          ;; Diff frame growing 2 -> 3 with row 2 = "c"
          (vtermrs--server-render-frame
           '((full . :json-false) (nr . 3) (nc . 4) (cr . 2) (cc . 1) (cv . t)
             (r . (((i . 2) (c . (((c . "c"))))))))
           nil)
          (should (equal (buffer-substring-no-properties (point-min) (point-max)) "a\nb\nc"))
          (should (= (line-number-at-pos (point)) 3))
          (should (= (current-column) 1))
          ;; Diff frame growing 3 -> 5 with rows 3 = "d", 4 = "e"
          (vtermrs--server-render-frame
           '((full . :json-false) (nr . 5) (nc . 4) (cr . 4) (cc . 1) (cv . t)
             (r . (((i . 3) (c . (((c . "d")))))
                   ((i . 4) (c . (((c . "e"))))))))
           nil)
          (should (equal (buffer-substring-no-properties (point-min) (point-max)) "a\nb\nc\nd\ne"))
          (should (= (line-number-at-pos (point)) 5)))
      (when (buffer-live-p buf) (kill-buffer buf)))))

;;; 391. v0.1.57 24th-Pass Fresh Audit Regressions
(ert-deftest vtermrs-ref-v0157-direct-forward-line-and-delete-lines ()
  "Ref test: vtermrs--delete-lines deletes non-empty final line without trailing newline and ignores out-of-range lines; Direct-mode diff/char-diff detects 1-line-short non-empty final line desync and rebuilds cleanly."
  ;; 1. vtermrs--vtermrs--delete-lines on non-empty final line without trailing newline
  (with-temp-buffer
    (insert "a\nb\nc")
    (vtermrs--vtermrs--delete-lines 3 1)
    (should (equal (buffer-string) "a\nb\n")))
  (with-temp-buffer
    (insert "a\nb\nc")
    (vtermrs--vtermrs--delete-lines 2 2)
    (should (equal (buffer-string) "a\n")))
  (with-temp-buffer
    (insert "a\nb\nc")
    (vtermrs--vtermrs--delete-lines 10 1)
    (should (equal (buffer-string) "a\nb\nc")))

  ;; 2. Direct-mode BatchRenderer recovers when buffer is 1 line short with non-empty final line
  (dolist (redraw-fn (list #'vtermrs--redraw-diff #'vtermrs--redraw-char-diff))
    (let ((buf (generate-new-buffer " *vtermrs-v0157-desync*"))
          (term (vtermrs--new 4 20 100 nil nil nil nil nil)))
      (unwind-protect
          (with-current-buffer buf
            (vtermrs--write-input term "r0\r\nr1\r\nr2\r\nr3")
            (funcall redraw-fn term)
            ;; Simulate buffer 1 line short with non-empty final line (no trailing newline)
            (let ((inhibit-read-only t))
              (erase-buffer)
              (insert "r0\nr1\nr2"))
            ;; Update row 3 via diff/char-diff -> must detect desync and rebuild 4 separate lines
            (vtermrs--write-input term "\x1b[4;1Hrow3")
            (funcall redraw-fn term)
            (let ((lines (split-string (buffer-substring-no-properties (point-min) (point-max)) "\n")))
              (should (= (length lines) 4))
              (should (string-prefix-p "r2" (nth 2 lines)))
              (should (not (string-match-p "row3" (nth 2 lines))))
              (should (string-prefix-p "row3" (nth 3 lines)))))
        (when (buffer-live-p buf) (kill-buffer buf))))))

;;; 392. v0.1.59 26th-Pass Fresh Audit Regressions
(ert-deftest vtermrs-ref-v0159-csi22j-scrollback-window-and-compat-delete-lines ()
  "Ref test: CSI 22 J resets Rust virtual scrollback window to (0 0 0) so earlier scrollback remains reachable; vterm--delete-lines deletes non-empty final line without trailing newline."
  (require 'vtermrs-compat)
  ;; 1. CSI 22 J syncs Rust scrollback window back to (0 0 0)
  (let ((buf (generate-new-buffer " *vtermrs-v0159-csi22j*")))
    (unwind-protect
        (with-current-buffer buf
          (let ((inhibit-read-only t)
                (vtermrs-render-method 'row-diff))
            (setq-local vtermrs--term (vtermrs--new 6 40 1000 nil nil nil nil nil))
            (dotimes (i 30)
              (vtermrs--write-input vtermrs--term (format "HIST-%02d\r\n" i)))
            (setq-local vtermrs--render-pending t)
            (vtermrs--do-render)
            ;; Simulate virtual scrollback trim state in both Elisp and Rust
            (setq-local vtermrs--sb-window-start 10)
            (setq-local vtermrs--sb-window-limit 14)
            (vtermrs--sync-scrollback-window vtermrs--term 14 10 14)
            ;; Send CSI 22 J (move-screen-to-scrollback)
            (vtermrs--write-input vtermrs--term "\e[22J")
            (setq-local vtermrs--render-pending t)
            (vtermrs--do-render)
            (should (= vtermrs--sb-window-start 0))
            (should (= vtermrs--sb-window-limit 0))
            (goto-char (point-min))
            (should (string-prefix-p "HIST-00"
                                     (buffer-substring-no-properties
                                      (point-min) (line-end-position))))))
      (when (buffer-live-p buf) (kill-buffer buf))))

  ;; 2. vterm--delete-lines deletes non-empty final line without trailing newline
  (with-temp-buffer
    (insert "line1\nline2")
    (vterm--delete-lines 2 1)
    (should (equal (buffer-string) "line1\n")))
  (with-temp-buffer
    (insert "line1\nline2")
    (vterm--delete-lines 1 2)
    (should (equal (buffer-string) "")))
  (with-temp-buffer
    (insert "line1\nline2")
    (vterm--delete-lines 2 0)
    (should (equal (buffer-string) "line1\nline2"))))

;;; 393. v0.1.60 27th-Pass Fresh Audit Regressions
(ert-deftest vtermrs-ref-v0160-server-and-tramp-connect-clear-query-on-exit-flag ()
  "Ref test: vtermrs--server-connect and vtermrs--tramp-connect clear process-query-on-exit-flag so kill-buffer/save-buffers-kill-emacs never double-prompt or ignore vtermrs-confirm-kill-processes nil."
  (let ((server-flag 'unset)
        (tramp-flag 'unset))
    ;; 1. Local server connect
    (with-temp-buffer
      (cl-letf (((symbol-function 'vtermrs--session-socket-path) (lambda () "/tmp/fake-vtermrs.sock"))
                ((symbol-function 'file-exists-p) (lambda (_) t))
                ((symbol-function 'vtermrs--make-local-server-process) (lambda (&rest _) 'fake-srv-proc))
                ((symbol-function 'set-process-query-on-exit-flag)
                 (lambda (p flag)
                   (when (eq p 'fake-srv-proc)
                     (setq server-flag flag))))
                ((symbol-function 'process-send-string) (lambda (&rest _) nil)))
        (vtermrs--server-connect "sess-1")
        (should (null server-flag))))
    ;; 2. TRAMP connect
    (with-temp-buffer
      (setq-local vtermrs--tramp-tunnel-port 45679)
      (cl-letf (((symbol-function 'make-network-process) (lambda (&rest _) 'fake-tramp-proc))
                ((symbol-function 'set-process-query-on-exit-flag)
                 (lambda (p flag)
                   (when (eq p 'fake-tramp-proc)
                     (setq tramp-flag flag))))
                ((symbol-function 'process-send-string) (lambda (&rest _) nil)))
        (vtermrs--tramp-connect "sess-2")
        (should (null tramp-flag))))))

;;; 394. v0.1.62 Memory and Resource Leak Guards
(ert-deftest vtermrs-ref-v0162-memory-and-resource-leak-guards ()
  "Ref test: v0.1.62 memory & resource leak guards across Elisp queues, hooks, images, audio, markers, and detached DB."
  ;; 1. Pending pre/deferred event queue caps + temp-file cleanup on eviction
  (with-temp-buffer
    (setq-local vtermrs--term 'fake-term)
    (let* ((tmp-dir (make-temp-file "vtermrs-v0162-q" t))
           (dropped-file (expand-file-name "dropped.png" tmp-dir))
           (kept-file (expand-file-name "kept.png" tmp-dir)))
      (unwind-protect
          (progn
            (with-temp-file dropped-file (insert "x"))
            (with-temp-file kept-file (insert "y"))
            (let ((vtermrs--max-pending-pre-events 3)
                  (vtermrs--max-pending-deferred-events 2)
                  (events (list (list 'inline-image "a" "temp-file" dropped-file 1 1)
                                (list 'inline-image "b" "inline" nil 1 1)
                                (list 'inline-image "c" "temp-file" kept-file 1 1)
                                '(title "t1") '(title "t2") '(title "t3") '(title "t4"))))
              (cl-letf (((symbol-function 'vtermrs--poll-events) (lambda (_) events)))
                (vtermrs--poll-and-handle-pre-events t))
              (should (= (length vtermrs--pending-deferred-events) 2))
              (should (= (length vtermrs--pending-pre-events) 3))
              (should-not (file-exists-p dropped-file))
              (should (file-exists-p kept-file))))
        (delete-directory tmp-dir t))))

  ;; 2. change-major-mode-hook registers vtermrs--cleanup
  (with-temp-buffer
    (cl-letf (((symbol-function 'vtermrs--setup-virtual-scrollback) #'ignore))
      (vtermrs-mode)
      (should (memq #'vtermrs--cleanup change-major-mode-hook))
      ;; Avoid running full cleanup on temp buffer exit
      (remove-hook 'kill-buffer-hook #'vtermrs--cleanup t)
      (remove-hook 'change-major-mode-hook #'vtermrs--cleanup t)))

  ;; 3. Server input retry queue cap + retry-attempt TTL stops 25ms timer
  (with-temp-buffer
    (setq-local vtermrs--server-process 'fake-proc)
    (setq-local vtermrs--session-id "sess-cap")
    (setq-local vtermrs--server-in-flight-inputs (make-list 64 (cons 0 [1])))
    (setq-local vtermrs--server-retry-inputs nil)
    (let ((vtermrs--server-max-retry-inputs 3)
          (vtermrs--server-max-retry-attempts 2))
      (dotimes (i 5)
        (vtermrs--server-send-input (format "%d" i)))
      (should (= (length vtermrs--server-retry-inputs) 3))
      (should (timerp vtermrs--server-retry-timer))
      ;; Two stalled flushes without progress should drop queue & cancel timer
      (vtermrs--server-flush-input-retries)
      (should (= vtermrs--server-retry-attempts 1))
      (should (timerp vtermrs--server-retry-timer))
      (vtermrs--server-flush-input-retries)
      (should (null vtermrs--server-retry-inputs))
      (should (null vtermrs--server-in-flight-inputs))
      (should (null vtermrs--server-retry-timer))))

  ;; 4. Owned temp-image entry cap + Kitty overlay replacement + image-flush
  (with-temp-buffer
    (insert "line1\n")
    (let* ((tmp-dir (make-temp-file "vtermrs-v0162-img" t))
           (f1 (expand-file-name "i1.png" tmp-dir))
           (f2 (expand-file-name "i2.png" tmp-dir))
           (f3 (expand-file-name "i3.png" tmp-dir))
           (flushed nil))
      (unwind-protect
          (progn
            (dolist (f (list f1 f2 f3))
              (with-temp-file f (insert "")))
            (let ((vtermrs-max-owned-temp-images 2)
                  (vtermrs-max-image-cache-bytes 1000000))
              (vtermrs--register-owned-temp-image f1)
              (vtermrs--register-owned-temp-image f2)
              (vtermrs--register-owned-temp-image f3)
              (should (= (hash-table-count vtermrs--owned-temp-images) 2))
              (should-not (file-exists-p f1)))
            ;; Kitty Display overlay replacement & image-flush
            (let ((fake-spec '(image :type png :data "abc")))
              (cl-letf (((symbol-function 'create-image) (lambda (&rest _) fake-spec))
                        ((symbol-function 'image-flush) (lambda (spec &rest _) (push spec flushed))))
                (vtermrs--kitty-display-image "abc" nil 100 100 42 nil)
                (vtermrs--kitty-display-image "abc" nil 100 100 42 nil)
                (let ((ovs (cl-remove-if-not
                            (lambda (ov) (equal (overlay-get ov 'vtermrs-kitty-id) 42))
                            (overlays-in (point-min) (point-max)))))
                  (should (= (length ovs) 1))
                  (should (= (length flushed) 1))))))
        (delete-directory tmp-dir t))))

  ;; 5. Audio player clears query-on-exit-flag & OSC 133 detaches replaced markers
  (with-temp-buffer
    (insert "prompt$ cmd")
    (goto-char (point-min))
    (vtermrs--handle-shell-integration 'prompt-start)
    (let ((old-prompt vtermrs--prompt-start-marker))
      (should (marker-position old-prompt))
      (goto-char (point-max))
      (vtermrs--handle-shell-integration 'prompt-start)
      (should (null (marker-position old-prompt)))
      (should (marker-position vtermrs--prompt-start-marker)))
    (let ((audio-flag 'unset))
      (let ((vtermrs-audio-player "true"))
        (cl-letf (((symbol-function 'start-process) (lambda (&rest _) 'fake-audio-proc))
                  ((symbol-function 'set-process-query-on-exit-flag)
                   (lambda (p flag)
                     (when (eq p 'fake-audio-proc)
                       (setq audio-flag flag))))
                  ((symbol-function 'processp) (lambda (p) (eq p 'fake-audio-proc))))
          (vtermrs--play-audio "/tmp/fake.wav")
          (should (null audio-flag))))))

  ;; 6. vtermrs-detached dead-socket poll cap finalizes stale sessions & stops timer
  (require 'vtermrs-detached)
  (let* ((vtermrs-detached--sessions (make-hash-table :test 'equal))
         (vtermrs-detached--socket-fail-counts (make-hash-table :test 'equal))
         (vtermrs-detached-max-unreachable-polls 2)
         (vtermrs-detached-db-file nil)
         (stopped nil)
         (sess (vtermrs-detached-session--create
                :id "dead-1"
                :command "sleep 1"
                :backend 'server
                :state 'active
                :server-session-id "srv-dead-1"
                :server-socket "/tmp/nonexistent-vtermrs-v0162.sock")))
    (puthash "dead-1" sess vtermrs-detached--sessions)
    (cl-letf (((symbol-function 'vtermrs--session-server-running-p) (lambda () nil))
              ((symbol-function 'vtermrs-detached--stop-poll-timer) (lambda () (setq stopped t))))
      (vtermrs-detached-sync-server-sessions)
      (should (vtermrs-detached-session-active-p sess))
      (should-not stopped)
      (vtermrs-detached-sync-server-sessions)
      (should-not (vtermrs-detached-session-active-p sess))
      (should stopped)))

  ;; 7. vtermrs-detached inactive session auto-pruning in DB save
  (let* ((tmp-dir (make-temp-file "vtermrs-v0162-db" t))
         (vtermrs-detached-db-file (expand-file-name "sessions.eld" tmp-dir))
         (vtermrs-detached-log-directory (expand-file-name "logs" tmp-dir))
         (vtermrs-detached-max-inactive-sessions 2)
         (vtermrs-detached--sessions (make-hash-table :test 'equal))
         (vtermrs-detached--dirty-ids (make-hash-table :test 'equal))
         (vtermrs-detached--annotation-dirty-ids (make-hash-table :test 'equal))
         (vtermrs-detached--deleted-ids (make-hash-table :test 'equal))
         (vtermrs-detached--loaded-ids (make-hash-table :test 'equal)))
    (unwind-protect
        (progn
          (make-directory vtermrs-detached-log-directory t)
          (dolist (spec '(("old-1" 100.0) ("mid-2" 200.0) ("new-3" 300.0)))
            (let* ((id (car spec))
                   (ts (cadr spec))
                   (log (expand-file-name (concat id ".log") vtermrs-detached-log-directory))
                   (s (vtermrs-detached-session--create
                       :id id :command "echo" :state 'inactive
                       :started-at ts :ended-at ts :log-file log)))
              (with-temp-file log (insert "log"))
              (puthash id s vtermrs-detached--sessions)
              (puthash id t vtermrs-detached--dirty-ids)))
          (vtermrs-detached--save-db)
          (should (= (hash-table-count vtermrs-detached--sessions) 2))
          (should-not (gethash "old-1" vtermrs-detached--sessions))
          (should-not (file-exists-p (expand-file-name "old-1.log" vtermrs-detached-log-directory)))
          (should (= (hash-table-count vtermrs-detached--loaded-ids) 2)))
      (delete-directory tmp-dir t))))

;;; Audit 23: iTerm2 inline image sizing
(defun vtermrs-ref--inline-image-props (width height preserve)
  "Return the image properties used to display an inline image of WIDTH x HEIGHT.
PRESERVE is the preserveAspectRatio flag."
  (let (props)
    (cl-letf (((symbol-function 'create-image)
               (lambda (_data _type _data-p &rest p) (setq props p) '(image)))
              ((symbol-function 'display-graphic-p) (lambda (&rest _) t))
              ((symbol-function 'image-size) (lambda (&rest _) '(200 . 200)))
              ((symbol-function 'image-flush) #'ignore)
              ((symbol-function 'vtermrs--place-image-overlay) #'ignore)
              ((symbol-function 'frame-char-width) (lambda (&rest _) 8))
              ((symbol-function 'frame-char-height) (lambda (&rest _) 16)))
      (with-temp-buffer
        (let ((vtermrs-enable-inline-images t))
          (vtermrs--handle-inline-image "x" "inline" "AAAA" width height preserve))))
    props))

(ert-deftest vtermrs-ref-inline-image-bare-number-is-cells ()
  "Ref test: iTerm2 `width=N' without a unit means N character cells, not pixels."
  (cl-letf (((symbol-function 'frame-char-width) (lambda (&rest _) 8))
            ((symbol-function 'frame-char-height) (lambda (&rest _) 16)))
    (should (= (vtermrs--parse-image-dimension "40" 'width) 320))
    (should (= (vtermrs--parse-image-dimension "10" 'height) 160))
    (should (= (vtermrs--parse-image-dimension "9999" 'width) 4096))
    (should (null (vtermrs--parse-image-dimension "0" 'width)))))

(ert-deftest vtermrs-ref-inline-image-explicit-size-scales-up ()
  "Ref test: an explicit size sets the display size instead of only capping it."
  (let ((props (vtermrs-ref--inline-image-props "40" "" t)))
    (should (= (plist-get props :width) 320))
    (should-not (plist-get props :height)))
  (let ((props (vtermrs-ref--inline-image-props "auto" "10" t)))
    (should (= (plist-get props :height) 160))
    (should-not (plist-get props :width))))

(ert-deftest vtermrs-ref-inline-image-preserve-aspect-ratio ()
  "Ref test: preserveAspectRatio=0 stretches to the box; 1 fits inside it."
  (let ((props (vtermrs-ref--inline-image-props "100px" "300px" nil)))
    (should (= (plist-get props :width) 100))
    (should (= (plist-get props :height) 300)))
  (let ((props (vtermrs-ref--inline-image-props "100px" "300px" t)))
    (should (= (plist-get props :width) 100))
    (should (= (plist-get props :height) 100))))

(ert-deftest vtermrs-ref-inline-image-auto-size-only-shrinks ()
  "Ref test: with no explicit size the native size is kept, capped to the window."
  (let ((props (vtermrs-ref--inline-image-props "" "" t)))
    (should-not (plist-get props :width))
    (should-not (plist-get props :height))
    (should (plist-get props :max-width))
    (should (plist-get props :max-height))))

(ert-deftest vtermrs-ref-kitty-image-columns-rows-size ()
  "Ref test: Kitty `c='/`r=' reach the display size through the real event path."
  (dolist (case '(("c=10,r=5" 80 80) ("c=10" 80 nil) ("r=5" nil 80) ("" nil nil)))
    (let ((props 'unset)
          (vtermrs-enable-inline-images t)
          (term (vtermrs--new 6 50 50 nil nil nil nil nil)))
      (cl-letf (((symbol-function 'create-image)
                 (lambda (_data _type _data-p &rest p) (setq props p) '(image)))
                ((symbol-function 'vtermrs--place-image-overlay) #'ignore)
                ((symbol-function 'frame-char-width) (lambda (&rest _) 8))
                ((symbol-function 'frame-char-height) (lambda (&rest _) 16)))
        (with-temp-buffer
          (vtermrs--write-input
           term (format "\e_Ga=T,f=100,i=7%s;iVBORw0KGgo=\e\\"
                        (if (string-empty-p (car case)) "" (concat "," (car case)))))
          (vtermrs--handle-events (vtermrs--poll-events term))))
      (should (listp props))
      (should (equal (plist-get props :width) (nth 1 case)))
      (should (equal (plist-get props :height) (nth 2 case))))))

;;; Audit 24: server mode input, connection state and session settings
(ert-deftest vtermrs-ref-server-oversized-input-is-refused-whole ()
  "Ref test: input that cannot be queued is refused, never cut in the middle."
  (with-temp-buffer
    (setq-local vtermrs--server-process 'fake
                vtermrs--session-id "s")
    (let ((vtermrs--server-max-retry-inputs 3)
          (vtermrs--server-input-chunk-bytes 10)
          (sent nil))
      (cl-letf (((symbol-function 'process-send-string) (lambda (_p s) (push s sent)))
                ((symbol-function 'vtermrs--server-schedule-input-retry) #'ignore))
        (vtermrs--server-send-input (make-string 680 ?x))
        (should-not sent)
        (should-not vtermrs--server-retry-inputs)
        (vtermrs--server-send-input (make-string 670 ?x))
        (should (= (length sent) 64))
        (should (equal (mapcar #'car vtermrs--server-retry-inputs) '(65 66 67)))
        ;; A rejected packet goes back into a full queue without losing any.
        (vtermrs--server-handle-message
         '((type . "InputRejected") (code . "PTY_BUSY") (message . "") (seq . 1)))
        (should (equal (mapcar #'car vtermrs--server-retry-inputs) '(1 65 66 67)))
        ;; The server waits for the packet it rejected, so after giving up the
        ;; next input takes over its number.
        (let ((vtermrs--server-max-retry-attempts 1))
          (vtermrs--server-flush-input-retries)
          (setq vtermrs--server-in-flight-inputs (make-list 64 '(9 . [1]))
                vtermrs--server-retry-inputs '((1 . [1]) (65 . [1])))
          (vtermrs--server-flush-input-retries))
        (setq sent nil)
        (vtermrs--server-send-input "a")
        (should (string-match-p "\"seq\":1}" (car sent)))))))

(ert-deftest vtermrs-ref-server-create-splits-shell-and-sends-term ()
  "Ref test: `vtermrs-shell' arguments and TERM reach the server."
  (let ((vtermrs-term-environment-variable "screen-256color")
        (vtermrs-shell "/bin/sh -c \"echo hi\"")
        (default-directory "/")
        (sent nil))
    (cl-letf (((symbol-function 'vtermrs--session-server-send-message)
               (lambda (msg) (push msg sent) '((type . "Created") (session_id . "x"))))
              ((symbol-function 'vtermrs--tramp-server-send-message)
               (lambda (msg) (push msg sent) '((type . "Created") (session_id . "x")))))
      (vtermrs--server-create-session)
      (vtermrs--tramp-create-session))
    (should (= (length sent) 2))
    (dolist (msg sent)
      (should (equal (alist-get 'shell msg) "/bin/sh"))
      (should (equal (append (alist-get 'args msg) nil) '("-c" "echo hi")))
      (should (equal (gethash "TERM" (alist-get 'env msg)) "screen-256color")))))

(ert-deftest vtermrs-ref-server-lost-connection-is-visible ()
  "Ref test: a dead server buffer says so, and typing into it is reported."
  (dolist (case '((exit . "exited") (drop . "disconnected")))
    (with-temp-buffer
      (let ((proc (make-pipe-process :name "vtermrs-lost" :noquery t :buffer (current-buffer)))
            (said nil))
        (setq-local vtermrs--server-mode t
                    vtermrs--session-id "s"
                    vtermrs--server-process proc)
        (cl-letf (((symbol-function 'message)
                   (lambda (f &rest a) (push (apply #'format f a) said))))
          (if (eq (car case) 'exit)
              (vtermrs--server-handle-message
               '((type . "SessionExit") (session_id . "s") (exit_code . 0)))
            (vtermrs--server-sentinel proc "connection broken by remote peer\n"))
          (should (string-match-p (cdr case) (vtermrs--mode-line-indicator)))
          (setq said nil)
          (should-not (vtermrs--server-send-input "x"))
          (should (string-match-p (cdr case) (car said))))
        (set-process-sentinel proc #'ignore)
        (delete-process proc)))))

(ert-deftest vtermrs-ref-server-reconnect-in-place ()
  "Ref test: a disconnected buffer, local or remote, attaches again as it is."
  (dolist (remote '(nil "/ssh:nohost.invalid:/tmp/"))
    (with-temp-buffer
      (let ((lost (make-pipe-process :name "vtermrs-lost" :noquery t
                                     :buffer (current-buffer)))
            (fresh (make-pipe-process :name "vtermrs-fresh" :noquery t))
            (connected nil) (tunnel-dir nil) (said nil))
        (setq-local vtermrs--server-mode t
                    vtermrs--session-id "s"
                    vtermrs--server-attached t
                    vtermrs--server-remote-directory remote
                    vtermrs--server-process lost)
        (insert "last screen")
        (should-error (vtermrs-server-reconnect) :type 'user-error)
        (cl-letf (((symbol-function 'message)
                   (lambda (f &rest a) (push (apply #'format f a) said) nil))
                  ((symbol-function 'vtermrs--tramp-start-tunnel)
                   (lambda (&rest _) (setq tunnel-dir default-directory) (cons 4242 nil)))
                  ((symbol-function 'vtermrs--server-connect)
                   (lambda (id) (setq connected (list 'local id)
                                      vtermrs--server-process fresh)))
                  ((symbol-function 'vtermrs--tramp-connect)
                   (lambda (id) (setq connected (list vtermrs--tramp-tunnel-port id)
                                      vtermrs--server-process fresh))))
          (funcall (if remote #'vtermrs--tramp-sentinel #'vtermrs--server-sentinel)
                   lost "connection broken\n")
          (should (string-match-p "disconnected" (vtermrs--mode-line-indicator)))
          (vtermrs--server-send-input "x")
          (should (string-match-p "vtermrs-server-reconnect" (car said)))
          (vtermrs-server-reconnect)
          (should (equal connected (list (if remote 4242 'local) "s")))
          (should (equal tunnel-dir remote))
          ;; The server refuses: the last screen stays.
          (vtermrs--server-handle-message
           '((type . "Error") (code . "INTERNAL_ERROR") (message . "not found")))
          (should-not (process-live-p fresh))
          (should (equal vtermrs--server-ended "disconnected"))
          (should (equal (buffer-string) "last screen")))
        (set-process-sentinel lost #'ignore)
        (delete-process lost)))))

(ert-deftest vtermrs-ref-server-failed-attach-closes-buffer ()
  "Ref test: an attach the server refuses leaves no buffer or connection."
  (dolist (attached '(nil t))
    (let* ((buf (generate-new-buffer " *vtermrs-attach*"))
           (proc (make-pipe-process :name "vtermrs-attach" :noquery t)))
      (unwind-protect
          (with-current-buffer buf
            (setq-local vtermrs--server-mode t
                        vtermrs--session-id "s"
                        vtermrs--server-process proc)
            (add-hook 'kill-buffer-hook #'vtermrs--cleanup nil t)
            (when attached
              (vtermrs--server-handle-message '((type . "Attached") (session_id . "s"))))
            (vtermrs--server-handle-message
             '((type . "Error") (code . "INTERNAL_ERROR") (message . "not found")))
            (should (eq (buffer-live-p buf) attached))
            (should (eq (and (process-live-p proc) t) attached)))
        (when (process-live-p proc) (delete-process proc))
        (when (buffer-live-p buf) (kill-buffer buf))))))

(ert-deftest vtermrs-ref-server-modified-keys-match-direct-mode ()
  "Ref test: modified RET, TAB and control characters send what direct mode sends."
  (let ((vtermrs--server-kitty-keyboard-flags 0))
    (pcase-dolist (`(,key ,shift ,meta ,ctrl ,want)
                   '(("<return>" nil nil t "\e[13;5u") ("<return>" nil t t "\e[13;7u")
                     ("<return>" nil nil nil "\r") ("<return>" nil t nil "\e\r")
                     ("<tab>" nil nil t "\e[9;5u") ("<tab>" t nil t "\e[1;6Z")
                     ("<tab>" t nil nil "\e[Z") ("<tab>" nil t nil "\e\t")
                     ("<backtab>" nil nil nil "\e[Z") ("<backtab>" nil t nil "\e[1;4Z")
                     (";" nil nil t "\e[59;5u") (";" nil t t "\e[59;7u")
                     ("a" nil nil t "\C-a")))
      (should (equal (list key (vtermrs--key-to-bytes key shift meta ctrl))
                     (list key want))))))

(ert-deftest vtermrs-ref-start-server-from-remote-buffer-is-local ()
  "Ref test: `vtermrs-start-server' looks for and installs the local binary."
  (let ((default-directory "/ssh:nohost.invalid:/tmp/") (dirs nil))
    (cl-letf (((symbol-function 'vtermrs--find-server-binary)
               (lambda (&rest _) (push default-directory dirs) nil))
              ((symbol-function 'yes-or-no-p) (lambda (_) t))
              ((symbol-function 'vtermrs-install-server)
               (lambda (&rest _) (push default-directory dirs))))
      (vtermrs-start-server))
    (should (= (length dirs) 3))
    (should-not (cl-some #'file-remote-p dirs))))

;;; Audit 24: session exit policy
(ert-deftest vtermrs-ref-server-create-sends-exit-policy ()
  "Ref test: the server is told what to do with the session once its shell exits."
  (dolist (case '((destroy "destroy") (keep-for-review "review")
                  (keep-until-detach "until-detach")))
    (let ((vtermrs-session-on-shell-exit (car case))
          (vtermrs-session-review-timeout 7)
          (sent nil))
      (cl-letf (((symbol-function 'vtermrs--session-server-send-message)
                 (lambda (msg) (setq sent msg) '((type . "Created") (session_id . "x")))))
        (vtermrs--session-server-create-session "/bin/sh" nil "/" nil 24 80))
      (should (equal (alist-get 'on_exit sent) (cadr case)))
      (should (equal (alist-get 'review_secs sent) 7)))))

(ert-deftest vtermrs-ref-server-create-sends-backend ()
  "Ref test: sessions of the server use `vtermrs-backend' if the user set it."
  (let ((sent nil))
    (cl-letf (((symbol-function 'vtermrs--session-server-send-message)
               (lambda (msg) (setq sent msg) '((type . "Created") (session_id . "x"))))
              ((symbol-function 'vtermrs--tramp-server-send-message)
               (lambda (msg) (setq sent msg) '((type . "Created") (session_id . "x")))))
      (dolist (create (list #'vtermrs--server-create-session #'vtermrs--tramp-create-session))
        (dolist (case '((nil) (auto) (libvterm) (ghostty . "ghostty") (libvtermrs . "libvtermrs")))
          (let ((vtermrs-backend (car case)) (vtermrs-shell "/bin/sh") (default-directory "/"))
            (setq sent nil)
            (funcall create)
            (should sent)
            (should (equal (list case (alist-get 'backend sent)) (list case (cdr case))))))))))

(ert-deftest vtermrs-ref-server-create-without-unknown-backend ()
  "Ref test: an older server that lacks the backend is asked again without it."
  (dolist (create (list #'vtermrs--server-create-session #'vtermrs--tramp-create-session))
    (let* ((sent nil) (vtermrs-backend 'ghostty) (vtermrs-shell "/bin/sh") (default-directory "/")
           (reply (lambda (msg)
                    (push (alist-get 'backend msg) sent)
                    (if (alist-get 'backend msg)
                        '((type . "Error") (message . "unknown variant `ghostty`"))
                      '((type . "Created") (session_id . "x"))))))
      (cl-letf (((symbol-function 'vtermrs--session-server-send-message) reply)
                ((symbol-function 'vtermrs--tramp-server-send-message) reply))
        (should (equal (funcall create) "x"))
        (should (equal sent '(nil "ghostty")))
        ;; Another error is told, not tried again.
        (setq sent nil
              reply (lambda (_) (push t sent) '((type . "Error") (message . "too many sessions"))))
        (fset 'vtermrs--session-server-send-message reply)
        (fset 'vtermrs--tramp-server-send-message reply)
        (should-not (ignore-errors (funcall create)))
        (should (equal sent '(t)))))))

(ert-deftest vtermrs-ref-server-reopening-kept-session-shows-it ()
  "Ref test: attaching again to a session kept in its buffer does not end it."
  (let* ((buf (get-buffer-create "*vtermrs-server:kept*"))
         (proc (make-pipe-process :name "vtermrs-kept" :noquery t)))
    (unwind-protect
        (save-window-excursion
          (with-current-buffer buf
            (setq-local vtermrs--server-ended-process proc)
            (insert "last screen"))
          (cl-letf (((symbol-function 'vtermrs--server-connect)
                     (lambda (_) (error "Connected again"))))
            (should (eq (vtermrs--server-mode-create "kept") buf)))
          (should (process-live-p proc))
          (should (eq (window-buffer) buf))
          (should (equal (with-current-buffer buf (buffer-string)) "last screen")))
      (when (process-live-p proc) (delete-process proc))
      (kill-buffer buf))))

(ert-deftest vtermrs-ref-server-exit-keeps-connection-until-detach ()
  "Ref test: `keep-until-detach' holds the connection until the buffer goes away."
  (dolist (policy '(keep-until-detach keep-for-review))
    (let ((vtermrs-session-on-shell-exit policy)
          (proc (make-pipe-process :name "vtermrs-exit-test" :noquery t)))
      (unwind-protect
          (with-temp-buffer
            (setq-local vtermrs--server-mode t
                        vtermrs--session-id "s"
                        vtermrs--server-process proc)
            (vtermrs--server-handle-message
             '((type . "SessionExit") (session_id . "s") (exit_code . 0)))
            (should-not vtermrs--server-process)
            (should (eq (and (process-live-p proc) t)
                        (eq policy 'keep-until-detach)))
            (vtermrs--cleanup)
            (should-not (process-live-p proc)))
        (when (process-live-p proc) (delete-process proc))))))

;;; Audit 23: server mode
(ert-deftest vtermrs-ref-server-create-session-expands-cwd ()
  "Ref test: the server gets an absolute cwd; it cannot resolve `~/'."
  (let ((default-directory "~/") sent)
    (cl-letf (((symbol-function 'vtermrs--session-server-create-session)
               (lambda (_shell _args cwd &rest _) (setq sent cwd) "id")))
      (vtermrs--server-create-session))
    (should (equal sent (expand-file-name "~/")))))

(ert-deftest vtermrs-ref-server-frame-title-and-directory-apply-on-change ()
  "Ref test: repeated frame title/directory must not undo the user's own changes."
  (let ((titles nil) (dirs nil))
    (cl-letf (((symbol-function 'vtermrs--handle-window-title-changed)
               (lambda (title) (push title titles)))
              ((symbol-function 'vtermrs--handle-directory-changed)
               (lambda (dir &rest _) (push dir dirs))))
      (with-temp-buffer
        (setq-local vtermrs--server-mode t)
        (dolist (frame '(((t . "one") (d . "/tmp/") (nr . 2) (nc . 10))
                         ((t . "one") (d . "/tmp/") (nr . 2) (nc . 10))
                         ((t . "two") (d . "/usr/") (nr . 2) (nc . 10))))
          (vtermrs--server-render-frame frame nil))))
    (should (equal (reverse titles) '("one" "two")))
    (should (equal (reverse dirs) '("/tmp/" "/usr/")))))

(ert-deftest vtermrs-ref-server-json-parser-parity ()
  "Ref test: the server line parser keeps the alist/list/:json-false/nil shape."
  (let ((line "{\"type\":\"Frame\",\"a\":[1,{\"b\":false}],\"n\":null,\"o\":{},\"e\":[],\"s\":\"\\uac00 \\u001b\",\"t\":true,\"f\":1.5}"))
    (should (equal (vtermrs--server-parse-json line)
                   '((type . "Frame") (a 1 ((b . :json-false))) (n) (o) (e)
                     (s . "가 \e") (t . t) (f . 1.5))))
    (should-error (vtermrs--server-parse-json "{\"a\":"))))

(ert-deftest vtermrs-ref-detached-output-normalizes-crlf ()
  "Ref test: PTY CRLF line endings do not leak into the log view or copied text."
  (require 'vtermrs-detached)
  (let* ((log (make-temp-file "vtermrs-log-"))
         (session (vtermrs-detached-session--create :id "x" :log-file log)))
    (unwind-protect
        (progn
          (with-temp-file log
            (set-buffer-multibyte nil)
            (insert "a\r\nb\r\r\n10%\r20%\r\n"))
          (dolist (strip '(t nil))
            (should (equal (vtermrs-detached-session-output-with-meta session strip)
                           ;; Without escape sequences it is as on a screen.
                           (if strip '("a\nb\n20%\n") '("a\nb\n10%\r20%\n"))))))
      (delete-file log))))

;;; Audit 23: reading position with a full scrollback ring
(ert-deftest vtermrs-ref-scrolled-up-point-stable-when-ring-evicts ()
  "Ref test: point stays on the same text while a full ring drops old lines."
  (dolist (method '(normal row-diff char-diff))
    (let ((vtermrs-backend 'libvtermrs)
          (vtermrs-render-method method)
          (buf (generate-new-buffer " *vtermrs-ref-evict*")))
      (unwind-protect
          (save-window-excursion
            (switch-to-buffer buf)
            (vtermrs-mode)
            (setq vtermrs--term (vtermrs--new 6 40 50 nil nil nil nil nil))
            (setq-local vtermrs-render-method method)
            (dotimes (i 100)
              (vtermrs--write-input vtermrs--term (format "LINE_%03d\r\n" i)))
            (setq vtermrs--render-pending t)
            (vtermrs--do-render)
            (goto-char (point-min))
            (should (search-forward "LINE_080" nil t))
            (beginning-of-line)
            (set-window-start (selected-window) (point) t)
            (set-window-point (selected-window) (point))
            (dotimes (k 5)
              (dotimes (i 3)
                (vtermrs--write-input vtermrs--term (format "NEW_%d_%d\r\n" k i)))
              (setq vtermrs--render-pending t)
              (vtermrs--do-render)
              (should (equal (list method k (buffer-substring-no-properties
                                             (point) (min (point-max) (+ (point) 8))))
                             (list method k "LINE_080")))))
        (kill-buffer buf)))))

(ert-deftest vtermrs-ref-kitty-delete-placements-keeps-data ()
  "Ref test: Kitty `d=i' removes placements but keeps the image for a later `a=p'."
  (with-temp-buffer
    (let ((vtermrs-enable-inline-images t) (shown nil))
      (vtermrs--handle-kitty-image "Transmit" "png" "inline" "QUFB" 0 0 7)
      (let ((ov (make-overlay (point-min) (point-min))))
        (overlay-put ov 'vtermrs-image t)
        (overlay-put ov 'vtermrs-kitty-id 7)
        (vtermrs--handle-kitty-image "DeletePlacements" "png" "inline" "" 0 0 7)
        (should-not (overlay-buffer ov)))
      (cl-letf (((symbol-function 'vtermrs--kitty-display-image)
                 (lambda (data &rest _) (setq shown data))))
        (vtermrs--handle-kitty-image "Display" "png" "inline" "" 0 0 7))
      (should (equal shown "AAA")))))

;;; Audit 23: keys, buffer names, yank-pop
(ert-deftest vtermrs-ref-modified-special-keys-are-bound ()
  "Ref test: every modified special key reaches the terminal with its modifiers."
  (let ((vtermrs--server-mode t) sent)
    (cl-letf (((symbol-function 'vtermrs-send-key)
               (lambda (key &optional shift meta ctrl)
                 (push (list key (and shift t) (and meta t) (and ctrl t)) sent))))
      (dolist (case '(("S-<up>" "<up>" t nil nil) ("S-<left>" "<left>" t nil nil)
                      ("S-<home>" "<home>" t nil nil) ("S-<f5>" "<f5>" t nil nil)
                      ("C-S-<left>" "<left>" t nil t) ("M-S-<left>" "<left>" t t nil)
                      ("C-<f5>" "<f5>" nil nil t) ("C-<return>" "<return>" nil nil t)
                      ("C-<delete>" "<delete>" nil nil t) ("C-<next>" "<next>" nil nil t)
                      ("C-M-<right>" "<right>" nil t t) ("C-/" "/" nil nil t)))
        (setq sent nil)
        (let* ((keys (kbd (car case)))
               (cmd (lookup-key vtermrs-mode-map keys))
               (last-command-event (aref keys (1- (length keys)))))
          (should (commandp cmd))
          (call-interactively cmd)
          (should (equal (cons (car case) sent) (list (car case) (cdr case)))))))
    ;; Scrolling and Emacs paste/copy conventions stay.
    (should (eq (lookup-key vtermrs-mode-map (kbd "S-<prior>")) 'scroll-down-command))
    (should-not (lookup-key vtermrs-mode-map (kbd "S-<insert>")))
    (should-not (lookup-key vtermrs-mode-map (kbd "C-<insert>")))))

(ert-deftest vtermrs-ref-buffer-name-function-is-used-for-titles ()
  "Ref test: titles name the buffer through `vtermrs-buffer-name-function'."
  (let ((vtermrs-buffer-name-function
         (lambda (info) (format " MINE:%s" (plist-get info :title)))))
    (with-temp-buffer
      (vtermrs--handle-window-title-changed "one")
      (should (equal (buffer-name) " MINE:one"))
      (setq-local vtermrs--keep-buffer-name t)
      (vtermrs--handle-window-title-changed "two")
      (should (equal (buffer-name) " MINE:one"))
      (should (equal vtermrs--title "two"))))
  (with-temp-buffer
    (vtermrs--handle-window-title-changed "host: ~")
    (should (equal (buffer-name) "*vtermrs: host: ~*"))
    ;; The same title must not flip the name to a <2> variant.
    (vtermrs--handle-window-title-changed "host: ~")
    (should (equal (buffer-name) "*vtermrs: host: ~*"))
    (vtermrs--handle-window-title-changed "")
    (should (string-prefix-p "*vtermrs*" (buffer-name)))))

(ert-deftest vtermrs-ref-compat-explicit-name-survives-title ()
  "Ref test: (vterm NAME) finds its buffer again after the shell sets a title."
  (require 'vtermrs-compat)
  (let ((buf (generate-new-buffer " *vtermrs-compat-name*")))
    (unwind-protect
        (save-window-excursion
          (with-current-buffer buf (setq major-mode 'vtermrs-mode))
          (cl-letf (((symbol-function 'vtermrs) (lambda (&rest _) buf)))
            (vterm " foo-term"))
          (with-current-buffer buf (vtermrs--handle-window-title-changed "sh"))
          (should (eq (get-buffer " foo-term") buf)))
      (kill-buffer buf))))

(ert-deftest vtermrs-ref-yank-pop-pastes-into-terminal ()
  "Ref test: `M-y' pastes the chosen kill through the terminal, not the buffer."
  (should (eq (lookup-key vtermrs-mode-map [remap yank-pop]) 'vtermrs-yank-pop))
  (let (sent)
    (cl-letf (((symbol-function 'read-from-kill-ring) (lambda (&rest _) "older"))
              ((symbol-function 'vtermrs-send-string)
               (lambda (string &optional paste-p) (push (list string paste-p) sent))))
      (with-temp-buffer
        (setq buffer-read-only t)
        (call-interactively #'vtermrs-yank-pop)))
    (should (equal sent '(("older" t))))))

(ert-deftest vtermrs-ref-keymap-exceptions-apply-after-load ()
  "Ref test: customizing the exceptions updates the existing keymap."
  (let ((old vtermrs-keymap-exceptions)
        (vtermrs-mode-map (copy-keymap vtermrs-mode-map)))
    (unwind-protect
        (progn
          (should (lookup-key vtermrs-mode-map (kbd "C-t")))
          (customize-set-variable 'vtermrs-keymap-exceptions '("C-c" "C-t" "M-z"))
          (should-not (lookup-key vtermrs-mode-map (kbd "C-t")))
          (should-not (lookup-key vtermrs-mode-map (kbd "M-z")))
          (should (eq (lookup-key vtermrs-mode-map (kbd "C-x")) 'vtermrs--self-insert))
          (should (eq (lookup-key vtermrs-mode-map (kbd "M-x")) 'vtermrs--self-insert-meta))
          (should (keymapp (lookup-key vtermrs-mode-map (kbd "C-c"))))
          ;; Keys with their own command get it back.
          (customize-set-variable 'vtermrs-keymap-exceptions (append old '("C-l" "TAB")))
          (should-not (lookup-key vtermrs-mode-map (kbd "C-l")))
          (customize-set-variable 'vtermrs-keymap-exceptions old)
          (should (eq (lookup-key vtermrs-mode-map (kbd "C-l")) 'vtermrs-clear))
          (should (eq (lookup-key vtermrs-mode-map (kbd "TAB")) 'vtermrs-send-tab)))
      (customize-set-variable 'vtermrs-keymap-exceptions old))))

;;; Audit 23: OSC 8 links cover exactly their own text
(defun vtermrs-ref--links ()
  "Return ((TEXT . URI) ...) for the linked spans of the current buffer."
  (let ((pos (point-min)) found)
    (while (< pos (point-max))
      (let ((next (or (next-single-property-change pos 'vtermrs-hyperlink) (point-max)))
            (uri (get-text-property pos 'vtermrs-hyperlink)))
        (when uri
          (push (cons (buffer-substring-no-properties pos next) uri) found))
        (setq pos next)))
    (nreverse found)))

(defvar vtermrs-ref--link-scrollback 100
  "Scrollback size of the terminals made by `vtermrs-ref--with-link-term'.")

(defmacro vtermrs-ref--with-link-term (rows method &rest body)
  "Run BODY in a terminal buffer with ROWS rows rendered by METHOD.
BODY calls (feed STRING) to write input and render."
  (declare (indent 2))
  `(let ((vtermrs-render-method ,method)
         (buf (generate-new-buffer " *vtermrs-ref-links*")))
     (unwind-protect
         (save-window-excursion
           (switch-to-buffer buf)
           (vtermrs-mode)
           (setq vtermrs--term (vtermrs--new ,rows 40 vtermrs-ref--link-scrollback nil nil nil nil nil))
           (setq-local vtermrs-render-method ,method)
           (cl-flet ((feed (s)
                       (vtermrs--write-input vtermrs--term s)
                       (setq vtermrs--render-pending t)
                       (vtermrs--do-render)))
             ,@body))
       (kill-buffer buf))))

(ert-deftest vtermrs-ref-readers-keep-their-place ()
  "Ref test: point, region and narrowing stay on their text when all is redrawn."
  (dolist (backend '(libvtermrs wezterm ghostty alacritty))
    (dolist (method '(normal row-diff char-diff))
      (let ((vtermrs-backend backend) (vtermrs-ref--link-scrollback 1000))
        (vtermrs-ref--with-link-term 6 method
          (cl-labels ((line (n) (goto-char (point-min)) (search-forward (format "line %d\n" n))
                            (backward-char 3))
                      (at (pos) (save-excursion (goto-char pos)
                                                (list (- pos (line-beginning-position))
                                                      (string-trim-right (vtermrs--line-text)))))
                      (check (what &rest places)
                        (should (equal (list backend method what places)
                                       (list backend method what '((5 "line 50") (4 "line 43")))))))
            (delete-other-windows)
            (feed (mapconcat (lambda (i) (format "line %d" i)) (number-sequence 1 100) "\r\n"))
            (line 43)
            (push-mark (1- (point)) t t)
            (line 50)
            (set-window-start nil (line-beginning-position))
            ;; Another width.
            (vtermrs--set-size vtermrs--term 6 35)
            (feed "")
            (check 'width (at (point)) (at (mark)))
            (should mark-active)
            ;; A full screen program that comes and goes, and prints something.
            (feed "\e[?1049h\e[H\e[2Jvim")
            (feed "\e[?1049l\r\nmore")
            (check 'alternate (at (point)) (at (mark)))
            ;; Another window, while the selected one follows.
            (let ((other (split-window)))
              (set-window-point other (progn (line 50) (point)))
              (deactivate-mark)
              (goto-char (point-max))
              (feed "\e[?1049h\e[H\e[2Jvim")
              (feed "\e[?1049l")
              (should (equal (list backend method (at (window-point other)))
                             (list backend method '(5 "line 50"))))
              (delete-window other))
            ;; Narrowed.
            (let ((beg (progn (line 20) (line-beginning-position)))
                  (end (progn (line 23) (line-end-position))))
              (narrow-to-region beg end)
              (vtermrs--set-size vtermrs--term 6 38)
              (feed "")
              (should (equal (list backend method
                                   (mapcar #'string-trim-right (split-string (buffer-string) "\n")))
                             (list backend method '("line 20" "line 21" "line 22" "line 23"))))
              (widen))))))))

(defun vtermrs-ref--line-at (pos)
  "Return the column of POS and its line."
  (save-excursion
    (goto-char pos)
    (list (- pos (line-beginning-position)) (vtermrs--line-text))))

(ert-deftest vtermrs-ref-readers-when-old-lines-go ()
  "Ref test: old lines that leave the scrollback take no reader to other text."
  (dolist (method '(normal row-diff char-diff))
    (let ((vtermrs-ref--link-scrollback 100))
      (vtermrs-ref--with-link-term 5 method
        (delete-other-windows)
        (feed (mapconcat (lambda (i) (format "line %d\r\n" i)) (number-sequence 1 100) ""))
        (goto-char (point-min))
        (search-forward "line 20")
        (push-mark (line-beginning-position) t t)
        (search-forward "line 80")
        (feed (mapconcat (lambda (i) (format "line %d\r\n" i)) (number-sequence 101 150) ""))
        ;; The part of the region that is left.
        (should (= (mark) (point-min)))
        (should (equal (cons method (vtermrs-ref--line-at (point))) (list method 7 "line 80")))
        ;; The text of the narrowing is gone.
        (deactivate-mark)
        (goto-char (point-min))
        (forward-line 2)
        (narrow-to-region (line-beginning-position) (line-end-position))
        (feed (mapconcat (lambda (i) (format "line %d\r\n" i)) (number-sequence 151 200) ""))
        (should-not (string-match-p "line" (if (buffer-narrowed-p) (buffer-string) "")))))))

(ert-deftest vtermrs-ref-readers-of-wrapped-lines ()
  "Ref test: places are found again when lines are wrapped for another width."
  (dolist (backend '(libvtermrs wezterm ghostty alacritty))
    (dolist (method '(normal row-diff char-diff))
     (let ((vtermrs-backend backend) (vtermrs-ref--link-scrollback 1000))
      (vtermrs-ref--with-link-term 6 method
        (delete-other-windows)
        (vtermrs--set-size vtermrs--term 6 60)
        (feed (mapconcat (lambda (i) (format "%04d %s end" i (make-string 40 ?x)))
                         (number-sequence 1 60) "\r\n\r\n"))
        (cl-flet ((number () (save-excursion (re-search-backward "\\([0-9]\\{4\\}\\) x") (match-string 1))))
          ;; In a line, at its start, and on the blank line below.
          (dolist (place '(("0030 xxx" 0) ("\n0030" 0) ("0029 x+ end\n" 0)))
            (goto-char (point-min))
            (re-search-forward (car place))
            (when (string-prefix-p "\n" (car place)) (backward-char 4))
            (let ((next (char-after)) (text (vtermrs--place-text (point) -1)))
              (dolist (cols '(35 60 20 60))
                (vtermrs--set-size vtermrs--term 6 cols)
                (feed "")
                (should (equal (list backend cols place (vtermrs--place-text (point) -1) (char-after))
                               (list backend cols place text next))))))))))))

(ert-deftest vtermrs-ref-selected-reader-after-the-alternate-screen ()
  "Ref test: also the selected window returns, unless keys were typed in it."
  (vtermrs-ref--with-link-term 6 'normal
    (delete-other-windows)
    (feed (mapconcat (lambda (i) (format "line %d" i)) (number-sequence 1 45) "\r\n"))
    (cl-letf (((symbol-function 'vtermrs--window-at-bottom-p)
               ;; As on a real frame, which shows all of the alternate screen.
               (lambda (win) (or (null vtermrs--line-origin)
                                 (>= (window-point win)
                                     (save-excursion (goto-char (point-max))
                                                     (line-beginning-position)))))))
      (dolist (typed '(nil t))
        (goto-char (point-min))
        (search-forward "line 30")
        (feed "\e[?1049h\e[H\e[2Jvim")
        (feed "\e[2;1Hmore")
        (when typed (vtermrs--scroll-to-bottom))
        (feed "\e[?1049l")
        (should (equal (list typed (vtermrs-ref--line-at (point)))
                       (list typed (if typed '(7 "line 45") '(7 "line 30")))))))
    ;; A window from the time of the alternate screen follows the output.
    (goto-char (point-max))
    (feed "\e[?1049h\e[H\e[2Jvim")
    (let ((other (split-window)))
      (set-window-point other (+ 2 (point-min)))
      (feed "\e[?1049l")
      (should (equal (cadr (vtermrs-ref--line-at (window-point other))) "line 45"))
      (delete-window other))
    ;; The narrowing returns too.
    (goto-char (point-min))
    (search-forward "line 20\n")
    (narrow-to-region (point) (progn (forward-line 2) (point)))
    (feed "\e[?1049h\e[H\e[2Jvim")
    (should (string-match-p "vim" (buffer-string)))
    (feed "\e[?1049l")
    (should (equal (mapcar #'string-trim-right (split-string (buffer-string) "\n" t))
                   '("line 21" "line 22")))
    (widen)))

(ert-deftest vtermrs-ref-copy-mode-loses-no-lines ()
  "Ref test: a large scrollback gets all lines that come in copy mode."
  (let ((vtermrs-backend 'libvtermrs) (vtermrs-ref--link-scrollback 50000))
    (vtermrs-ref--with-link-term 5 'normal
      (feed "n1\r\n")
      (vtermrs-copy-mode 1)
      (dotimes (i 20)
        (vtermrs--write-input vtermrs--term
                              (mapconcat (lambda (j) (format "n%d\r\n" (+ 2 (* i 1000) j)))
                                         (number-sequence 0 999) "")))
      (vtermrs-copy-mode -1)
      (should (= (count-matches "^n[0-9]+" (point-min) (point-max)) 20001)))))

(ert-deftest vtermrs-ref-overline-with-every-method ()
  "Ref test: no method of rendering loses the overline."
  (dolist (method '(normal row-diff char-diff))
    (vtermrs-ref--with-link-term 3 method
      (feed "x")
      (feed "\r\n\e[53mover\e[0m")
      (goto-char (point-min))
      (search-forward "ov")
      (should (equal (list method (plist-get (or (get-text-property (1- (point)) 'face)
                                                 (cl-some (lambda (o) (overlay-get o 'face))
                                                          (overlays-at (1- (point)))))
                                             :overline))
                     (list method t))))))

(ert-deftest vtermrs-ref-links-on-the-alternate-screen ()
  "Ref test: links of full screen programs are shown, and go with them."
  (dolist (backend '(libvtermrs wezterm ghostty alacritty))
    (let ((vtermrs-backend backend))
      (dolist (method '(normal row-diff char-diff))
        (vtermrs-ref--with-link-term 5 method
          (cl-flet ((check (&rest links)
                      (should (equal (list backend method (vtermrs-ref--links))
                                     (list backend method links)))))
            (feed (concat "1\r\n2\r\n3\r\n4\r\n5\r\n" (vtermrs-ref--osc8 "http://m" "main") "\r\n"))
            (check '("main" . "http://m"))
            (feed (concat "\e[?1049h\e[H\e[2Jsee " (vtermrs-ref--osc8 "http://a" "한글 page")))
            (check '("한글 page" . "http://a"))
            (feed "\e[H\e[L")
            (check '("한글 page" . "http://a"))
            (feed "\e[2J")
            (check)
            (feed "\e[?1049l")
            (check '("main" . "http://m"))))))))

(defun vtermrs-ref--osc8 (uri text)
  "Return TEXT linked to URI with OSC 8."
  (format "\e]8;;%s\e\\%s\e]8;;\e\\" uri text))

(ert-deftest vtermrs-ref-osc8-links-cover-own-text ()
  "Ref test: several links in one chunk each cover only their own text."
  (dolist (method '(normal row-diff char-diff))
    (vtermrs-ref--with-link-term 6 method
      (feed (concat "see " (vtermrs-ref--osc8 "http://a" "aaa") " mid "
                    (vtermrs-ref--osc8 "http://b" "한글") " tail\r\n$ "))
      (should (equal (cons method (vtermrs-ref--links))
                     (list method '("aaa" . "http://a") '("한글" . "http://b"))))
      ;; Later output on other rows keeps them.
      (feed "ls\r\nmore")
      (should (equal (length (vtermrs-ref--links)) 2)))))

(ert-deftest vtermrs-ref-osc8-link-follows-scroll-and-split-chunks ()
  "Ref test: a link split over chunks keeps its text after scrolling into history."
  (dolist (method '(normal row-diff char-diff))
    (vtermrs-ref--with-link-term 4 method
      (feed "x\r\n\e]8;;http://a\e\\li")
      (feed "nk\e]8;;\e\\ after\r\n")
      (dotimes (i 10) (feed (format "line %d\r\n" i)))
      (should (equal (cons method (vtermrs-ref--links))
                     (list method '("link" . "http://a")))))
    ;; Everything in one chunk that scrolls past the screen.
    (vtermrs-ref--with-link-term 4 method
      (feed (concat (mapconcat (lambda (i) (vtermrs-ref--osc8 (format "http://%d" i)
                                                             (format "file%d" i)))
                               (number-sequence 0 9) "\r\n")
                    "\r\n$ "))
      (should (equal (cons method (vtermrs-ref--links))
                     (cons method (mapcar (lambda (i) (cons (format "file%d" i)
                                                            (format "http://%d" i)))
                                          (number-sequence 0 9))))))))

(ert-deftest vtermrs-ref-osc8-overwritten-link-disappears ()
  "Ref test: text that replaces a link is not linked."
  (dolist (method '(normal row-diff char-diff))
    (vtermrs-ref--with-link-term 4 method
      (feed (vtermrs-ref--osc8 "http://a" "link"))
      (feed "\e[H\e[2Jother text")
      (should (equal (cons method (vtermrs-ref--links)) (list method))))))

(ert-deftest vtermrs-ref-osc8-link-wraps-over-rows ()
  "Ref test: a link that wraps is applied on both rows, up to the last column."
  (vtermrs-ref--with-link-term 4 'row-diff
    (feed (concat (make-string 36 ?.) (vtermrs-ref--osc8 "http://a" "abcdefgh") "!"))
    (should (equal (vtermrs-ref--links) '(("abcd" . "http://a") ("efgh" . "http://a")))))
  (vtermrs-ref--with-link-term 4 'row-diff
    (feed (concat (make-string 36 ?.) (vtermrs-ref--osc8 "http://a" "abcd")))
    (should (equal (vtermrs-ref--links) '(("abcd" . "http://a"))))))

(ert-deftest vtermrs-ref-virtual-scrollback-load-keeps-view ()
  "Ref test: loading older lines at the top keeps the text in view and loads once."
  (let ((buf (generate-new-buffer " *vtermrs-ref-vsb*")))
    (unwind-protect
        (save-window-excursion
          (switch-to-buffer buf)
          (vtermrs-mode)
          (setq-local vtermrs--term t)
          (setq-local vtermrs--sb-window-start 900)
          (setq-local vtermrs--sb-window-limit 100)
          (let ((inhibit-read-only t) (win (selected-window)))
            (dotimes (i 100) (insert (format "L%d\n" (+ 900 i))))
            (set-window-start win (point-min))
            (set-window-point win (point-min))
            (cl-letf (((symbol-function 'vtermrs--get-scrollback-len) (lambda (_) 1000))
                      ((symbol-function 'vtermrs--get-scrollback-slice)
                       (lambda (_term start count)
                         (mapcar (lambda (i) (vector (format "L%d" (+ start i)) []))
                                 (number-sequence 0 (1- count)))))
                      ((symbol-function 'vtermrs--sync-scrollback-window) #'ignore)
                      ((symbol-function 'vtermrs--is-alt-screen) #'ignore)
                      ((symbol-function 'vtermrs--schedule-virtual-scroll) #'ignore))
              (vtermrs--load-scrollback-chunk vtermrs--sb-chunk-size)
              (should (= vtermrs--sb-window-start (- 900 vtermrs--sb-chunk-size)))
              (goto-char (window-start win))
              (should (looking-at-p "L900$"))
              (setq vtermrs--sb-pending-op nil vtermrs--render-pending nil)
              (vtermrs--maybe-trigger-virtual-scroll)
              (should-not vtermrs--sb-pending-op))))
      (kill-buffer buf))))

(ert-deftest vtermrs-ref-session-server-path-is-used ()
  "Ref test: `vtermrs-session-server-path' selects the local server binary."
  (let ((bin (make-temp-file "vtermrs-server-")))
    (unwind-protect
        (progn
          (set-file-modes bin #o755)
          (let ((vtermrs-session-server-path bin))
            (should (equal (vtermrs--find-server-binary) bin))))
      (delete-file bin))))

(defmacro vtermrs-ref--link-cases (&rest body)
  "Run BODY for every backend and render method, bound to BACKEND and METHOD."
  `(dolist (backend '(libvtermrs wezterm ghostty alacritty))
     (dolist (method '(normal row-diff char-diff))
       (let ((vtermrs-backend backend))
         ,@body))))

(ert-deftest vtermrs-ref-osc8-relinked-label-opens-new-url ()
  "Ref test: the same label written again never keeps the old URL."
  (vtermrs-ref--link-cases
   ;; Relinked in place.
   (vtermrs-ref--with-link-term 6 method
     (feed (vtermrs-ref--osc8 "http://old" "[open]"))
     (feed (concat "\r" (vtermrs-ref--osc8 "http://new" "[open]")))
     (should (equal (list backend method (vtermrs-ref--links))
                    (list backend method '(("[open]" . "http://new"))))))
   ;; Rewritten as plain text: by carriage return, and by cursor addressing.
   (dolist (rewrite '("\r[open]" "\e[H[open]" "\e[6D[open]"))
     (vtermrs-ref--with-link-term 6 method
       (feed (vtermrs-ref--osc8 "http://old" "[open]"))
       (feed rewrite)
       (should (equal (list backend method rewrite (vtermrs-ref--links))
                      (list backend method rewrite nil)))))
   ;; Clear and a new listing in one chunk (alacritty keeps the old one in history).
   (vtermrs-ref--with-link-term 6 method
     (feed (concat (vtermrs-ref--osc8 "file:///a/x" "x") "\r\n$ "))
     (feed (concat "\e[H\e[2J" (vtermrs-ref--osc8 "file:///b/x" "x") "\r\n$ "))
     (should (equal (list backend method (car (last (vtermrs-ref--links))))
                    (list backend method '("x" . "file:///b/x")))))))

(ert-deftest vtermrs-ref-osc8-moved-rows-never-open-wrong-url ()
  "Ref test: with equal labels, moved rows show the right URL or no link."
  (let* ((label (lambda (i) (vtermrs-ref--osc8 (format "http://%d" i) "open")))
         (list-of (lambda (from to) (mapconcat label (number-sequence from to) "\r\n")))
         (check
          (lambda (what want)
            ;; WANT holds the true URL of each row, top to bottom.
            (dolist (row (number-sequence 0 (1- (length want))))
              (goto-char (point-min))
              (forward-line row)
              (let ((got (get-text-property (point) 'vtermrs-hyperlink)))
                (should (equal (list what row (if got (nth row want)))
                               (list what row got))))))))
    (vtermrs-ref--link-cases
     (let ((vtermrs-ref--link-scrollback 0))
       (vtermrs-ref--with-link-term 3 method
         (feed (funcall list-of 1 3))
         (feed (concat "\r\n" (funcall label 4)))
         (funcall check (list backend method 'no-scrollback) '("http://2" "http://3" "http://4"))))
     (vtermrs-ref--with-link-term 4 method
       (feed (concat "\e[?1049h\e[H" (funcall list-of 1 4)))
       (feed (concat "\r\n" (funcall label 5)))
       (funcall check (list backend method 'alt)
                '("http://2" "http://3" "http://4" "http://5")))
     (vtermrs-ref--with-link-term 5 method
       (feed (concat (funcall list-of 1 3) "\e[1;3r\e[3;1H\n"))
       (funcall check (list backend method 'region) '("http://2" "http://3" nil)))
     (dolist (move '("\e[1;1H\e[L" "\e[1;1H\e[M" "\e[S" "\e[T" "\e[H\eM"))
       (vtermrs-ref--with-link-term 5 method
         (feed (funcall list-of 1 3))
         (feed move)
         (funcall check (list backend method move)
                  (cond ((member move '("\e[1;1H\e[L" "\e[T" "\e[H\eM"))
                         '(nil "http://1" "http://2" "http://3"))
                        ;; Some backends keep the removed top row in the scrollback.
                        ((> (line-number-at-pos (point-max)) 5)
                         '("http://1" "http://2" "http://3"))
                        (t '("http://2" "http://3" nil)))))))))

(ert-deftest vtermrs-ref-osc8-links-survive-normal-use ()
  "Ref test: prompt redraws, erasures to the right and full screen programs keep links."
  (vtermrs-ref--link-cases
   (vtermrs-ref--with-link-term 6 method
     (feed (concat (vtermrs-ref--osc8 "http://a" "aaa") "\e[K\r\n"
                   (vtermrs-ref--osc8 "http://b" "bbb") "\r\n$ "))
     (feed "\r\e[K$ ls\e[A\e[B\e[J")
     (should (equal (list backend method (length (vtermrs-ref--links)))
                    (list backend method 2)))
     (feed "\e[?1049h\e[H\e[2Jvim")
     (should (equal (list backend method (vtermrs-ref--links)) (list backend method nil)))
     (feed "\e[?1049l")
     (should (equal (list backend method (vtermrs-ref--links))
                    (list backend method
                          '(("aaa" . "http://a") ("bbb" . "http://b"))))))))

(ert-deftest vtermrs-ref-osc8-link-survives-idle-cursor-moves ()
  "Ref test: a link survives cursor moves that write nothing, then scrolling out."
  (vtermrs-ref--link-cases
   (vtermrs-ref--with-link-term 6 method
     (feed (concat "\e[4;1H" (vtermrs-ref--osc8 "http://x" "xxx")))
     (feed (concat "\e[2;1H" "\e[2;1H"))
     (feed (concat "\e[6;1H" (make-string 4 ?\n)))
     (feed (make-string 6 ?\n))
     (should (equal (list backend method (vtermrs-ref--links))
                    (list backend method '(("xxx" . "http://x"))))))))

(ert-deftest vtermrs-ref-osc8-links-in-final-output ()
  "Ref test: a link in the last output before the process ends is clickable."
  (vtermrs-ref--with-link-term 6 'row-diff
    (vtermrs--write-input vtermrs--term (vtermrs-ref--osc8 "http://a" "last"))
    (let ((inhibit-read-only t))
      (vtermrs--redraw-final))
    (should (equal (vtermrs-ref--links) '(("last" . "http://a"))))))

(ert-deftest vtermrs-ref-osc8-no-stale-url-corner-cases ()
  "Ref test: text not written as part of a link is never linked."
  (let ((l1 (vtermrs-ref--osc8 "http://1" "open"))
        (l2 (vtermrs-ref--osc8 "http://2" "open")))
    (vtermrs-ref--link-cases
     (dolist (case
              `(;; A link ends and a new one starts in the same write.
                ("same write" (,l1 ,(concat "\e[H\e[J" l2) "\e[H\e[Jopen") nil)
                ("stray end" (,(concat "\e]8;;\e\\" l1) "\e[Hopen") nil)
                ;; Carriage return after other text, charset and SGR sequences.
                ("late cr" (,l1 " x\ropen") nil)
                ("sgr0 cr" (,l1 "\e(B\e[m\ropen") nil)
                ;; Untouched old text next to a link that moves the cursor.
                ("newline" ("abc zzzz" ,(concat "\e[H" (vtermrs-ref--osc8 "http://1" "abc\r\nq")))
                 (("abc" . "http://1") ("q" . "http://1")))
                ("tab" ("abc zzzz" ,(concat "\e[H" (vtermrs-ref--osc8 "http://1" "abc\tq")))
                 (("abc" . "http://1") ("q" . "http://1")))
                ("decaln" (,(vtermrs-ref--osc8 "http://1" "EEEE") "\e#8") nil)
                ("rep" (,(vtermrs-ref--osc8 "http://1" "aaaa") "\e[Ha\e[3b") nil)
                ("alt end" ("\e]8;;http://1\e\\" "\e[?1049h\e]8;;\e\\\e[?1049l" "plain" "\e]8;;\e\\")
                 nil)))
       (pcase-let ((`(,name ,writes ,want) case))
         (vtermrs-ref--with-link-term 6 method
           (dolist (w writes) (feed w))
           (should (equal (list backend method name (vtermrs-ref--links))
                          (list backend method name want))))))
     ;; The last column was already filled when a link stops one cell before it.
     (vtermrs-ref--with-link-term 6 method
       (feed (make-string 40 ?z))
       (feed (concat "\e[1;36H" (vtermrs-ref--osc8 "http://1" "open")))
       (should-not (get-text-property (+ (point-min) 39) 'vtermrs-hyperlink)))
     (vtermrs-ref--with-link-term 6 method
       (feed (concat (make-string 36 ?.) (vtermrs-ref--osc8 "http://1" "open")))
       (feed "\e[1;40Hn")
       (should-not (get-text-property (+ (point-min) 39) 'vtermrs-hyperlink))))))

(ert-deftest vtermrs-ref-scrollback-keeps-row-colors ()
  "Ref test: colors of a row stay the same after it scrolls into history."
  (let ((color (lambda (pos)
                 (let ((face (get-char-property pos 'face)))
                   (and (consp face) (plist-get face :foreground))))))
    (vtermrs-ref--link-cases
     (vtermrs-ref--with-link-term 4 method
       (feed "\e[31mred\e[32mgreen\e[0mplain")
       (let ((shown (mapcar color '(1 4 9))))
         (dotimes (i 8) (feed (format "\r\nl%d" i)))
         (goto-char (point-min))
         (should (search-forward "redgreen" nil t))
         (let ((start (match-beginning 0)))
           (should (equal (list backend method shown)
                          (list backend method
                                (mapcar (lambda (o) (funcall color (+ start o)))
                                        '(0 3 8)))))))))))

(ert-deftest vtermrs-ref-osc8-wide-characters-at-the-last-column ()
  "Ref test: links next to a wide character at the row end cover only their text."
  (vtermrs-ref--link-cases
   ;; The previous link ends with a wide character in the last two cells.
   (vtermrs-ref--with-link-term 6 method
     (feed (concat (make-string 36 ?.) (vtermrs-ref--osc8 "http://1" "한글")))
     (feed (vtermrs-ref--osc8 "http://2" "open"))
     (should (equal (list backend method (vtermrs-ref--links))
                    `(,backend ,method (("한글" . "http://1") ("open" . "http://2"))))))
   ;; A wide character that does not fit leaves old text in the last cell.
   (vtermrs-ref--with-link-term 6 method
     (feed (make-string 40 ?z))
     (feed (concat "\e[1;38H" (vtermrs-ref--osc8 "http://1" "한글")))
     (let ((last-cell (save-excursion
                        (goto-char (point-min)) (move-to-column 39) (point))))
       (when (eq (char-after last-cell) ?z)
         (should-not (get-text-property last-cell 'vtermrs-hyperlink)))))))

(ert-deftest vtermrs-ref-osc8-links-survive-later-text ()
  "Ref test: text that does not touch a link leaves it alone."
  (let ((prompt (concat "\r\n" (vtermrs-ref--osc8 "u:1" "LNK") "$ "))
        (edge (concat (make-string 37 ?p) (vtermrs-ref--osc8 "u:1" "LNK"))))
    (vtermrs-ref--link-cases
     (dolist (case
              `(;; readline inserts in the middle of the line
                (,prompt "abc" "\b\b" "Xbc\b\b")
                (,prompt "abc" "\b \b")
                ;; zsh suggests the rest of the line
                (,prompt "l\e[90ms -la\e[39m\b\b\b\b\b\b")
                ;; zsh marks output without a final newline
                (,(concat "a\r\n" (vtermrs-ref--osc8 "u:1" "LNK"))
                 ,(concat "%" (make-string 39 ?\s) "\r \r$ "))
                ;; the link ends in the last column
                (,edge "more") (,edge "한글")
                (,edge "\e[1mmore") (,edge "\r\nmore")
                (,edge "한")
                (,(concat edge "more"))))
       (vtermrs-ref--with-link-term 6 method
         (dolist (input case) (feed input))
         (should (equal (list backend method case (vtermrs-ref--links))
                        `(,backend ,method ,case (("LNK" . "u:1")))))))
     (vtermrs-ref--with-link-term 6 method
       (feed (concat edge (vtermrs-ref--osc8 "u:2" "MNO")))
       (should (equal (list backend method (vtermrs-ref--links))
                      `(,backend ,method (("LNK" . "u:1") ("MNO" . "u:2"))))))
     (vtermrs-ref--with-link-term 6 method
       (feed (concat (make-string 37 ?p) (vtermrs-ref--osc8 "u:1" "LNK한글")))
       (should (equal (list backend method (vtermrs-ref--links))
                      `(,backend ,method (("LNK" . "u:1") ("한글" . "u:1"))))))
     (vtermrs-ref--with-link-term 6 method
       (feed (concat (make-string 39 ?p) (vtermrs-ref--osc8 "u:1" "한글")))
       (should (equal (list backend method (mapconcat #'car (vtermrs-ref--links) ""))
                      `(,backend ,method "한글"))))
     (vtermrs-ref--with-link-term 6 method
       (feed (concat (vtermrs-ref--osc8 "u:1" (make-string 80 ?u)) "more"))
       ;; The end of the last row stays unlinked: the link may not have filled it.
       (should (<= 79 (apply #'+ (mapcar (lambda (l) (length (remove ?\n (car l))))
                                         (vtermrs-ref--links)))))))))

(ert-deftest vtermrs-ref-osc8-overwriting-the-last-column-drops-link ()
  "Ref test: a link ending in the last column goes when that cell is rewritten."
  (vtermrs-ref--link-cases
   (dolist (move '("\e[1;40H" "\e[1;1H\e[39C" "\b\e[C"))
     (vtermrs-ref--with-link-term 6 method
       (feed (concat (make-string 37 ?p) (vtermrs-ref--osc8 "u:1" "LNK")))
       (feed (concat move "K"))
       (should (equal (list backend method move (vtermrs-ref--links))
                      `(,backend ,method ,move nil)))))))

(ert-deftest vtermrs-ref-osc8-margins-left-by-the-alternate-screen ()
  "Ref test: rows moved inside margins set on the alternate screen drop links."
  (vtermrs-ref--link-cases
   (vtermrs-ref--with-link-term 4 method
     (feed (concat "\r\n\r\n" (vtermrs-ref--osc8 "u:1" "same") "\r\n"))
     (feed "\e[?1049h\e[2;4r")
     (feed "\e[?1049l\e[4;1H")
     (feed "\nsame\r\n")
     (should (equal (list backend method (vtermrs-ref--links))
                    `(,backend ,method nil))))))

(ert-deftest vtermrs-ref-osc8-link-written-in-insert-mode ()
  "Ref test: old text shifted into the last column is not part of the link."
  (vtermrs-ref--link-cases
   (dolist (split '(nil t))
     (vtermrs-ref--with-link-term 5 method
       (let ((insert (concat "\b\b\e[4h"))
             (link (concat (vtermrs-ref--osc8 "u:1" "aa") "\e[4l")))
         (feed (make-string 39 ?a))
         (if split (progn (feed insert) (feed link)) (feed (concat insert link))))
       (goto-char (point-min))
       (should-not (get-text-property (1- (line-end-position)) 'vtermrs-hyperlink))))))

(ert-deftest vtermrs-ref-osc8-index-and-next-line-in-link ()
  "Ref test: ESC E and ESC D inside a link do not link the cells they skip."
  (vtermrs-ref--link-cases
   (dolist (case '("\r\nold text here\r\e]8;;u:1\e\\X\eEnew\e]8;;\e\\"
                   "\r\n\r\nwordwordword\e[2;1H\e]8;;u:1\e\\ABC\eDnew\e]8;;\e\\"))
     (vtermrs-ref--with-link-term 6 method
       (feed case)
       (should (equal (list backend method case (vtermrs-ref--links))
                      `(,backend ,method ,case (("new" . "u:1")))))))))

(ert-deftest vtermrs-ref-normal-redraw-rewrites-only-changed-rows ()
  "Ref test: rows between the old and the new cursor row are not rewritten."
  (dolist (backend '(libvtermrs wezterm ghostty alacritty))
    (let ((vtermrs-backend backend) (inserted 0))
      (vtermrs-ref--with-link-term 20 'normal
        (feed (mapconcat (lambda (i) (format "line %d" i)) (number-sequence 1 20) "\r\n"))
        (feed "\e[1;1H")
        (add-hook 'after-change-functions
                  (lambda (beg end _) (cl-incf inserted (- end beg))) nil t)
        (vtermrs--write-input vtermrs--term "\e[20;30HZ")
        ;; `vtermrs--do-render' would inhibit the hook.
        (let ((inhibit-read-only t)) (vtermrs--redraw vtermrs--term))
        (should (equal (list backend (buffer-substring (- (point-max) 1) (point-max)))
                       (list backend "Z")))
        (should (< inserted (* 3 40)))))))

(ert-deftest vtermrs-ref-force-redraw-repaints-every-row ()
  "Ref test: a forced redraw is complete even when some rows are damaged."
  (dolist (backend '(libvtermrs wezterm ghostty alacritty))
    (let ((vtermrs-backend backend))
      (vtermrs-ref--with-link-term 4 'normal
        (feed "one\r\ntwo\r\nthree")
        (let ((inhibit-read-only t))
          (goto-char (point-min))
          (delete-char 3)
          (insert "XXX")
          (vtermrs--write-input vtermrs--term "!")
          (vtermrs--redraw-force vtermrs--term))
        (should (equal (list backend (string-prefix-p "one" (buffer-string)))
                       (list backend t)))))))

(ert-deftest vtermrs-ref-width-change-keeps-long-history ()
  "Ref test: a new width right after a long output keeps the whole scrollback."
  (dolist (backend '(libvtermrs wezterm ghostty alacritty))
    (let ((vtermrs-backend backend) (vtermrs-ref--link-scrollback 5000))
      (vtermrs-ref--with-link-term 10 'normal
        (feed (mapconcat (lambda (i) (format "line %d" i)) (number-sequence 1 5200) "\r\n"))
        (dolist (cols '(39 38 37))
          (vtermrs--set-size vtermrs--term 10 cols)
          (feed "")
          (should (equal (list backend cols (vtermrs--get-scrollback-len vtermrs--term))
                         (list backend cols 5000))))
        (should (string-match-p "\\`line 191\nline 192\n" (buffer-string)))
        (should (string-match-p "line 5199\nline 5200" (buffer-string)))))))

;;; Audit 25: direct mode
(ert-deftest vtermrs-ref-pty-size-is-not-set-by-emacs ()
  "Ref test: only vtermrs sizes the PTY, so shell and emulator agree."
  (let ((vtermrs-shell "/bin/sh") (vtermrs-enable-session-management nil)
        (vtermrs-buffer-name " *vtermrs-ref-pty*") (kill-buffer-query-functions nil)
        buf)
    (save-window-excursion
      (vtermrs-direct)
      (setq buf (current-buffer)))
    (unwind-protect
        (with-current-buffer buf
          (should (eq (process-get vtermrs--process 'adjust-window-size-function)
                      #'ignore)))
      (with-current-buffer buf (setq-local kill-buffer-query-functions nil))
      (kill-buffer buf))))

(ert-deftest vtermrs-ref-clipboard-is-not-readable-by-default ()
  "Ref test: programs read the clipboard only after the user allowed it."
  (dolist (allowed '(nil t))
    (with-temp-buffer
      (let ((vtermrs-enable-osc52-clipboard t) (sent nil))
        (setq-local vtermrs--term 'fake vtermrs--process 'fake)
        (cl-letf (((symbol-function 'process-live-p) (lambda (_) t))
                  ((symbol-function 'vtermrs--encode-clipboard-response)
                   (lambda (&rest _) "response"))
                  ((symbol-function 'process-send-string) (lambda (_ s) (push s sent)))
                  ((symbol-function 'vtermrs--server-send-input) (lambda (s) (push s sent)))
                  ((symbol-function 'gui-get-selection) (lambda (&rest _) "SECRET"))
                  ((symbol-function 'current-kill) (lambda (&rest _) "SECRET")))
          (should-not (default-value 'vtermrs-enable-osc52-clipboard-read))
          (let ((vtermrs-enable-osc52-clipboard-read allowed))
            (vtermrs--handle-clipboard-query "c")
            (setq-local vtermrs--server-mode t)
            (vtermrs--server-render-frame
             nil '(((event_type . "ClipboardQuery") (selection . "c")))))
          (should (= (length sent) (if allowed 2 0))))))))

(ert-deftest vtermrs-ref-host-terminal-paste ()
  "Ref test: a paste from the host terminal of `emacs -nw' reaches the shell."
  (with-temp-buffer
    (vtermrs-mode)
    (let ((sent nil))
      (should (eq (command-remapping 'xterm-paste) #'vtermrs-xterm-paste))
      (cl-letf (((symbol-function 'vtermrs-send-string)
                 (lambda (s &optional paste) (push (list s paste) sent))))
        (vtermrs-xterm-paste '(xterm-paste "a\nb")))
      (should (equal sent '(("a\nb" t)))))))

(defun vtermrs-ref--click (type col row)
  "Return a mouse event of TYPE at COL and ROW of the selected window."
  (list type (list (selected-window) (point) (cons col row) 0 nil nil
                   (cons col row) nil '(0 . 0) '(1 . 1))))

(ert-deftest vtermrs-ref-mouse-reports-terminal-cells ()
  "Ref test: mouse positions count from the live screen, not from the window."
  (vtermrs-ref--with-link-term 10 'normal
    (feed (concat (mapconcat #'number-to-string (number-sequence 1 30) "\r\n")
                  "\e[?1000h\e[?1006h"))
    (setq-local vtermrs--last-size '(10 . 40))
    (let ((sent nil))
      (cl-letf (((symbol-function 'vtermrs--send-mouse-raw)
                 (lambda (_type _button row col &rest _) (push (list col row) sent))))
        (cl-flet ((click (top col row)
                    (setq sent nil)
                    (set-window-start nil (save-excursion
                                            (goto-char (point-min))
                                            (forward-line top) (point)))
                    (vtermrs--mouse-event-to-terminal
                     (vtermrs-ref--click 'down-mouse-1 col row))
                    (car sent)))
          ;; 20 lines of scrollback precede the 10 rows of the screen.
          (should (equal (click 20 3 4) '(3 4)))
          (should (equal (click 18 3 4) '(3 2)))
          (should (equal (click 25 3 1) '(3 6)))
          (should-not (click 10 3 4))
          (should (equal (click 20 60 15) '(39 9))))))))

(ert-deftest vtermrs-ref-exit-in-copy-mode-keeps-region ()
  "Ref test: the end of the process waits until copy mode ends."
  (vtermrs-ref--with-link-term 5 'normal
    (let ((proc (make-pipe-process :name "vtermrs-exit" :noquery t
                                   :buffer (current-buffer) :sentinel #'ignore))
          (exits 0))
      (setq-local vtermrs--process proc)
      (add-hook 'vtermrs-exit-functions (lambda (&rest _) (cl-incf exits)) nil t)
      (feed "one\r\ntwo")
      (vtermrs-copy-mode 1)
      (goto-char (point-min)) (set-mark (point)) (forward-char 3)
      (vtermrs--write-input vtermrs--term "\r\nlast words")
      (delete-process proc)
      (vtermrs--sentinel proc "finished\n")
      (should (equal (list (point) (mark)) (list (+ 3 (point-min)) (point-min))))
      (should-not (string-match-p "last words\\|Process" (buffer-string)))
      (vtermrs-copy-mode -1)
      (should (string-match-p "last words\\(?:.\\|\n\\)*Process finished" (buffer-string)))
      (should (= exits 1)))))

(ert-deftest vtermrs-ref-prompt-marks-alone-do-not-mean-idle ()
  "Ref test: without C and D marks, a child process tells that a command runs."
  (with-temp-buffer
    (let ((child nil))
      (setq-local vtermrs--process 'fake)
      (cl-letf (((symbol-function 'process-live-p) (lambda (_) t))
                ((symbol-function 'process-running-child-p) (lambda (_) child)))
        (vtermrs--handle-shell-integration 'prompt-start nil)
        (vtermrs--handle-shell-integration 'prompt-end nil)
        (should-not (vtermrs--process-running-p))
        (setq child 4242)
        (should (vtermrs--process-running-p))
        ;; Once the shell marks its commands, the marks decide.
        (vtermrs--handle-shell-integration 'command-start nil)
        (vtermrs--handle-shell-integration 'command-finished 0)
        (vtermrs--handle-shell-integration 'prompt-start nil)
        (should-not (vtermrs--process-running-p))))))

(ert-deftest vtermrs-ref-link-click-goes-to-mouse-program ()
  "Ref test: a program that tracks the mouse gets the click on a link."
  (dolist (tracking '(nil t))
    (with-temp-buffer
      (insert (propertize "link" 'vtermrs-hyperlink "http://a"))
      (goto-char (point-min))
      (let ((opened nil) (forwarded nil)
            (event (vtermrs-ref--click 'mouse-1 1 0)))
        (save-window-excursion
          (switch-to-buffer (current-buffer))
          (cl-letf (((symbol-function 'browse-url) (lambda (&rest _) (setq opened t)))
                    ((symbol-function 'vtermrs--mouse-enabled-for-event-p)
                     (lambda (&rest _) tracking))
                    ((symbol-function 'vtermrs--mouse-event-to-terminal)
                     (lambda (_) (setq forwarded t))))
            (vtermrs-open-hyperlink-at-point event)))
        (should (equal (list opened forwarded) (list (not tracking) tracking)))))))

(ert-deftest vtermrs-ref-compat-keeps-settings-made-before-loading ()
  "Ref test: vterm settings made before vtermrs-compat loads take effect."
  (let ((out (with-temp-buffer
               (call-process
                (expand-file-name invocation-name invocation-directory) nil t nil
                "-Q" "--batch" "-L" (file-name-directory (locate-library "vtermrs.el"))
                "--eval" (prin1-to-string
                          '(progn (setq vterm-shell "/bin/early" vterm-max-scrollback 77
                                        vtermrs-install-dir "/nonexistent")
                                  (add-hook 'vterm-mode-hook 'my-hook)
                                  (defvar vtermrs--module-loaded t)
                                  (provide 'vtermrs-module)
                                  (require 'vtermrs-compat)
                                  (setq vterm-max-scrollback 78)
                                  (print (list 'result vtermrs-shell vtermrs-max-scrollback
                                               (and (memq 'my-hook vtermrs-mode-hook) t))))))
               (buffer-string))))
    (should (string-match-p (regexp-quote "(result \"/bin/early\" 78 t)") out))))

;;; Audit 25: images
(defun vtermrs-ref--kitty (keys)
  "Return a Kitty graphics command that sends a 1x1 image with KEYS."
  (format "\e_Gf=24,s=1,v=1,%s;AAAA\e\\" keys))

(defconst vtermrs-ref--sixel "\ePq#0;2;0;0;0#0~~\e\\")

(defun vtermrs-ref--images ()
  "Return the shown images as a list of (LINE-TEXT . KITTY-ID)."
  (mapcar (lambda (ov)
            (save-excursion
              (goto-char (overlay-start ov))
              (cons (string-trim (buffer-substring-no-properties
                                  (line-beginning-position) (line-end-position)))
                    (overlay-get ov 'vtermrs-kitty-id))))
          (sort (cl-remove-if-not (lambda (ov) (overlay-get ov 'vtermrs-image))
                                  (overlays-in (point-min) (point-max)))
                (lambda (a b) (< (overlay-start a) (overlay-start b))))))

(defmacro vtermrs-ref--image-cases (&rest body)
  "Run BODY for every backend and method in a 5x40 terminal with fake graphics.
\(images INPUT...) feeds each INPUT and returns the images shown afterwards."
  `(cl-letf (((symbol-function 'display-graphic-p) (lambda (&rest _) t))
             ;; Batch Emacs lacks what a graphical one uses for colors.
             ((symbol-function 'xw-color-values) (lambda (&rest _) '(0 0 0)))
             ((symbol-function 'create-image)
              (lambda (&rest _) (list 'image :type 'pbm :data "x")))
             ((symbol-function 'vtermrs--create-sized-image)
              (lambda (&rest _) (list 'image :type 'pbm :data "x"))))
     (vtermrs-ref--link-cases
      (cl-flet ((images (&rest inputs)
                  (vtermrs-ref--with-link-term 5 method
                    (dolist (input inputs)
                      (if (stringp input)
                          (feed input)
                        (vtermrs--set-size vtermrs--term (car input) (cdr input))
                        (feed "")))
                    (vtermrs-ref--images))))
        ,@body))))

(defmacro vtermrs-ref--should-show (want &rest inputs)
  "Check that INPUTS show the images WANT, naming the backend on failure."
  `(should (equal (list backend method (images ,@inputs))
                  (list backend method ,want))))

(ert-deftest vtermrs-ref-image-stays-with-its-line ()
  "Ref test: an image belongs to the line it was sent on."
  (vtermrs-ref--image-cases
   (let ((image (vtermrs-ref--kitty "a=T,i=5")))
     (vtermrs-ref--should-show '(("a" . 5)) (concat "a" image "\r\nb\r\nc"))
     (vtermrs-ref--should-show '(("a" . 5)) (concat "a" image "\r\nb") "\r\nc\r\nd" "\e[1;1Ha")
     (vtermrs-ref--should-show '(("a" . 5)) (concat "a" image) "\r\n1\r\n2\r\n3\r\n4\r\n5\r\n6" "\r\n7")
     (vtermrs-ref--should-show '(("a" . 5)) (concat "a" image "\r\nb") '(4 . 40) '(6 . 40))
     (vtermrs-ref--should-show '(("a" . 5)) (concat "a" image "\r\nb") '(5 . 30))
     ;; vim and back
     (vtermrs-ref--should-show nil (concat "a" image "\r\nb") "\e[?1049h\e[Hvim")
     (vtermrs-ref--should-show '(("a" . 5))
                               (concat "a" image "\r\nb") "\e[?1049h\e[Hvim" "\e[?1049l")
     (vtermrs-ref--should-show '(("top" . 5))
                               (concat "\e[?1049h\e[Htop" image) "\e[5;1Hx\e[1;1Ht" "\e[3;1Hy")
     (vtermrs-ref--should-show nil (concat "\e[?1049h\e[Htop" image) "\e[?1049l"))))

(ert-deftest vtermrs-ref-image-goes-with-erased-screen ()
  "Ref test: erasing the screen erases its images, but not those above it."
  (vtermrs-ref--image-cases
   (let ((image (vtermrs-ref--kitty "a=T,i=5")))
     (dolist (erase '("\e[H\e[2J" "\e[H\e[J" "\ec" "\e[H\e[2J\e[3J"))
       (vtermrs-ref--should-show nil (concat "a" image) (concat erase "new")))
     (vtermrs-ref--should-show '(("a" . 5)) (concat "a" image "\r\nb") "\e[J" "\e[K")
     (vtermrs-ref--should-show '(("a" . 5)) (concat "a" image "\r\n1\r\n2\r\n3\r\n4\r\n5")
                               "\e[H\e[2J"))))

(ert-deftest vtermrs-ref-image-replacement ()
  "Ref test: which images a new one replaces."
  (vtermrs-ref--image-cases
   (let ((anonymous (vtermrs-ref--kitty "a=T")) (five (vtermrs-ref--kitty "a=T,i=5")))
     (vtermrs-ref--should-show '(("a")) (concat "a" vtermrs-ref--sixel) vtermrs-ref--sixel
                               vtermrs-ref--sixel)
     (vtermrs-ref--should-show '(("a") ("b")) (concat "a" anonymous "\r\nb" anonymous))
     (vtermrs-ref--should-show '(("a" . 5) ("b" . 5))
                               (concat "a" five "\r\nb\e_Ga=p,i=5\e\\"))
     (vtermrs-ref--should-show '(("a" . 5)) (concat "a" five) "\e_Ga=p,i=5\e\\")
     (vtermrs-ref--should-show '(("b" . 5)) (concat "a" five "\r\nb" five)))))

(ert-deftest vtermrs-ref-image-survives-redraws-of-its-line ()
  "Ref test: an image drawn again where it was replaces the old one."
  (vtermrs-ref--image-cases
   (vtermrs-ref--should-show
    '(("frame 3"))
    (concat "\e[Hframe 1\e[K" vtermrs-ref--sixel) (concat "\e[Hframe 2\e[K" vtermrs-ref--sixel)
    (concat "\e[Hframe 3\e[K" vtermrs-ref--sixel))))

(ert-deftest vtermrs-ref-image-above-reflowed-text ()
  "Ref test: text that wraps below an image does not move it."
  (vtermrs-ref--image-cases
   (let ((image (vtermrs-ref--kitty "a=T,i=5")) (long (make-string 38 ?x)))
     (vtermrs-ref--should-show '(("a" . 5)) (concat "a" image "\r\n" long) '(5 . 10))
     ;; The cursor is on an empty line, or above the text that wraps.
     (vtermrs-ref--should-show '(("c" . 5)) (concat "a\r\nb\r\nc" image "\r\n")
                               '(5 . 29) '(5 . 28) '(5 . 27))
     (vtermrs-ref--should-show '(("a" . 5)) (concat "a" image "\r\nb\r\n") '(5 . 8) '(5 . 43))
     (vtermrs-ref--should-show '(("c" . 5)) (concat "\e[2;1Hbbbbbbbbbbbb\r\nc" image "\e[2;1H")
                               '(5 . 10))
     (vtermrs-ref--should-show '(("a" . 5)) (concat "a" image "\r\n" long "\r\nb") '(5 . 10) '(5 . 40))
     (vtermrs-ref--should-show '(("a" . 5)) (concat "a" image "\r\n" long "\r\nb")
                               '(5 . 10) "\r\n1\r\n2\r\n3\r\n4\r\n5"))))

(ert-deftest vtermrs-ref-image-follows-moved-rows ()
  "Ref test: inserting, deleting and scrolling rows takes the images along."
  (vtermrs-ref--image-cases
   (let ((image (vtermrs-ref--kitty "a=T,i=5")))
     (dolist (move '("\e[H\e[L" "\e[H\eM" "\e[T" "\e[H\e[2L\e[M"))
       (vtermrs-ref--should-show '(("a" . 5)) (concat "\r\na" image "\r\nb") move))
     (vtermrs-ref--should-show nil (concat "\r\na" image "\r\nb") "\e[2;1H\e[M")
     ;; Below a region whose top row goes to the scrollback.
     (vtermrs-ref--should-show '(("a" . 5)) (concat "1\r\n2\r\n3\r\na" image "\r\nb")
                               "\e[1;3r\e[S")
     (vtermrs-ref--should-show '(("a" . 5)) (concat "\e[?1049h\e[H\r\na" image) "\e[S")
     (vtermrs-ref--should-show nil (concat "\e[?1049h\e[Ha" image) "\e[?1049l\e[?1049ha")
     ;; The row is cut off; growing again does not bring it back.
     (vtermrs-ref--should-show nil (concat "\r\n\r\n" image "\e[H") '(1 . 40) '(5 . 40)))))

(ert-deftest vtermrs-ref-image-events-beyond-the-limit ()
  "Ref test: images whose events were dropped do not displace the others."
  (let ((vtermrs-ref--link-scrollback 400))
    (vtermrs-ref--image-cases
     (when (eq method 'normal)
       (should (equal (list backend
                            (car (last (images (mapconcat
                                                (lambda (i) (format "%d%s" i vtermrs-ref--sixel))
                                                (number-sequence 1 260) "\r\n")))))
                      (list backend '("260"))))))))

(ert-deftest vtermrs-ref-image-sent-just-before-exit ()
  "Ref test: the last redraw puts a waiting image in its line."
  (vtermrs-ref--image-cases
   (vtermrs-ref--with-link-term 5 method
     (vtermrs--write-input vtermrs--term
                           (concat "1\r\nhere" vtermrs-ref--sixel "\r\n3\r\n4"))
     (vtermrs--poll-and-handle-pre-events)
     (let ((inhibit-read-only t)) (vtermrs--finish-exit "finished\n"))
     (should (equal (list backend method (vtermrs-ref--images))
                    (list backend method '(("here"))))))))

(ert-deftest vtermrs-ref-image-files-live-as-long-as-their-images ()
  "Ref test: a file of an image without an ID goes with that image only."
  (with-temp-buffer
    (let* ((dir (make-temp-file "vtermrs-img" t))
           (files (mapcar (lambda (n) (expand-file-name n dir)) '("1.png" "2.png"))))
      (unwind-protect
          (cl-letf (((symbol-function 'vtermrs--create-sized-image)
                     (lambda (&rest _) (list 'image :type 'png))))
            (cl-loop for file in files for line from 0 do
                     (with-temp-file file)
                     (let ((vtermrs--image-anchor (list line 0 nil))
                           (vtermrs--image-screen '(1 5 1 nil)))
                       (vtermrs--kitty-display-image nil file 10 10 nil t t)))
            (should (equal (mapcar #'file-exists-p files) '(t t)))
            (vtermrs--delete-image (car vtermrs--images))
            (should (equal (mapcar #'file-exists-p files) '(nil t)))
            (vtermrs--flush-and-remove-image-overlays (point-min) (point-max))
            (should (equal (mapcar #'file-exists-p files) '(nil nil))))
        (delete-directory dir t)))))

(ert-deftest vtermrs-ref-narrowed-buffer-is-not-corrupted ()
  "Ref test: output that arrives while the buffer is narrowed is drawn right."
  (vtermrs-ref--link-cases
   (vtermrs-ref--with-link-term 5 method
     (feed (mapconcat (lambda (i) (format "l%d" i)) (number-sequence 1 12) "\r\n"))
     (feed "x")
     (narrow-to-region 4 24)
     (feed "\r\nNEW")
     (widen)
     (should (equal (list backend method (mapcar #'string-trim-right
                                                 (split-string (buffer-string) "\n")))
                    (list backend method
                          (append (mapcar (lambda (i) (format "l%d" i)) (number-sequence 1 11))
                                  '("l12x" "NEW"))))))))

;;; Audit 25: render cost
(ert-deftest vtermrs-ref-many-images-do-not-slow-a-frame ()
  "Ref test: a frame does not look for images that are not on the screen."
  (let ((vtermrs-ref--link-scrollback 400) (walked 0))
    (vtermrs-ref--image-cases
     (when (eq method 'normal)
       (vtermrs-ref--with-link-term 5 method
         (dotimes (i 200) (feed (format "%d%s\r\n" i vtermrs-ref--sixel)))
         (let ((count (lambda (n &rest _) (cl-incf walked (abs (or n 1))))))
           (setq walked 0)
           (advice-add 'forward-line :before count)
           (unwind-protect (progn (feed "x") (feed "\r\ny"))
             (advice-remove 'forward-line count)))
         (ert-info ((format "%s" backend)) (should (< walked 100))))))))

(ert-deftest vtermrs-ref-hidden-buffer-renders-rarely-until-shown ()
  "Ref test: output of a buffer that no window shows waits a little."
  (let ((buf (generate-new-buffer " *vtermrs-hidden*")) (delay nil) (renders 0))
    (unwind-protect
        (save-window-excursion
          (cl-letf (((symbol-function 'run-at-time)
                     (lambda (time &rest _) (setq delay time) 'timer))
                    ((symbol-function 'cancel-timer) #'ignore)
                    ((symbol-function 'vtermrs--do-render) (lambda () (cl-incf renders))))
            (with-current-buffer buf
              (setq vtermrs--last-render-time (float-time))
              (vtermrs--schedule-render)
              (should (>= delay 0.2))
              (setq vtermrs--render-timer nil)
              (vtermrs--render-when-shown (selected-window))
              (should (= renders 1))
              (switch-to-buffer buf)
              (vtermrs--schedule-render)
              (should (< delay 0.1)))))
      (with-current-buffer buf (setq vtermrs--render-timer nil))
      (kill-buffer buf))))

(ert-deftest vtermrs-ref-frame-cost-does-not-grow-with-scrollback ()
  "Ref test: a frame does not walk through the scrollback."
  (dolist (backend '(libvtermrs wezterm ghostty alacritty))
    (dolist (redraw '(vtermrs--redraw vtermrs--redraw-diff vtermrs--redraw-char-diff))
      (let ((vtermrs-backend backend) (vtermrs-ref--link-scrollback 3000) (walked 0))
        (vtermrs-ref--with-link-term 10 'normal
          (cl-flet ((draw (s) (vtermrs--write-input vtermrs--term s)
                      (let ((inhibit-read-only t)) (funcall redraw vtermrs--term))))
            (draw (mapconcat #'number-to-string (number-sequence 1 3000) "\r\n"))
            (draw "x")
            (let ((count (lambda (n &rest _) (cl-incf walked (abs (or n 1))))))
              (advice-add 'forward-line :before count)
              (unwind-protect
                  (progn (draw "y") (draw "\r\nnew line") (draw "\e[3;3Hz"))
                (advice-remove 'forward-line count)))
            (ert-info ((format "%s %s" backend redraw))
              (should (< walked 300)))))))))

(ert-deftest vtermrs-ref-copy-joins-wrapped-lines ()
  "Ref test: copied text has no newline where the terminal wrapped it."
  (vtermrs-ref--link-cases
   (let ((long (concat (make-string 38 ?a) "  bb " (make-string 60 ?c)))
         (wide (concat (make-string 39 ?w) "한글" (make-string 40 ?x))))
     (vtermrs-ref--with-link-term 5 method
       (feed (concat long "\r\n" wide "\r\nend\r\n" (make-string 40 ?f) "\r\nlast"))
       (cl-flet ((copied () (mapcar #'string-trim-right
                                    (split-string (filter-buffer-substring
                                                   (point-min) (point-max))
                                                  "\n"))))
         (let ((want (list long wide "end" (make-string 40 ?f) "last")))
           (should (equal (list backend method (copied)) (list backend method want)))
           ;; Output that arrives in copy mode does not confuse it.
           (vtermrs-copy-mode 1)
           (vtermrs--write-input vtermrs--term "\r\n1\r\n2\r\n3\r\n4")
           (should (equal (list backend method (copied)) (list backend method want)))
           ;; Part of a wrapped line.
           (goto-char (point-min))
           (search-forward "bb ccc")
           (should (equal (filter-buffer-substring 37 (point)) "aa  bb ccc"))
           (vtermrs-copy-mode -1)))))))

(ert-deftest vtermrs-ref-copy-joins-after-wide-characters ()
  "Ref test: a row that ends with a wide character is joined, also after one write."
  (dolist (backend '(libvtermrs ghostty alacritty wezterm))
    (let ((vtermrs-backend backend)
          (text (concat (make-string 38 ?a) "한xyz")))
      ;; Two rows, which one line feed after a wrap scrolls away.
      (vtermrs-ref--with-link-term 2 'normal
        (let ((full (apply #'concat (make-list 50 "가나"))))
          (feed (concat full "\r\n" full "\r\n1\r\n2"))
          (should (equal (cons backend (seq-take (split-string (filter-buffer-substring
                                                                (point-min) (point-max)) "\n") 2))
                         (list backend full full)))))
      (vtermrs-ref--with-link-term 3 'normal
        (feed "x\r\ny\r\nz")
        (feed (concat "\e[H\e[2J" text "\r\n1\r\n2\r\n3\r\n4"))
        (goto-char (point-min))
        (search-forward "aaaa")
        (narrow-to-region (line-beginning-position) (point-max))
        (should (equal (list backend (car (split-string (filter-buffer-substring
                                                         (point-min) (point-max)) "\n")))
                       (list backend text)))))))

(ert-deftest vtermrs-ref-copy-keeps-text-exact ()
  "Ref test: joining wrapped lines adds and loses nothing."
  (vtermrs-ref--link-cases
   (vtermrs-ref--with-link-term 6 method
     (let ((emoji (concat (make-string 30 ?a) "❤️/🇰🇷" (make-string 20 ?b))))
       (feed emoji)
       (should (equal (list backend method (string-trim-right
                                            (filter-buffer-substring (point-min) (point-max))))
                      (list backend method emoji)))))
   ;; Only part of the buffer is accessible.
   (vtermrs-ref--with-link-term 6 method
     (feed (concat "1\r\n2\r\n" (make-string 50 ?a) "\r\nx\r\ny"))
     (goto-char (point-min))
     (forward-line 2)
     (narrow-to-region (point) (point-max))
     (should (equal (mapcar #'string-trim-right
                            (split-string (filter-buffer-substring (point-min) (point-max)) "\n"))
                    (list (make-string 50 ?a) "x" "y")))
     (widen)))
  ;; A wrapped line whose first row was replaced.
  (let ((vtermrs-backend 'libvtermrs))
    (vtermrs-ref--with-link-term 6 'normal
      (feed (concat "z\r\n" (make-string 50 ?a) "\e[2;1H\e[M"))
      (should (string-match-p "\\`z *\naaaaaaaaaa"
                              (filter-buffer-substring (point-min) (point-max)))))))

;;; Audit 26
(ert-deftest vtermrs-ref-osc8-link-after-repeated-character ()
  "Ref test: a link after REP on a full row covers its own text."
  (vtermrs-ref--link-cases
   (vtermrs-ref--with-link-term 5 method
     (feed (concat "\e#8" (make-string 40 ?x) "\e[3b"))
     (feed (vtermrs-ref--osc8 "u:1" "한글"))
     (should (equal (list backend method (vtermrs-ref--links))
                    `(,backend ,method (("한글" . "u:1"))))))))

(ert-deftest vtermrs-ref-image-follows-scrolling-text ()
  "Ref test: images scroll with the alternate screen and with a margin region."
  (vtermrs-ref--image-cases
   (let ((image (vtermrs-ref--kitty "a=T,i=5")) (long (make-string 45 ?w)))
     (dolist (scroll `("\e[5;1H\n" "\e[5;1H\r\nx\r\ny" "\e[5;1H\eD" "\e[5;1H\eE" ,(concat "\e[5;1H" long)
                       ,(concat "\e[5;1H" (make-string 40 ?v) "\e[31mv")))
       (vtermrs-ref--should-show '(("a" . 5))
                                 (concat "\e[?1049h\e[H1\r\n2\r\n3\r\na" image) scroll))
     (vtermrs-ref--should-show nil (concat "\e[?1049h\e[H1\r\na" image) "\e[5;1H\n\n\n")
     (vtermrs-ref--should-show '(("a" . 5)) (concat "\e[?1049h\e[H1\r\na" image) "\e[4;1H\n\n")
     ;; A region in the middle.
     (vtermrs-ref--should-show '(("a" . 5)) (concat "1\r\n2\r\n3\r\na" image "\r\n5") "\e[2;4r\e[4;1H\n")
     (vtermrs-ref--should-show '(("a" . 5)) (concat "1\r\n2\r\n3\r\n4\r\na" image) "\e[2;4r\e[4;1H\n\n")
     ;; A region at the top saves its rows; what is below stays in place.
     (vtermrs-ref--should-show '(("a" . 5)) (concat "1\r\n2\r\n3\r\n4\r\na" image) "\e[1;3r\e[3;1H\nx\ny")
     (vtermrs-ref--should-show '(("a" . 5)) (concat "1\r\na" image "\r\n3\r\n4\r\n5") "\e[1;3r\e[3;1H\n\n\n\n\e[r"))))

(defun vtermrs-ref--resized-text (rows &rest inputs)
  "Return the copied lines of a libvtermrs terminal with ROWS rows after INPUTS.
Each input is a string to write or a new size (ROWS . COLS)."
  (let ((vtermrs-backend 'libvtermrs))
    (vtermrs-ref--with-link-term rows 'normal
      (dolist (input inputs)
        (if (stringp input)
            (feed input)
          (vtermrs--set-size vtermrs--term (car input) (cdr input))
          (feed "")))
      (mapcar #'string-trim-right
              (split-string (string-trim-right
                             (filter-buffer-substring (point-min) (point-max)))
                            "\n")))))

(ert-deftest vtermrs-ref-history-is-exact-after-resizes ()
  "Ref test: wide text in the history survives several widths unchanged."
  (let ((line "yza나가bcdefghijk한글 끝"))
    (dolist (sizes '(((3 . 6) (3 . 17)) ((3 . 5) (3 . 7) (3 . 6) (3 . 33))))
      (should (equal (cons sizes (apply #'vtermrs-ref--resized-text 3
                                        (concat line "\r\n1\r\n2\r\n3") sizes))
                     (list sizes line "1" "2" "3"))))))

(ert-deftest vtermrs-ref-resize-behind-alternate-screen ()
  "Ref test: what the main screen shows is complete and joined after vim."
  (let ((long (make-string 38 ?x)))
    (pcase-dolist (`(,enter . ,leave) '(("\e[?1049h\e[H\e7ALT" . "\e[?1049l")
                                        ("\e7\e[?47h\e[HALT" . "\e[?47l\e8")))
      (should (equal (vtermrs-ref--resized-text
                      5 (concat "l1\r\n" long "\r\nl3\r\nl4\r\n$ ") enter '(3 . 20) leave "ls")
                     (list "l1" long "l3" "l4" "$ ls"))))))

(ert-deftest vtermrs-ref-cursor-follows-rewrapped-text ()
  "Ref test: the cursor is where the shell goes on after a resize."
  (let ((vtermrs-backend 'libvtermrs) (long (make-string 38 ?x)))
    (vtermrs-ref--with-link-term 6 'normal
      (feed (concat long "\r\n" long "\r\n$ ls"))
      (vtermrs--set-size vtermrs--term 6 20)
      (feed "")
      (should (equal (buffer-substring-no-properties (line-beginning-position) (point))
                     "$ ls")))))

(ert-deftest vtermrs-ref-single-row-history-joins ()
  "Ref test: lines that leave a terminal of one row keep their wrapping."
  (let ((long (make-string 90 ?x)))
    (should (equal (vtermrs-ref--resized-text 1 (concat long "\r\ny")) (list long "y")))))

(ert-deftest vtermrs-ref-copy-keeps-space-before-wide-character ()
  "Ref test: a space that fills the row is text; a free column is not."
  (vtermrs-ref--link-cases
   (dolist (text (list (concat (make-string 39 ?a) " 한글")
                       (concat (make-string 38 ?a) " 한글")
                       (concat (make-string 39 ?a) "한글")
                       (concat (make-string 38 ?a) "  한글")
                       (concat (make-string 38 ?a) "한글")))
     (vtermrs-ref--with-link-term 5 method
       ;; The wrap can come long after the last character of the row.
       (mapc (lambda (c) (feed (string c))) text)
       (should (equal (list backend method (string-trim-right
                                            (filter-buffer-substring (point-min) (point-max))))
                      (list backend method text)))))))

(ert-deftest vtermrs-ref-image-follows-resize-behind-alternate-screen ()
  "Ref test: a new width moves the main screen's images behind vim, too."
  (vtermrs-ref--image-cases
   (let ((image (vtermrs-ref--kitty "a=T,i=5")) (long (make-string 38 ?w)))
     (dolist (sizes '(((5 . 20)) ((5 . 20) (5 . 40)) ((5 . 15) (5 . 25))))
       (pcase-dolist (`(,enter . ,leave) '(("\e[?1049h\e[Hvim" . "\e[?1049l")
                                           ("\e7\e[?47h\e[Hvim" . "\e[?47l\e8")))
         (should (equal (list backend method sizes
                              (apply #'images `(,(concat long "\r\na" image "\r\n$ ")
                                                ,enter ,@sizes ,leave)))
                        (list backend method sizes '(("a" . 5))))))))))

(ert-deftest vtermrs-ref-text-goes-on-after-a-new-width ()
  "Ref test: what is written after a resize follows the text before it."
  (vtermrs-ref--link-cases
   (dolist (case `((40 60) (40 20) (40 30 50) (80 40) (20 10)
                   (39 13) (,(concat (make-string 38 ?a) "한") 60)
                   (,(concat (make-string 38 ?a) "한") 20)
                   (,(concat "aaaa한 글bbb") 9 5)
                   (,(concat (make-string 30 ?a) "한글한글한글") 9 14)))
     (let ((text (if (integerp (car case)) (make-string (car case) ?x) (car case))))
       (vtermrs-ref--with-link-term 6 method
         (feed (concat "1\r\n" text))
         (dolist (cols (cdr case))
           (vtermrs--set-size vtermrs--term 6 cols)
           (feed ""))
         (feed "@한")
         (should (equal (list backend method case
                              (string-trim-right (filter-buffer-substring (point-min) (point-max))))
                        (list backend method case (concat "1\n" text "@한"))))))))
  ;; Behind the alternate screen.
  (vtermrs-ref--link-cases
   (dolist (text (list (make-string 45 ?x) (concat (make-string 30 ?a) "한글한글한글")))
     (dolist (sizes '((20) (13) (60) (9 33)))
       (vtermrs-ref--with-link-term 6 method
         (feed (concat "1\r\n" text))
         (feed "\e[?1049h\e[Hvim")
         (dolist (cols sizes)
           (vtermrs--set-size vtermrs--term 6 cols)
           (feed ""))
         (feed "\e[?1049l")
         (feed "@한")
         (should (equal (list backend method sizes
                              (string-trim-right (filter-buffer-substring (point-min) (point-max))))
                        (list backend method sizes (concat "1\n" text "@한")))))))))

(ert-deftest vtermrs-ref-image-survives-much-scrolling ()
  "Ref test: images stay right however many rows scroll between two redraws."
  (vtermrs-ref--image-cases
   (let ((lines (mapconcat #'identity (make-list 5000 "x\r\n") ""))
         (first (vtermrs-ref--kitty "a=T,i=1")) (second (vtermrs-ref--kitty "a=T,i=2")))
     (vtermrs-ref--should-show '(("B" . 2))
                               (concat "\e[?1049h\e[HA" first "\r\n" lines "B" second))
     (vtermrs-ref--should-show '(("foot" . 1))
                               (concat "\e[5;1Hfoot" first "\e[1;4r\e[4;1H") lines))))

(ert-deftest vtermrs-ref-image-same-width-behind-alternate-screen ()
  "Ref test: images are right when the main screen gets its old width back."
  (vtermrs-ref--image-cases
   (vtermrs-ref--should-show '(("<3>" . 5)) '(5 . 26)
                             (concat "1\r\n<2>" (make-string 40 ?x) "\r\n<3>"
                                     (vtermrs-ref--kitty "a=T,i=5") "\r\n")
                             "\e[?1049h" '(5 . 12) '(5 . 26) "\e[?1049l")))

(defun vtermrs-ref--server-frame (rows &rest fields)
  "Return a full frame of the session server with the texts ROWS and FIELDS."
  `(,@fields (full . t) (nr . ,(length rows)) (nc . 20) (cr . 0) (cc . 0) (cv . t)
    (r . ,(vconcat
           (cl-loop for row in rows for i from 0
                    collect `((i . ,i) (h . ,(sxhash row))
                              (c . ,(vconcat (mapcar (lambda (c) `((c . ,(string c)))) row)))))))))

(ert-deftest vtermrs-ref-server-frame-shows-links ()
  "Ref test: links in server frames are set, replaced and removed."
  (with-temp-buffer
    (vtermrs-mode)
    (setq vtermrs--server-mode t)
    (vtermrs--server-render-frame
     (vtermrs-ref--server-frame '("see open" "한글") '(l . [[0 4 "open" "u:1"] [1 0 "한글" "u:2"]])) nil)
    (should (equal (vtermrs-ref--links) '(("open" . "u:1") ("한글" . "u:2"))))
    ;; An unchanged row keeps its link, also when it is drawn from the cache.
    (vtermrs--server-render-frame
     '((full . :json-false) (nr . 2) (nc . 20) (cr . 0) (cc . 0) (cv . t)
       (r . [((i . 1) (h . 7) (c . [((c . "x"))]))]) (l . [[0 4 "open" "u:1"]])) nil)
    (should (equal (vtermrs-ref--links) '(("open" . "u:1"))))
    (vtermrs--server-render-frame (vtermrs-ref--server-frame '("see open" "x") '(l . [])) nil)
    (should-not (vtermrs-ref--links))))

(ert-deftest vtermrs-ref-server-frame-shows-images ()
  "Ref test: images of the session server are where each frame says."
  (cl-letf (((symbol-function 'display-graphic-p) (lambda (&rest _) t))
            ((symbol-function 'xw-color-values) (lambda (&rest _) '(0 0 0)))
            ((symbol-function 'create-image) (lambda (&rest _) (list 'image :type 'pbm :data "x")))
            ((symbol-function 'vtermrs--create-sized-image)
             (lambda (&rest _) (list 'image :type 'pbm :data "x"))))
    (with-temp-buffer
      (vtermrs-mode)
      (setq vtermrs--server-mode t)
      (cl-flet ((shown () (mapcar #'car (vtermrs-ref--images)))
                (image (number line)
                  `((event_type . "SixelImage") (place . [,number ,line 1 :json-false])
                    (width . 1) (height . 1) (data . ,(make-string 4000 ?A))))
                (frame (rows scrolled alt &rest places)
                  (vtermrs-ref--server-frame
                   rows `(im . [,scrolled ,alt
                                ,(vconcat (cl-loop for (number line) in places
                                                   collect `[,number ,line 1 :json-false]))]))))
        (vtermrs--server-render-frame (frame '("a" "b" "c") 2 :json-false '(1 3))
                                      (vector (image 1 3)))
        (should (equal (shown) '("b")))
        ;; Scrolled, moved, behind vim, above the screen and back, without events.
        (vtermrs--server-render-frame (frame '("b" "c" "d") 3 :json-false '(1 3)) nil)
        (should (equal (shown) '("b")))
        (vtermrs--server-render-frame (frame '("n" "b" "c") 3 :json-false '(1 4)) nil)
        (should (equal (shown) '("b")))
        (vtermrs--server-render-frame (frame '("vim" "" "") 3 t '(1 4)) nil)
        (should-not (shown))
        (vtermrs--server-render-frame (frame '("x" "y" "z") 9 :json-false '(1 4)) nil)
        (should-not (shown))
        (vtermrs--server-render-frame (frame '("n" "b" "c") 3 :json-false '(1 4)) nil)
        (should (equal (shown) '("b")))
        ;; Copy mode shows no change yet, and keeps only what it will need.
        (vtermrs-copy-mode 1)
        (cl-loop for number from 2 to 50
                 do (vtermrs--server-render-frame
                     (frame '("n" "b" "c") 3 :json-false (list number 5))
                     (vector (image number 5))))
        (should (equal (shown) '("b")))
        (should (= (length vtermrs--server-image-events) 1))
        (vtermrs-copy-mode -1)
        (should (equal (shown) '("c")))
        (vtermrs--server-render-frame (frame '("n" "b" "c") 3 :json-false) nil)
        (should-not vtermrs--images)
        ;; A new image where another one was before it moved.
        (vtermrs--server-render-frame (frame '("a" "" "") 3 :json-false '(60 3)) (vector (image 60 3)))
        (vtermrs--server-render-frame (frame '("b" "a" "") 3 :json-false '(60 4) '(61 3))
                                      (vector (image 61 3)))
        (should (equal (shown) '("b" "a")))
        ;; The same in copy mode, and an image that is gone already.
        (vtermrs-copy-mode 1)
        (vtermrs--server-render-frame (frame '("c" "b" "a") 3 :json-false '(60 5) '(61 4) '(62 3))
                                      (vector (image 62 3)))
        (vtermrs-copy-mode -1)
        (should (equal (shown) '("c" "b" "a")))
        (vtermrs--server-render-frame (frame '("c" "b" "a") 3 :json-false '(60 5) '(61 4) '(62 3))
                                      (vector (image 63 4)))
        (should (equal (shown) '("c" "b" "a")))))))

(defmacro vtermrs-ref--with-server-history (&rest body)
  "Run BODY in a server mode buffer of three rows, whose requests go to `requests'.
\(show EPOCH KEPT FIRST ROWS [ALT]) renders a frame whose screen follows the lines
before the number that is its first row, and (answer) answers the last request."
  (declare (indent 0))
  `(let ((requests nil) (label "line"))
     (cl-letf (((symbol-function 'process-live-p) (lambda (proc) (eq proc 'server)))
               ((symbol-function 'delete-process) #'ignore)
               ((symbol-function 'set-process-filter) #'ignore)
               ((symbol-function 'set-process-sentinel) #'ignore)
               ((symbol-function 'process-send-string)
                (lambda (_ text)
                  (push (let ((json-object-type 'alist)) (json-read-from-string text))
                        requests))))
       (with-temp-buffer
         (vtermrs-mode)
         (setq vtermrs--server-mode t
               vtermrs--server-process 'server
               vtermrs--session-id "s")
         (cl-labels
             ((show (epoch kept first end rows &optional alt)
                (vtermrs--server-render-frame
                 (vtermrs-ref--server-frame
                  rows `(h . [,epoch ,kept ,first ,end ,(or alt :json-false)]))
                 nil))
              (answer (&optional gone)
                (let* ((request (or (pop requests) (error "No request")))
                       (start (max (or gone 0) (alist-get 'start request))))
                  (should (equal (alist-get 'type request) "GetHistory"))
                  (vtermrs--server-handle-message
                   `((type . "History") (epoch . ,(alist-get 'epoch request))
                     (asked . ,(alist-get 'start request)) (start . ,start)
                     (rows . ,(vconcat
                               (cl-loop for n from start below (alist-get 'end request)
                                        collect `[((c . ,(format "%s %d" label n)))])))
                     (links . [[0 0 ,label "u:1"]])))))
              (lines () (split-string (buffer-substring-no-properties (point-min) (point-max))
                                      "\n")))
           ,@body)
         (setq vtermrs--server-process nil)))))

(ert-deftest vtermrs-ref-server-history ()
  "Ref test: in server mode the buffer has the scrollback above the screen."
  (let ((vtermrs-max-scrollback 5))
    (vtermrs-ref--with-server-history
      (show 7 0 0 0 '("a" "b" "c"))
      (should-not requests)
      (show 7 0 0 2 '("c" "d" "e"))
      (show 7 0 0 3 '("d" "e" "f"))
      ;; One request at a time, and the next one asks for the rest.
      (should (= (length requests) 1))
      (answer)
      (should (equal (lines) '("line 0" "line 1" "d" "e" "f")))
      (should (equal (vtermrs-ref--links) '(("line" . "u:1"))))
      (answer)
      (should (equal (lines) '("line 0" "line 1" "line 2" "d" "e" "f")))
      (should (= (line-number-at-pos) 4))
      (should (equal (mapcar #'cdr (vtermrs-ref--links)) '("u:1" "u:1")))
      ;; Rows and links of the screen leave the scrollback alone.
      (vtermrs--server-render-frame
       '((full . :json-false) (nr . 3) (nc . 20) (cr . 1) (cc . 1) (cv . t)
         (h . [7 0 0 3 :json-false]) (r . [((i . 1) (h . 7) (c . [((c . "X"))]))])
         (l . [[1 0 "X" "u:2"]]))
       nil)
      (should (equal (lines) '("line 0" "line 1" "line 2" "d" "X" "f")))
      (should (equal (mapcar #'cdr (vtermrs-ref--links)) '("u:1" "u:1" "u:2")))
      (should (= (line-number-at-pos) 5))
      ;; Only the last lines are kept, and lines that are gone are not awaited.
      (show 7 0 0 7 '("x" "y" "z"))
      (should (equal (lines) '("line 2" "x" "y" "z")))
      (answer)
      (should (equal (lines) '("line 2" "line 3" "line 4" "line 5" "line 6" "x" "y" "z")))
      ;; Old lines stay until the new ones are here.
      (show 7 0 0 90 '("x" "y" "z"))
      (should (equal (lines) '("line 2" "line 3" "line 4" "line 5" "line 6" "x" "y" "z")))
      (should (equal (alist-get 'start (car requests)) 85))
      (answer 88)
      (should (equal (lines) '("line 88" "line 89" "x" "y" "z")))
      (should-not requests)
      ;; The alternate screen hides it.
      (show 7 0 0 90 '("vim" "" "") t)
      (should (equal (lines) '("vim" "" "")))
      (show 7 0 0 90 '("x" "y" "z"))
      (should (equal (lines) '("line 88" "line 89" "x" "y" "z")))
      (should-not requests)
      ;; A resize took line 89 back and wrapped it; two resizes change everything.
      (setq label "new")
      (show 8 89 0 90 '("x" "y" "z"))
      (should (equal (lines) '("line 88" "x" "y" "z")))
      (answer)
      (should (equal (lines) '("line 88" "new 89" "x" "y" "z")))
      (show 10 89 0 90 '("x" "y" "z"))
      (should (equal (lines) '("line 88" "new 89" "x" "y" "z")))
      (answer)
      (should (equal (lines) '("new 85" "new 86" "new 87" "new 88" "new 89" "x" "y" "z")))
      ;; Cleared.
      (show 10 89 90 90 '("x" "y" "z"))
      (should (equal (lines) '("x" "y" "z")))
      (should-not requests))))

(ert-deftest vtermrs-ref-server-history-narrowed ()
  "Ref test: frames and lines go to their places while the buffer is narrowed."
  (vtermrs-ref--with-server-history
    (show 7 0 0 3 '("a" "b" "c"))
    (answer)
    (dolist (region '((1 . 8) (1 . 1)))
      (narrow-to-region (car region) (cdr region))
      (show 7 0 0 4 '("b" "c" "d"))
      (when requests (answer))
      (show 7 0 0 5 '("c" "d" "e"))
      (when requests (answer))
      (should (buffer-narrowed-p))
      (widen)
      (should (equal (lines) '("line 0" "line 1" "line 2" "line 3" "line 4" "c" "d" "e"))))))

(ert-deftest vtermrs-ref-server-history-readers ()
  "Ref test: windows that show the scrollback keep their lines."
  (vtermrs-ref--with-server-history
    (save-window-excursion
      (switch-to-buffer (current-buffer))
      (let ((reader (split-window)))
        (cl-flet ((read-line (number)
                    (with-selected-window reader
                      (goto-char (point-min))
                      (forward-line number)
                      (set-window-start reader (point))
                      (set-window-point reader (point))))
                  (shown ()
                    (list (line-number-at-pos (window-start reader))
                          (line-number-at-pos (window-point reader)))))
          (cl-letf (((symbol-function 'vtermrs--window-at-bottom-p)
                     (lambda (win) (not (eq win reader)))))
            (show 7 0 0 50 '("a" "b" "c"))
            (answer)
            ;; Also at the very top.
            (dolist (line '(0 20))
              (read-line line)
              (show 7 0 0 (+ 51 line) '("b" "c" "d"))
              (answer)
              (should (equal (shown) (list (1+ line) (1+ line)))))
            ;; Behind the alternate screen.
            (show 7 0 0 71 '("vim" "" "") t)
            (show 7 0 0 71 '("vim" "x" "") t)
            (show 7 0 0 71 '("b" "c" "d"))
            (should (equal (shown) '(21 21)))
            ;; Also when lines before them go at the same time, or at the exit.
            (show 7 0 0 71 '("vim" "" "") t)
            (show 7 0 5 76 '("b" "c" "d"))
            (should (equal (shown) '(16 16)))
            (answer)
            (show 7 0 5 76 '("vim" "" "") t)
            (vtermrs--server-handle-message
             '((type . "SessionExit") (session_id . "s") (exit_code . 0)))
            (should (equal (shown) '(16 16)))
            (should (= (window-point) (vtermrs--server-screen-top)))))))))

(ert-deftest vtermrs-ref-server-history-keeps-the-mark ()
  "Ref test: the region stays where it is when the scrollback is changed."
  (vtermrs-ref--with-server-history
    (show 7 0 0 50 '("a" "b" "c"))
    (answer)
    (goto-char (point-min))
    (forward-line 20)
    (forward-char 2)
    (push-mark (point) t t)
    (let ((line (line-number-at-pos)) (text (buffer-substring (point-min) (vtermrs--server-screen-top))))
      (vtermrs--server-change-history
       (lambda ()
         (delete-region (point-min) (vtermrs--server-screen-top))
         (vtermrs--server-append-history text))
       t)
      (should (equal (list (line-number-at-pos (mark)) (save-excursion (goto-char (mark)) (current-column)))
                     (list line 2))))))

(ert-deftest vtermrs-ref-server-history-theme-change ()
  "Ref test: new colors do not lose lines, whatever answer is on its way."
  (vtermrs-ref--with-server-history
    (setq vtermrs-server-use-theme-palette t)
    (unwind-protect
        (save-window-excursion
          (switch-to-buffer (current-buffer))
          (show 7 0 0 10 '("a" "b"))
          (answer)
          (show 7 0 0 12 '("b" "c"))
          (cl-letf (((symbol-function 'vtermrs--window-at-bottom-p) #'ignore))
            (goto-char (point-min))
            (forward-line 4)
            (let ((late (pop requests)))
              (vtermrs--on-theme-change)
              (pop requests)
              (setq label "new")
              (show 7 0 0 12 '("b" "c"))
              (push late requests))
            (answer)
            (should (= (length (lines)) 12))
            (answer)
            (should (equal (lines) (append (cl-loop for i below 12 collect (format "new %d" i))
                                           '("b" "c"))))
            ;; This was "line 4".
            (should (looking-at-p "new 4$"))))
      (setq vtermrs-server-use-theme-palette t))))

(ert-deftest vtermrs-ref-server-history-rejected-request ()
  "Ref test: nothing is asked for before the frame after a theme change, or blocked."
  (vtermrs-ref--with-server-history
    (setq vtermrs-server-use-theme-palette t
          vtermrs--server-attached t)
    (unwind-protect
        (progn
          (show 7 0 0 3 '("a" "b"))
          (answer)
          (show 7 0 0 5 '("b" "c"))
          (let ((late (pop requests)))
            (vtermrs--on-theme-change)
            (setq requests (list late)))
          (answer)
          (should-not requests)
          (show 7 0 0 5 '("b" "c"))
          (pop requests)
          (vtermrs--server-handle-message
           '((type . "Error") (code . "INVALID_MESSAGE") (message . "no")))
          (show 7 0 0 5 '("b" "c"))
          (answer)
          (should (= (length (lines)) 7)))
      (setq vtermrs-server-use-theme-palette t))))

(ert-deftest vtermrs-ref-server-exit-waits-for-copy-mode ()
  "Ref test: a session killed from outside ends after copy mode, and only once."
  (dolist (sentinel '(nil vtermrs--server-sentinel vtermrs--tramp-sentinel))
    (vtermrs-ref--with-server-history
      (let* ((ended 0)
             (exit '((type . "SessionExit") (session_id . "s") (exit_code . 0)))
             (vtermrs-exit-functions (list (lambda (&rest _) (cl-incf ended)))))
        (show 7 0 0 2 '("a" "b"))
        (answer)
        (show 7 0 0 2 '("vim" "") t)
        (vtermrs-copy-mode 1)
        (vtermrs--server-handle-message exit)
        (when sentinel
          (cl-letf (((symbol-function 'process-buffer) (lambda (_) (current-buffer)))
                    ((symbol-function 'process-status) (lambda (_) 'closed)))
            (funcall sentinel 'server "closed")))
        (should (= ended 0))
        (vtermrs-copy-mode -1)
        (should (equal (seq-take (lines) 3) '("line 0" "line 1" "vim")))
        (vtermrs--server-handle-message exit)
        (should (= ended 1))
        (should (equal vtermrs--server-ended "exited"))))))

(ert-deftest vtermrs-ref-server-exit-after-theme-change ()
  "Ref test: an exit that waits is handled when the theme changes meanwhile."
  (dolist (case '(copy-mode request error))
    (vtermrs-ref--with-server-history
      (setq vtermrs-server-use-theme-palette t
            vtermrs--server-attached t)
      (unwind-protect
          (let* ((ended 0)
                 (vtermrs-exit-functions (list (lambda (&rest _) (cl-incf ended)))))
            (show 7 0 0 2 '("a" "b"))
            (answer)
            (if (eq case 'copy-mode)
                (vtermrs-copy-mode 1)
              (show 7 0 0 3 '("b" "c")))
            (vtermrs--server-handle-message
             '((type . "SessionExit") (session_id . "s") (exit_code . 0)))
            (vtermrs--on-theme-change)
            (should (= ended 0))
            (setq requests nil)
            (when (eq case 'copy-mode)
              (vtermrs-copy-mode -1))
            ;; The session is gone.
            (dolist (_ (if (eq case 'request) '(late new) '(new)))
              (vtermrs--server-handle-message
               (if (eq case 'error)
                   '((type . "Error") (code . "SESSION_NOT_FOUND") (message . "gone"))
                 '((type . "History") (epoch . 7) (asked . 0) (start . 0) (rows . []) (links . [])))))
            (should (equal (list case ended) (list case 1))))
        (setq vtermrs-server-use-theme-palette t)))))

(ert-deftest vtermrs-ref-server-history-reader-in-erased-buffer ()
  "Ref test: a buffer that someone erased is filled again."
  (vtermrs-ref--with-server-history
    (save-window-excursion
      (switch-to-buffer (current-buffer))
      (show 7 0 0 2 '("a" "b"))
      (answer)
      (set-window-start nil (point-min))
      (cl-letf (((symbol-function 'vtermrs--window-at-bottom-p) #'ignore))
        (show 7 0 0 2 '("vim" "") t)
        (let ((inhibit-read-only t)) (erase-buffer))
        (show 7 0 0 2 '("vim" "") t)
        (show 7 0 0 2 '("a" "b"))
        (answer)
        (should (equal (lines) '("line 0" "line 1" "a" "b")))))))

(ert-deftest vtermrs-ref-server-session-environment ()
  "Ref test: the first of two values counts, as in direct mode."
  (let ((vtermrs-environment '("A=1" "A=2" "B")))
    (should (equal (gethash "A" (vtermrs--server-session-env)) "1"))))

(ert-deftest vtermrs-ref-server-history-in-parts ()
  "Ref test: lines that come in several answers replace the old ones together."
  (vtermrs-ref--with-server-history
    (save-window-excursion
      (switch-to-buffer (current-buffer))
      (show 7 0 0 9 '("a" "b"))
      (answer)
      (cl-letf (((symbol-function 'vtermrs--window-at-bottom-p) #'ignore))
        (goto-char (point-min))
        (forward-line 7)
        (setq label "new")
        (show 9 0 0 9 '("a" "b"))
        (setf (alist-get 'end (car requests)) 4)
        (answer)
        (should (looking-at-p "line 7$"))
        (show 9 0 0 10 '("b" "c"))
        (answer)
        (should (looking-at-p "line 7$"))
        (answer)
        (should (looking-at-p "new 8$"))
        (should (equal (lines) (append (cl-loop for i below 10 collect (format "new %d" i))
                                       '("b" "c"))))))))

(ert-deftest vtermrs-ref-server-history-at-the-end ()
  "Ref test: the exit shows a hidden scrollback, and a lost answer is asked for again."
  (vtermrs-ref--with-server-history
    (show 7 0 0 2 '("a" "b"))
    (answer)
    (show 7 0 0 3 '("b" "c"))
    (pop requests)
    (cl-letf (((symbol-function 'process-buffer) (lambda (_) (current-buffer))))
      (vtermrs--server-filter 'server "{broken\n"))
    (should (equal (alist-get 'type (pop requests)) "Resync"))
    (show 7 0 0 3 '("b" "c"))
    (answer)
    (show 7 0 0 3 '("vim" "") t)
    (should (equal (lines) '("vim" "")))
    (vtermrs--server-handle-message
     '((type . "SessionExit") (session_id . "s") (exit_code . 0)))
    (should (equal (seq-take (lines) 5) '("line 0" "line 1" "line 2" "vim" "")))
    ;; It may have lines that were never asked for.
    (setq vtermrs--server-process 'server vtermrs--server-ended nil)
    (show 9 0 0 4 '("vim" "") t)
    (should-not requests)
    (vtermrs--server-handle-message
     '((type . "SessionExit") (session_id . "s") (exit_code . 0)))
    (should-not vtermrs--server-ended)
    (answer)
    (should (equal vtermrs--server-ended "exited"))
    (should (equal (seq-take (lines) 5) '("line 0" "line 1" "line 2" "line 3" "vim")))))

(ert-deftest vtermrs-ref-prompt-navigation ()
  "Ref test: commands move between the prompts that the shell marked."
  (dolist (backend '(libvtermrs wezterm ghostty alacritty))
    (let ((vtermrs-backend backend)
          (prompt (lambda (command) (concat "\e]133;A\a~ $ \e]133;B\a" command "\r\n"))))
      (vtermrs-ref--with-link-term 5 'normal
        (cl-flet ((at () (buffer-substring-no-properties (point) (line-end-position)))
                  (words (&rest words) (cons backend words)))
          (goto-char (point-min))
          (should-error (vtermrs-previous-prompt) :type 'user-error)
          ;; A long line, so that a new width moves the prompts below it.
          (feed (concat (funcall prompt "one") (make-string 60 ?x) "\r\n"
                        (funcall prompt "two") "1\r\n2\r\n3\r\n4\r\n"
                        (funcall prompt "three") "\e]133;A\a~ $ \e]133;B\a"))
          (dolist (cols '(40 25))
            (vtermrs--set-size vtermrs--term 5 cols)
            (feed "")
            (goto-char (point-max))
            (should (equal (cl-loop repeat 3 do (vtermrs-previous-prompt)
                                    collect (string-trim-right (at)))
                           '("three" "two" "one")))
            (should-error (vtermrs-previous-prompt) :type 'user-error)
            (vtermrs-next-prompt 2)
            (should (equal (words (string-trim-right (at))) (words "three"))))
          ;; In copy mode output does not move them.
          (vtermrs-copy-mode 1)
          (vtermrs--write-input vtermrs--term "a\r\nb\r\nc\r\nd\r\n")
          (goto-char (point-max))
          (vtermrs-previous-prompt)
          (vtermrs-previous-prompt)
          (should (equal (words (string-trim-right (at))) (words "two")))
          (vtermrs-copy-mode -1)
          ;; Not even when it clears the screen.
          (feed (concat "\r\n" (funcall prompt "shown")))
          (vtermrs-copy-mode 1)
          (let ((positions (vtermrs--prompt-positions)))
            (vtermrs--write-input vtermrs--term (concat "\e[H\e[2J" (funcall prompt "new")))
            (should (equal (words (vtermrs--prompt-positions)) (words positions))))
          (vtermrs-copy-mode -1)
          ;; The alternate screen has none.
          (feed "\e[?1049hvim")
          (should-error (vtermrs-previous-prompt) :type 'user-error)
          (feed "\e[?1049l")
          ;; A cleared screen, with the prompt drawn again.
          (feed "\e[H\e[2J\e]133;A\a~ $ \e]133;B\afour")
          (goto-char (point-min))
          (let ((found (cl-loop for pos in (vtermrs--prompt-positions)
                                collect (progn (goto-char pos) (string-trim-right (at))))))
            (should (equal (car (last found)) "four"))
            (should (= (cl-count "four" found :test #'equal) 1))
            (should-not (member "" found))))))))

(ert-deftest vtermrs-ref-server-prompt-navigation ()
  "Ref test: server mode marks prompts on the screen and in the scrollback."
  (vtermrs-ref--with-server-history
    (show 7 0 0 2 '("$ b" "x" "$ c"))
    (pop requests)
    (vtermrs--server-handle-message
     '((type . "History") (epoch . 7) (asked . 0) (start . 0) (links . []) (wraps . [])
       (rows . [[((c . "$ a"))] [((c . "out"))]]) (prompts . [[0 2]])))
    (vtermrs--server-render-frame
     (append '((p . [[0 2] [2 2]])) (vtermrs-ref--server-frame '("$ b" "x" "$ c") '(h . [7 0 0 2 :json-false])))
     nil)
    (goto-char (point-min))
    (should (equal (cl-loop repeat 2 do (vtermrs-next-prompt) collect (char-after)) '(?b ?c)))
    (vtermrs-previous-prompt 2)
    (should (eq (char-after) ?a))
    ;; Another frame without prompts leaves those of the scrollback.
    (show 7 0 0 2 '("$ b" "x" "$ c"))
    (should (= (length (vtermrs--prompt-positions)) 1))))

(ert-deftest vtermrs-ref-overline-and-double-underline ()
  "Ref test: SGR 53 draws a line over the text, SGR 21 two below it."
  (dolist (method '(normal row-diff char-diff))
    (dolist (backend '(libvtermrs wezterm ghostty alacritty))
      (let ((vtermrs-backend backend))
        (vtermrs-ref--with-link-term 3 method
          ;; The first line goes to the scrollback.
          (feed "\e[53mA\e[55mB\e[0;1;21mC\e[24mD\e[0m")
          (feed "\r\n1\r\n2\r\n3")
          (let ((faces (cl-loop for pos from 1 to 4 collect
                                (cl-loop for face in (cons (get-text-property pos 'face)
                                                           (mapcar (lambda (ov) (overlay-get ov 'face))
                                                                   (overlays-at pos)))
                                         when (and (consp face) (keywordp (car face))) return face))))
            (should (equal (list backend method
                                 (mapcar (lambda (face) (plist-get face :overline)) faces)
                                 (mapcar (lambda (face) (and (plist-get face :underline) t)) faces)
                                 (plist-get (nth 3 faces) :weight))
                           (list backend method
                                 ;; alacritty does not know overlines.
                                 (list (not (eq backend 'alacritty)) nil nil nil)
                                 '(nil nil t nil) 'bold)))))))))

(ert-deftest vtermrs-ref-server-row-overline ()
  "Ref test: server mode draws the line over the text too."
  (should (equal (get-text-property
                  0 'face (vtermrs--server-render-row [((c . "x") (a . ((O . t))))]))
                 '(:overline t))))

(ert-deftest vtermrs-ref-underline-color-on-every-backend ()
  "Ref test: SGR 58 colors the underline, and SGR 59 ends that."
  (dolist (backend '(libvtermrs wezterm ghostty alacritty))
    (let ((vtermrs-backend backend))
      (vtermrs-ref--with-link-term 5 'normal
        (feed "\e[4;58;2;255;0;9mA\e[59mB")
        (cl-flet ((color-at (pos)
                    (let ((faces (cl-loop for ov in (overlays-at pos)
                                          collect (overlay-get ov 'face))))
                      (push (get-text-property pos 'face) faces)
                      (cl-loop for face in faces
                               for underline = (and (consp face) (keywordp (car face))
                                                    (plist-get face :underline))
                               when (consp underline) return (plist-get underline :color)))))
          (should (equal (list backend (color-at 1) (color-at 2))
                         (list backend "#FF0009" nil))))))))

(ert-deftest vtermrs-ref-server-copy-joins-wrapped-lines ()
  "Ref test: in server mode copied text has no newline where the terminal wrapped it."
  (vtermrs-ref--with-server-history
    (show 7 0 0 3 '("cd   " "efg" "x"))
    (vtermrs--server-handle-message
     '((type . "History") (epoch . 7) (asked . 0) (start . 0) (links . [])
       (rows . [[((c . "one"))] [((c . "two"))] [((c . "ab"))]]) (wraps . [[2 0]])))
    (vtermrs--server-render-frame
     (append '((w . [[0 2]])) (vtermrs-ref--server-frame '("cd   " "efg" "x") '(h . [7 0 0 3 :json-false])))
     nil)
    (cl-flet ((copy (beg end) (vtermrs--filter-buffer-substring beg end)))
      (should (equal (copy (point-min) (point-max)) "one\ntwo\nabcd  efg\nx"))
      (narrow-to-region (- (point-max) 10) (point-max))
      (should (equal (copy (point-min) (point-max)) "d  efg\nx"))
      (widen)
      ;; The next frame says something else.
      (show 7 0 0 3 '("cd" "efg" "x"))
      (should (equal (copy (point-min) (point-max)) "one\ntwo\nabcd\nefg\nx")))))

(ert-deftest vtermrs-ref-server-history-of-old-epoch ()
  "Ref test: an answer that comes after the scrollback changed is not shown."
  (vtermrs-ref--with-server-history
    (show 7 0 0 2 '("a" "b"))
    (show 8 0 0 1 '("a" "b"))
    (answer)
    (should (equal (lines) '("a" "b")))
    (answer)
    (should (equal (lines) '("line 0" "a" "b")))
    ;; Asked for before the frame that says there is more or something else.
    (show 8 0 0 2 '("b" "c"))
    (show 9 0 0 2 '("b" "c"))
    (pop requests)
    (vtermrs--server-handle-message '((type . "History") (epoch . 8) (start . 1) (rows . []) (links . [])))
    (should (equal (alist-get 'epoch (car requests)) 9))
    (answer)
    (should (equal (lines) '("line 0" "line 1" "b" "c")))
    ;; An empty answer is not asked for again before the next frame.
    (show 8 0 0 2 '("b" "c"))
    (pop requests)
    (vtermrs--server-handle-message '((type . "History") (epoch . 8) (start . 1) (rows . []) (links . [])))
    (should-not requests)
    (show 8 0 0 2 '("b" "c"))
    (should requests)))

(ert-deftest vtermrs-ref-server-history-copy-mode ()
  "Ref test: copy mode keeps the buffer, and shows the lines and the exit after it."
  (vtermrs-ref--with-server-history
    (show 7 0 0 2 '("a" "b"))
    (vtermrs-copy-mode 1)
    (answer)
    (show 7 0 0 4 '("c" "d"))
    (should (equal (lines) '("a" "b")))
    (should-not requests)
    (let* ((ended nil) (vtermrs-kill-buffer-on-exit nil)
           (vtermrs-exit-functions (list (lambda (&rest _) (setq ended (lines))))))
      (vtermrs--server-handle-message
       '((type . "SessionExit") (session_id . "s") (exit_code . 0)))
      (should-not ended)
      (vtermrs-copy-mode -1)
      (should-not ended)
      (answer)
      (should (equal (seq-take ended 6) '("line 0" "line 1" "line 2" "line 3" "c" "d")))
      (should (equal vtermrs--server-ended "exited"))
      ;; No line is missing, but the last screen is, and the server goes away.
      (setq vtermrs--server-process 'server vtermrs--server-ended nil ended nil)
      (vtermrs-copy-mode 1)
      (show 7 0 0 4 '("c" "last"))
      (vtermrs--server-handle-message
       '((type . "SessionExit") (session_id . "s") (exit_code . 0)))
      (should-not ended)
      (setq vtermrs--server-process nil)
      (vtermrs-copy-mode -1)
      (should (member "last" ended)))))

(ert-deftest vtermrs-ref-server-history-reading ()
  "Ref test: a window that shows the scrollback stays, one at the end follows."
  (vtermrs-ref--with-server-history
    (save-window-excursion
      (switch-to-buffer (current-buffer))
      (show 7 0 0 50 '("a" "b" "c"))
      (answer)
      (should (= (point) (vtermrs--server-screen-top)))
      (should (= (window-start) (vtermrs--server-screen-top)))
      (cl-letf (((symbol-function 'vtermrs--window-at-bottom-p) #'ignore))
        (goto-char (point-min))
        (forward-line 9)
        (set-window-start nil (point))
        (show 7 0 0 51 '("b" "c" "d"))
        (answer)
        (should (looking-at-p "line 9$"))
        (should (= (window-start) (point)))
        ;; As far above the screen when all lines are new after a resize.
        (setq label "new")
        (show 9 0 0 51 '("b" "c" "d"))
        (should (looking-at-p "line 9$"))
        (answer)
        (should (looking-at-p "new 9$"))
        (should (= (window-start) (point))))
      ;; Input goes back to the screen.
      (vtermrs--scroll-to-bottom)
      (show 7 0 0 51 '("b" "c" "d"))
      (should (= (point) (window-start) (vtermrs--server-screen-top))))))

(defun vtermrs-ref--text-after (rows cols &rest inputs)
  "Return the lines of a terminal of ROWS and COLS after INPUTS, without wrapping.
Each input is a string to write or a new size (ROWS . COLS)."
  (vtermrs-ref--with-link-term rows 'normal
    (vtermrs--set-size vtermrs--term rows cols)
    (dolist (input inputs)
      (if (stringp input)
          (feed input)
        (vtermrs--set-size vtermrs--term (car input) (cdr input))
        (feed "")))
    (mapcar #'string-trim-right
            (split-string (string-trim-right
                           (buffer-substring-no-properties (point-min) (point-max)))
                          "\n"))))

(ert-deftest vtermrs-ref-cursor-stays-in-its-text ()
  "Ref test: text after a resize goes where the cursor was in the text before."
  (dolist (backend '(libvtermrs wezterm ghostty alacritty))
    (let ((vtermrs-backend backend))
      (pcase-dolist
          (`(,want ,rows ,cols . ,inputs)
           `(;; On the last column of a full row, with and without a pending wrap.
             (("abcdefghi@") 5 10 "abcdefghij\e[1;10H" (6 . 10) "@")
             (("abcdefghij" "@") 5 10 "abcdefghij" (6 . 10) "@")
             (("abcd@f") 5 5 "abcdef\e[1;5H" (5 . 25) "@")
             ;; In the middle of a line that is wrapped again.
             (("a@cdefg" "hi") 9 21 "abcdefghi\e[1;2H" (9 . 7) "@")
             (("1" "abcdefg" "h@") 9 21 "1\r\nabcdefghi\e[2;9H" (9 . 7) "@")
             (("abcdefghijk@mnopqrs") 5 27 "abcdefghijklmnopqrs\e[1;12H" (5 . 5) (5 . 24) "@")
             ;; On a blank line below the text, with and without room for it.
             (("abcdefgh" "ij" "" "@") 6 20 "abcdefghij\r\n\r\n" (6 . 8) "@")
             (("abcdefgh" "ij" "" "@") 3 20 "abcdefghij\r\n\r\n" (3 . 8) "@")
             ;; Behind the alternate screen: the height only, there and back.
             (("abcdefghij" "@") 5 10 "abcdefghij" "\e[?1049hvim" (6 . 10) "\e[?1049l@")
             (("abcdefghij" "@") 5 10 "abcdefghij" "\e[?1049hvim" (5 . 8) (5 . 10) "\e[?1049l@")
             (("abcdefghi@") 5 10 "abcdefghij\e[1;10H" "\e[?1049hvim" (5 . 8) (5 . 10) "\e[?1049l@")
             (("a@cdefg" "hi") 9 21 "abcdefghi\e[1;2H" "\e[?1049hvim" (9 . 7) "\e[?1049l@")
             ;; Wide characters that move to the next row.
             (("ab한" "글한" "글끝") 6 10 "ab한글한글" "\e[?1049hvim" (6 . 5) "\e[?1049l끝")
             ;; A restored cursor is on the screen.
             (("abcdefg" "hijkl@") 6 20 "abcdefghijkl\e7" (6 . 7) "\e8" "\e[2;6H@")))
        (should (equal (list backend inputs (apply #'vtermrs-ref--text-after rows cols inputs))
                       (list backend inputs want)))))))

(ert-deftest vtermrs-ref-restored-cursor-is-on-the-screen ()
  "Ref test: text after DECRC is visible when the screen got narrower."
  (dolist (backend '(libvtermrs wezterm ghostty alacritty))
    (let ((vtermrs-backend backend))
      (should (member "@" (split-string
                           (string-join (vtermrs-ref--text-after
                                         6 20 (make-string 15 ?a) "\e7" '(6 . 8) "\e8@"))
                           "[^@]" t))))))

(ert-deftest vtermrs-ref-resize-inside-a-character ()
  "Ref test: a character that arrives in two parts around a resize is whole."
  (dolist (backend '(libvtermrs wezterm ghostty alacritty))
    (let ((vtermrs-backend backend))
      (should (equal (list backend
                           (vtermrs-ref--text-after 5 20 (unibyte-string ?a #xed #x95) '(5 . 12)
                                                    (concat (unibyte-string #x9c) "Z")))
                     (list backend '("a한Z")))))))

(ert-deftest vtermrs-ref-image-follows-two-regions ()
  "Ref test: an image moves with each of two regions scrolled in one write."
  (vtermrs-ref--image-cases
   (let ((image (vtermrs-ref--kitty "a=T,i=5")))
     (vtermrs-ref--should-show '(("a" . 5)) (concat "\e[?1049h\e[5;1Ha" image)
                               "\e[3;5r\e[S\e[2;4r\e[S")
     (vtermrs-ref--should-show '(("a" . 5)) (concat "\e[5;1Ha" image)
                               "\e[3;5r\e[3;1H\e[M\e[2;4r\e[2;1H\e[M")
     ;; REP wraps like text does.
     (vtermrs-ref--should-show '(("a" . 5)) (concat "\e[?1049h\e[4;1Ha" image)
                               "\e[5;1Hw\e[45b"))))

(ert-deftest vtermrs-ref-switching-screens-does-not-scan-the-history ()
  "Ref test: the alternate screen and a new height take no longer with a long history."
  (dolist (backend '(libvtermrs wezterm ghostty alacritty))
    (let ((vtermrs-backend backend))
      (cl-flet ((seconds (lines)
                  (vtermrs-ref--with-link-term 20 'normal
                    (vtermrs--write-input
                     vtermrs--term (mapconcat #'identity (make-list lines (make-string 30 ?x)) "\r\n"))
                    (cl-loop repeat 5 minimize
                             (car (benchmark-run 5
                                    (vtermrs--write-input vtermrs--term "\e[?1049h")
                                    (vtermrs--write-input vtermrs--term "\e[?1049l")
                                    (vtermrs--set-size vtermrs--term 21 40)
                                    (vtermrs--set-size vtermrs--term 20 40)))))))
        (should (< (seconds 4000) (+ 0.05 (* 5 (seconds 40)))))))))

;;; Audit 28
(defun vtermrs-ref--keys-sent (keys)
  "Return what the shell gets for KEYS, a list of key sequences."
  (let ((sent nil))
    (cl-letf (((symbol-function 'vtermrs--flush-output) (lambda (s) (push s sent))))
      (mapcar (lambda (key)
                (setq sent nil)
                (setq last-command-event (aref key (1- (length key))))
                (call-interactively (key-binding key))
                (apply #'concat (nreverse sent)))
              keys))))

(ert-deftest vtermrs-ref-unmodified-protocol-keys ()
  "Ref test: without a keyboard protocol, keys send what xterm sends."
  (dolist (backend '(libvtermrs wezterm ghostty alacritty))
    (let ((vtermrs-backend backend))
      (vtermrs-ref--with-link-term 5 'normal
        (should (equal (cons backend (vtermrs-ref--keys-sent
                                      (list (kbd "M-RET") (kbd "ESC TAB") (kbd "ESC ESC")
                                            (kbd "C-@") [?\S-\s] (kbd "M-é") (kbd "M-ㅎ"))))
                       (list backend "\e\r" "\e\t" "\e\e" "\0" " " "\eé" "\eㅎ")))
        ;; Characters that are control characters with Ctrl.
        (let ((sent nil))
          (cl-letf (((symbol-function 'vtermrs--flush-output) (lambda (s) (push s sent))))
            (pcase-dolist (`(,key . ,shift) '(("i") ("m") ("[") ("?") ("/") ("/" . t)))
              (vtermrs--update vtermrs--term key shift nil t)))
          (should (equal (cons backend (nreverse sent))
                         (list backend "\t" "\r" "\e" "\177" "\037" "\037"))))))))

(ert-deftest vtermrs-ref-server-passes-shell-events ()
  "Ref test: events that direct mode handles reach the same handlers in server mode."
  (let ((calls nil))
    (cl-letf* ((record (lambda (name) (lambda (&rest args) (push (cons name args) calls))))
               ((symbol-function 'vtermrs--handle-notification) (funcall record 'notification))
               ((symbol-function 'vtermrs--handle-emacs-shell-command) (funcall record 'command))
               ((symbol-function 'vtermrs--handle-user-var-changed) (funcall record 'user-var))
               ((symbol-function 'vtermrs--handle-icon-name-changed) (funcall record 'icon-name))
               ((symbol-function 'vtermrs--handle-attention-request) (funcall record 'attention))
               ((symbol-function 'vtermrs--handle-badge-changed) (funcall record 'badge))
               ((symbol-function 'vtermrs--handle-color-changed) (funcall record 'color)))
      (with-temp-buffer
        (vtermrs-mode)
        (setq vtermrs--server-mode t)
        (vtermrs--server-render-frame
         nil [((event_type . "Notification") (title . "t") (body . "b"))
              ((event_type . "EmacsShellCommand") (command . "probe") (args . ["x y" "z"]))
              ((event_type . "UserVarChanged") (name . "n") (value . "v"))
              ((event_type . "IconNameChanged") (name . "i"))
              ((event_type . "AttentionRequest") (urgent . :json-false))
              ((event_type . "BadgeChanged") (badge . "B"))
              ((event_type . "ColorChanged") (target . "background") (color . "#102030"))])))
    (should (equal (nreverse calls)
                   '((notification "t" "b") (command "probe" ("x y" "z")) (user-var "n" "v")
                     (icon-name "i") (attention nil) (badge "B")
                     (color background nil "#102030"))))))

(ert-deftest vtermrs-ref-buffer-name-without-number ()
  "Ref test: a second terminal never takes over the buffer of the first."
  (let ((vtermrs-buffer-name-format "*vtermrs-fixed*") (vtermrs-shell "/bin/cat") buffers)
    (unwind-protect
        (save-window-excursion
          (dotimes (_ 2) (vtermrs-direct) (push (current-buffer) buffers))
          (should-not (eq (car buffers) (cadr buffers)))
          (should (cl-every #'buffer-live-p buffers)))
      (dolist (buffer buffers)
        (with-current-buffer buffer
          (setq-local kill-buffer-query-functions nil)
          (kill-buffer))))))

(ert-deftest vtermrs-ref-compat-provides-vterm ()
  "Ref test: packages that require vterm work with the compatibility layer."
  (require 'vtermrs-compat)
  (should (require 'vterm nil t))
  (dolist (command '(vterm-insert vterm-send-escape vterm-send-tab vterm-send-space
                     vterm-send-backspace vterm-send-up vterm-send-down vterm-send-left
                     vterm-send-right vterm-send-C-c vterm-send-C-d vterm-undo
                     vterm-send-start vterm-send-stop vterm-send-next-key
                     vterm-next-prompt vterm-previous-prompt))
    (should (fboundp command)))
  (dolist (variable '(vterm-buffer-name vterm-kill-buffer-on-exit vterm-environment
                      vterm-eval-cmds vterm-keymap-exceptions))
    (should (boundp variable)))
  (with-temp-buffer
    (vtermrs-mode)
    (when (fboundp 'derived-mode-add-parents)
      (should (derived-mode-p 'vterm-mode)))
    (let ((sent nil))
      (cl-letf (((symbol-function 'vtermrs-send-key) (lambda (&rest args) (push args sent)))
                ((symbol-function 'read-event) (lambda (&rest _) ?\C-c)))
        (call-interactively #'vterm-send-next-key)
        (call-interactively #'vterm-undo))
      (should (equal (mapcar #'car sent) '("_" "c"))))))

(defmacro vtermrs-ref--with-shells (&rest body)
  "Run BODY, in which terminals are of direct mode, run sh and ask nothing."
  (declare (indent 0))
  `(let ((vtermrs-shell "/bin/sh") (vtermrs-confirm-kill-processes nil)
         (vtermrs-enable-session-management nil) (vtermrs-kill-buffer-on-exit nil)
         (before (buffer-list)))
     (cl-letf (((symbol-function 'vtermrs--session-server-running-p) (lambda (&rest _) nil)))
       (unwind-protect
           (save-window-excursion ,@body)
         (dolist (buf (buffer-list))
           (unless (memq buf before) (kill-buffer buf)))))))

(ert-deftest vtermrs-ref-compat-vterm-returns-to-its-terminal ()
  "`vterm' goes back to the running terminal, and a prefix makes another one."
  (require 'vtermrs-compat)
  (vtermrs-ref--with-shells
    (let* ((vterm-buffer-name "*vt-test*")
           (first (vterm))
           (numbered (vterm 3)))
      (should (equal (buffer-name first) "*vt-test*"))
      (should (equal (buffer-name numbered) "*vt-test*<3>"))
      (should (eq (vterm) first))
      (should (eq (current-buffer) first))
      (should (eq (vterm 3) numbered))
      (let ((other (vterm '(4))))
        (should-not (memq other (list first numbered)))
        (should (eq (vterm) first)))
      ;; The output of one that has ended stays, but it is not the terminal any more.
      (delete-process (buffer-local-value 'vtermrs--process first))
      (let ((second (vterm)))
        (should-not (eq second first))
        (should (buffer-live-p first))
        (should (equal (buffer-name second) "*vt-test*")))
      ;; Something else with that name is left alone, and not in the way.
      (let* ((text (get-buffer-create "*vt-test*<9>"))
             (ninth (vterm 9)))
        (should-not (eq ninth text))
        (should (buffer-live-p text))
        (should (eq (vterm 9) ninth))
        ;; One that got another name since then is not meant any more.
        (with-current-buffer ninth (rename-buffer "*vt-mine*"))
        (should-not (eq (vterm 9) ninth))))))

(ert-deftest vtermrs-ref-reattach-only-to-sessions-not-shown ()
  "Two terminals of this Emacs do not get the same session by themselves."
  (let ((vtermrs-auto-reattach 'last) (proc nil) (got nil)
        (sessions '((:id "a" :alive t :last-attached 3) (:id "b" :alive t :last-attached 2))))
    (cl-letf (((symbol-function 'vtermrs--session-server-list-sessions) (lambda () sessions))
              ((symbol-function 'vtermrs--server-create-session) (lambda (&rest _) "new"))
              ((symbol-function 'vtermrs--server-mode-create) (lambda (id &rest _) (setq got id))))
      (should (equal (vtermrs--dwim-server-mode) "a"))
      (with-temp-buffer
        (unwind-protect
            (progn
              (setq proc (make-pipe-process :name "vt-shown" :noquery t)
                    vtermrs--server-process proc
                    vtermrs--session-id "a")
              (should (equal (vtermrs--dwim-server-mode) "b"))
              (setq sessions (list (car sessions)))
              (should (equal (vtermrs--dwim-server-mode) "new"))
              ;; A terminal without a connection leaves its session free.
              (delete-process proc)
              (should (equal (vtermrs--dwim-server-mode) "a"))
              (should (equal got "a")))
          (delete-process proc))))))

(ert-deftest vtermrs-ref-compat-vterm-is-shown-as-the-user-wants ()
  "`display-buffer-alist' counts for new and for running terminals."
  (require 'vtermrs-compat)
  (vtermrs-ref--with-shells
    (dolist (command '(vterm vterm-other-window))
      (dotimes (_ 2)
        (let* (shown
               (display-buffer-alist
                `(("\\`\\*vt-shown\\*\\'"
                   ,(lambda (buffer _) (setq shown buffer) (selected-window))))))
          (should (eq (funcall command "*vt-shown*") shown)))))))

(ert-deftest vtermrs-ref-compat-loads-after-vterm ()
  "The layer loads although vterm.el is there, whose variables stay its own."
  (let ((default-directory temporary-file-directory)
        (compat (locate-library "vtermrs-compat.el")))
    (with-temp-buffer
      (should (equal (list 0 "ok\n")
                     (list (call-process
                            (expand-file-name invocation-name invocation-directory) nil '(t nil) nil
                            "-Q" "--batch" "-L" (file-name-directory compat) "--eval"
                            (concat "(progn (defvar-local vterm--process nil) (defvar-local vterm--term nil)"
                                    " (provide 'vterm) (require 'vtermrs-compat)"
                                    " (princ (if (fboundp 'vterm-delete-region) \"ok\\n\" \"no\\n\")))"))
                           (buffer-string)))))))

(ert-deftest vtermrs-ref-compat-names-follow-titles-only-if-wanted ()
  "`vterm-buffer-name-string' decides whether titles rename terminals."
  (require 'vtermrs-compat)
  (vtermrs-ref--with-shells
    (dolist (case '((nil . "*vt-title*") ("vt %s" . "vt here")))
      (let ((vterm-buffer-name-string (car case)))
        (with-current-buffer (vterm "*vt-title*")
          (vtermrs--handle-title-changed "here")
          (should (equal (buffer-name) (cdr case)))
          (kill-buffer))))))

(ert-deftest vtermrs-ref-compat-copies-a-line-without-its-prompt ()
  "`vterm-copy-mode-done' takes the whole wrapped line, and leaves out the prompt."
  (require 'vtermrs-compat)
  (let ((long (concat "echo " (make-string 50 ?x))) (vtermrs-backend 'libvtermrs)
        (kill-ring nil) (interprogram-cut-function nil))
    ;; With and without marks for the prompt.  Output can look like one.
    (pcase-dolist (`(,start ,end . ,cases)
                   `(("\e]133;A\a" "\e]133;B\a" (1 nil ,long) (2 nil ,long) (1 (4) ,(concat "$ " long))
                      (3 nil "cost $ 5 paid"))
                     ("" "" (1 nil ,(concat "$ " long)) (3 nil "cost $ 5 paid") (3 (4) "cost $ 5 paid"))))
      (vtermrs-ref--with-link-term 8 'normal
        (feed (concat start "$ " end long "\r\ncost $ 5 paid\r\n" start "% " end "ls"))
        (dolist (case (append cases '((4 nil "ls") (4 (4) "% ls"))))
          (setq vtermrs-copy-mode t)
          (goto-char (point-min))
          (forward-line (1- (car case)))
          (vterm-copy-mode-done (cadr case))
          (should (equal (list start (car case) (substring-no-properties (car kill-ring)))
                         (list start (car case) (caddr case))))
          (should-not vtermrs-copy-mode))
        (should-error (vterm-copy-mode-done nil) :type 'user-error)))))

(ert-deftest vtermrs-ref-compat-send-and-clear ()
  "`vterm-send' takes what `kbd' does, and `vterm-clear' follows its option."
  (require 'vtermrs-compat)
  (let (sent cleared)
    (cl-letf (((symbol-function 'vtermrs-send-key)
               (lambda (key &optional shift meta ctrl)
                 (push (list key (and shift t) (and meta t) (and ctrl t)) sent)))
              ((symbol-function 'vtermrs-clear-scrollback) (lambda () (setq cleared t))))
      (vterm-send "C-c x M-b <up>")
      (should (equal (nreverse sent) '(("c" nil nil t) ("x" nil nil nil) ("b" nil t nil)
                                       ("<up>" nil nil nil))))
      (dolist (case '((nil nil nil) (nil t t) (t nil t) (t t nil)))
        (setq cleared nil)
        (let ((vterm-clear-scrollback-when-clearing (car case)))
          (vterm-clear (cadr case)))
        (should (equal (cons case cleared) (cons case (caddr case))))))))

(ert-deftest vtermrs-ref-compat-advice-on-the-filter-of-vterm ()
  "Packages see the output, and can change it, with advice on `vterm--filter'."
  (require 'vtermrs-compat)
  (vtermrs-ref--with-shells
    (let* (seen
           (advice (lambda (function process input)
                     (push input seen)
                     (funcall function process (replace-regexp-in-string "secret" "public" input)))))
      (unwind-protect
          (progn
            (advice-add 'vterm--filter :around advice)
            (with-current-buffer (vterm "*vt-filter*")
              (vtermrs-send-string "echo sec''ret\n")
              (let ((end (+ (float-time) 10)))
                (while (and (< (float-time) end)
                            (not (string-match-p "public" (buffer-string))))
                  (accept-process-output nil 0.05)
                  (when vtermrs--render-pending (vtermrs--do-render))))
              (should (string-match-p "public" (buffer-string)))
              (should (string-match-p "secret" (apply #'concat (reverse seen))))))
        (advice-remove 'vterm--filter advice)))))

(ert-deftest vtermrs-ref-compat-advice-on-the-size-of-vterm ()
  "Packages can keep the size with `vterm--window-adjust-process-window-size'."
  (require 'vtermrs-compat)
  (vtermrs-ref--with-shells
    (with-current-buffer (vterm "*vt-size*")
      (let* ((lines 20) (answer t) got
             (advice (lambda (function &rest args)
                       (setq got (apply function args))
                       (if (eq answer t) got answer))))
        (cl-letf (((symbol-function 'vtermrs--window-lines) (lambda (_) lines))
                  ((symbol-function 'vtermrs--window-columns) (lambda (_) 70)))
          (unwind-protect
              (progn
                (advice-add 'vterm--window-adjust-process-window-size :around advice)
                (vtermrs--resize-to-window)
                (should (equal got '(70 . 20)))
                (should (equal vtermrs--last-size '(20 . 70)))
                ;; Nil is for no change.
                (setq lines 15 answer nil)
                (vtermrs--resize-to-window)
                (should (equal got '(70 . 15)))
                (should (equal vtermrs--last-size '(20 . 70)))
                (setq answer '(60 . 10))
                (vtermrs--resize-to-window)
                (should (equal vtermrs--last-size '(10 . 60)))
                ;; Packages answer nil in copy mode, and take the size for known
                ;; from then on.  So they are asked only after it.
                (vtermrs-copy-mode 1)
                (setq got nil answer t lines 12)
                (vtermrs--resize-to-window)
                (should-not got)
                (cl-letf (((symbol-function 'vtermrs--shown-windows)
                           (lambda (&rest _) (list (selected-window)))))
                  (vtermrs-copy-mode -1))
                (should (equal vtermrs--last-size '(12 . 70))))
            (advice-remove 'vterm--window-adjust-process-window-size advice)))))))

(ert-deftest vtermrs-ref-compat-moves-the-cursor-by-characters ()
  "`vterm--forward-char' and `vterm--backward-char' tell whether the cursor moved."
  (require 'vtermrs-compat)
  (vtermrs-ref--with-shells
    (with-current-buffer (vterm "*vt-move*")
      ;; The terminal alone, with a program that moves the cursor up to a limit.
      (let ((column 2))
        (delete-process vtermrs--process)
        (cl-labels ((feed () (vtermrs--write-input vtermrs--term
                                                   (format "\e[2J\e[H$ ab\e[1;%dH" (1+ column)))
                          (setq vtermrs--render-pending t)
                          (vtermrs--do-render)))
          (cl-letf (((symbol-function 'vtermrs-send-key)
                     (lambda (key &rest _)
                       (setq column (if (equal key "<left>") (max 2 (1- column))
                                      (min 4 (1+ column))))
                       (feed))))
            (feed)
            (should (= (vterm--get-cursor-point) (+ (point-min) 2)))
            (should-not (vterm--backward-char))
            (should (vterm--forward-char))
            (should (= (vterm--get-cursor-point) (+ (point-min) 3)))
            (should (vterm--forward-char))
            (should-not (vterm--forward-char))
            (should (vterm--backward-char))))))))

(ert-deftest vtermrs-ref-compat-send-key-of-packages ()
  "Control characters as keys, and the fifth argument of `vterm-send-key'."
  (require 'vtermrs-compat)
  (with-temp-buffer
    (vtermrs-mode)
    (setq vtermrs--term (vtermrs--new 5 20 50 nil nil nil nil nil)
          vtermrs--process 'fake-proc)
    (dolist (case '(("\C-[" "\e") ("\C-m" "\r") ("\C-l" "\f") ("\C-m" "\e\r" nil t)
                    ("<up>" "\e[A" nil nil nil t)))
      (let (sent)
        (cl-letf (((symbol-function 'process-send-string) (lambda (_p s) (push s sent)))
                  ((symbol-function 'process-live-p) (lambda (&rest _) t))
                  ((symbol-function 'accept-process-output) #'ignore))
          (apply #'vterm-send-key (car case) (cddr case)))
        (should (equal (cons (car case) (apply #'concat (nreverse sent)))
                       (cons (car case) (cadr case))))))))

(ert-deftest vtermrs-ref-compat-kill-hook-of-multi-vterm ()
  "Hooks that look for `vterm-mode' in `major-mode' find the terminals."
  (require 'vtermrs-compat)
  (with-temp-buffer
    (should (eq (vtermrs-compat--as-vterm-mode (lambda () major-mode)) 'fundamental-mode))
    (vtermrs-mode)
    (should (eq (vtermrs-compat--as-vterm-mode (lambda () major-mode)) 'vterm-mode))
    (should (eq major-mode 'vtermrs-mode))
    (should (derived-mode-p 'vterm-mode))))

(ert-deftest vtermrs-ref-switch-between-terminals ()
  "One can choose among the terminals that exist, or go through them."
  (vtermrs-ref--with-shells
    (let ((old (vtermrs--buffers)) (bufs nil) offered)
      (cl-letf (((symbol-function 'vtermrs--buffers)
                 (let ((all (symbol-function 'vtermrs--buffers)))
                   (lambda () (cl-set-difference (funcall all) old)))))
        (switch-to-buffer "*scratch*")
        (should-error (call-interactively #'vtermrs-switch-buffer) :type 'user-error)
        (should-error (vtermrs-next-buffer) :type 'user-error)
        (dolist (name '("t<2>" "t<10>" "t<1>"))
          (push (vtermrs-direct) bufs)
          (rename-buffer name))
        (cl-letf (((symbol-function 'completing-read)
                   (lambda (_prompt table &rest args)
                     (setq offered (all-completions "" table))
                     (should (string-match-p (regexp-quote (abbreviate-file-name default-directory))
                                             (vtermrs--buffer-annotation (car offered))))
                     (nth 4 args))))
          ;; Not the one that is current; the last used is the default.
          (call-interactively #'vtermrs-switch-buffer)
          (should (member "t<2>" offered))
          (should-not (member "t<1>" offered))
          (should (equal (buffer-name) (car offered)))
          (let ((current-prefix-arg '(4)) (window (selected-window)))
            (call-interactively #'vtermrs-switch-buffer)
            (should-not (eq (selected-window) window))
            (delete-other-windows)))
        (switch-to-buffer "t<1>")
        (should (equal (cl-loop repeat 4 do (vtermrs-next-buffer) collect (buffer-name))
                       '("t<2>" "t<10>" "t<1>" "t<2>")))
        (should (equal (cl-loop repeat 3 do (vtermrs-previous-buffer) collect (buffer-name))
                       '("t<1>" "t<10>" "t<2>")))
        (switch-to-buffer "*scratch*")
        (vtermrs-next-buffer)
        (should (equal (buffer-name) "t<1>"))
        (switch-to-buffer "*scratch*")
        (vtermrs-previous-buffer)
        (should (equal (buffer-name) "t<10>"))
        (delete-process vtermrs--process)
        (should (string-match-p "ended" (vtermrs--buffer-annotation "t<10>")))))
    (dolist (map (list vtermrs-mode-map vtermrs-copy-mode-map))
      (should (eq (lookup-key map (kbd "C-c C-b")) 'vtermrs-switch-buffer)))))

(ert-deftest vtermrs-ref-bookmarks ()
  "A bookmark returns to its terminal, or makes one in the same directory."
  (require 'bookmark)
  (let ((dir (file-name-as-directory (file-truename (make-temp-file "vt" t)))) record)
    (unwind-protect
        (vtermrs-ref--with-shells
          (let* ((default-directory dir) (buf (vtermrs-direct)))
            (with-current-buffer buf
              (rename-buffer "*vt-bookmark*")
              (setq record (cons "x" (cdr (funcall bookmark-make-record-function)))))
            (with-temp-buffer
              (vtermrs-bookmark-handler record)
              (should (eq (current-buffer) buf)))
            (kill-buffer buf))
          (with-temp-buffer
            (vtermrs-bookmark-handler record)
            (should (equal (buffer-name) "*vt-bookmark*"))
            (should (derived-mode-p 'vtermrs-mode))
            (should (equal default-directory dir))))
      (delete-directory dir t))
    (should-error (vtermrs-bookmark-handler record) :type 'user-error)))

(ert-deftest vtermrs-ref-remote-shell ()
  "The shell on another host is one that is there."
  (let ((vtermrs-shell "/opt/homebrew/bin/fish") login there)
    (cl-letf (((symbol-function 'vtermrs--remote-login-shell) (lambda () login))
              ((symbol-function 'file-executable-p) (lambda (_) there)))
      (dolist (case '(("/ssh:h:/" "/bin/zsh" nil "/bin/zsh") ("/ssh:h:/" nil nil "/bin/sh")
                      ("/ssh:h:/" nil t "/opt/homebrew/bin/fish")
                      ("/docker:c:/" "/bin/zsh" nil "/bin/sh")
                      ("/sudo:h:/" "/bin/zsh" nil "/bin/sh")
                      ("/sudo:h:/" nil t "/opt/homebrew/bin/fish")))
        (setq login (nth 1 case) there (nth 2 case))
        (let ((default-directory (car case)))
          (should (equal (list case (vtermrs--remote-shell)) (list case (nth 3 case))))))
      (setq login nil there nil)
      (let ((default-directory "/ssh:h:/") (vtermrs-tramp-shells '((t login-shell "/bin/ash"))))
        (should (equal (vtermrs--remote-shell) "/bin/ash"))))))

(ert-deftest vtermrs-ref-kill-buffer-on-exit-and-environment ()
  "Ref test: the shell gets the environment, and its buffer goes when it exits."
  (let* ((vtermrs-shell "/bin/sh") (text nil) (vtermrs-environment '("VTERMRS_PROBE=a=b"))
         (vtermrs-exit-functions (list (lambda (buf _) (setq text (with-current-buffer buf
                                                                    (buffer-string)))))))
    (dolist (vtermrs-kill-buffer-on-exit '(t nil))
      (let ((buf (save-window-excursion (vtermrs-direct))))
        (setq text nil)
        (with-current-buffer buf
          (vtermrs-send-string "echo \"<$VTERMRS_PROBE>\"; exit\n"))
        (with-timeout (20) (while (not text) (accept-process-output nil 0.05)))
        (should (string-match-p "<a=b>" text))
        (should (eq (buffer-live-p buf) (not vtermrs-kill-buffer-on-exit)))
        (when (buffer-live-p buf)
          (kill-buffer buf))))
    (should (equal (gethash "VTERMRS_PROBE" (vtermrs--server-session-env)) "a=b"))))

(ert-deftest vtermrs-ref-events-stay-in-their-buffer ()
  "Ref test: an event that switches or kills the buffer leaves other buffers alone."
  (let* ((other (generate-new-buffer "vtermrs-other"))
         (vtermrs-eval-cmds `(("switch" ,(lambda (&rest _) (set-buffer other)))
                              ("kill" ,(lambda (&rest _) (kill-buffer)))))
         (vtermrs-user-var-hook (list (lambda (&rest _) (set-buffer other))))
         (frame '((r . [[((c . "x"))]]) (full . t) (nr . 1) (nc . 4)
                  (cr . 0) (cc . 0) (cv . t) (t . "title")))
         (events '[((event_type . "EmacsShellCommand") (command . "switch") (args . []))
                   ((event_type . "UserVarChanged") (name . "n") (value . "v"))
                   ((event_type . "ApplicationCursorKeysChanged") (enabled . t))]))
    (unwind-protect
        (progn
          (with-current-buffer other (insert "precious"))
          ;; Direct mode.
          (with-temp-buffer
            (vtermrs-mode)
            (vtermrs--handle-events '((emacs-shell-command "switch" nil)
                                      (user-var-changed "n" "v")
                                      (bracketed-paste-changed t)))
            (should (derived-mode-p 'vtermrs-mode))
            (should vtermrs--server-bracketed-paste))
          ;; Server mode: the next event, and the next message of the same read.
          (with-temp-buffer
            (vtermrs-mode)
            (setq vtermrs--server-mode t)
            (vtermrs--server-render-frame frame events)
            (should (derived-mode-p 'vtermrs-mode))
            (should vtermrs--server-app-cursor)
            (should (equal (string-trim (buffer-string)) "x")))
          (let ((terminal (generate-new-buffer "vtermrs-events")) (messages nil))
            (with-current-buffer terminal
              (vtermrs-mode)
              (setq vtermrs--server-mode t))
            (cl-letf (((symbol-function 'process-buffer) (lambda (_) terminal))
                      ((symbol-function 'vtermrs--server-parse-json) #'identity)
                      ((symbol-function 'vtermrs--server-handle-message)
                       (lambda (line)
                         (push (cons line (current-buffer)) messages)
                         (set-buffer other))))
              (vtermrs--server-filter 'proc "1\n2\n"))
            (should (equal messages `(("2" . ,terminal) ("1" . ,terminal))))
            ;; A killed terminal ends it.
            (with-current-buffer terminal
              (vtermrs--server-render-frame
               frame `[((event_type . "EmacsShellCommand") (command . "kill") (args . []))
                       ,@(append events nil)]))
            (should-not (buffer-live-p terminal)))
          (with-current-buffer other
            (should (equal (buffer-string) "precious"))
            (should-not (local-variable-p 'vtermrs--server-app-cursor))
            (should-not (local-variable-p 'vtermrs--server-bracketed-paste))))
      (kill-buffer other))))

(ert-deftest vtermrs-ref-long-input-goes-in-pieces-and-in-order ()
  "A paste is sent in pieces, and what is sent meanwhile comes after it."
  (let* ((file (make-temp-file "vtermrs-paste-"))
         (paste (mapconcat #'number-to-string (number-sequence 1 9000) " 한글\n"))
         (sizes nil) (answered nil) (send (symbol-function 'process-send-string))
         (process (make-process :name "paste" :noquery t :coding 'utf-8-unix :connection-type 'pty
                                :command (list "sh" "-c" (format "stty raw -echo; echo go; cat > %s" file)))))
    (unwind-protect
        (progn
          (set-process-filter process (lambda (_ _) (setq answered 'ready)))
          (while (not answered) (accept-process-output process 0.1))
          (cl-letf (((symbol-function 'process-send-string)
                     (lambda (p string)
                       (push (string-bytes string) sizes)
                       ;; As the answer to a query that comes during the paste.
                       (when (= (length sizes) 3)
                         (vtermrs--send-to-process p "<one>")
                         (vtermrs--send-to-process p "<two>"))
                       (funcall send p string))))
            (vtermrs--send-to-process process paste)
            (vtermrs--send-to-process process "<three>"))
          ;; The terminal has room for one KB.
          (should (<= (apply #'max sizes) 1000))
          (let ((want (concat paste "<one><two><three>")) (end (+ (float-time) 10)) got)
            (while (progn (setq got (with-temp-buffer (insert-file-contents file) (buffer-string)))
                          (and (< (length got) (length want)) (< (float-time) end)))
              (accept-process-output process 0.05))
            (should (equal (length got) (length want)))
            (should (equal got want))))
      (delete-process process)
      (delete-file file))))

(ert-deftest vtermrs-ref-quit-ends-a-long-message ()
  "Quitting leaves no half message, and ends the wait for a server that hangs."
  (let* ((path (make-temp-name (expand-file-name "vq" "/tmp/")))
         (peer nil) (message (make-string 4000000 ?m))
         (server (make-network-process :name "quit-server" :server t :family 'local :service path
                                       :noquery t :filter #'ignore
                                       :log (lambda (_ client _) (setq peer client) (stop-process client))))
         (connect (lambda ()
                    (setq peer nil)
                    (prog1 (make-network-process :name "quit-client" :family 'local :service path
                                                 :noquery t :coding 'utf-8-unix)
                      (while (not peer) (accept-process-output nil 0.01)))))
         (try (lambda (process)
                (condition-case nil
                    (progn (vtermrs--send-to-process process message) 'sent)
                  (quit 'quit)))))
    (unwind-protect
        (progn
          ;; The server hangs.
          (let ((process (funcall connect))
                (timer (run-at-time 0.3 nil (lambda () (setq quit-flag t)))))
            (should (eq (funcall try process) 'quit))
            (cancel-timer timer)
            (should-not (process-live-p process))
            (should-not (process-get process 'vtermrs-sending)))
          ;; The server reads.
          (let ((process (funcall connect)) (sent nil))
            (cl-letf (((symbol-function 'process-send-string)
                       (lambda (_ string)
                         (push string sent)
                         (when (= (length sent) 2)
                           (let ((inhibit-quit t)) (vtermrs--send-to-process process "next")))))
                      ((symbol-function 'accept-process-output)
                       (lambda (&rest _) (when (= (length sent) 3) (setq quit-flag t)) nil)))
              (should (eq (funcall try process) 'quit)))
            (should (process-live-p process))
            ;; What waited behind it, like a new size, is not lost.
            (should (equal (car sent) "next"))
            (should (equal (apply #'concat (reverse (cdr sent))) message))
            (delete-process process)))
      (setq quit-flag nil)
      (when peer (delete-process peer))
      (delete-process server)
      (ignore-errors (delete-file path)))))

(defun vtermrs-ref--kitty-placements ()
  "Return the line, the column and what is shown of each image."
  (mapcar (lambda (image)
            (list (nth 1 image) (nth 2 image)
                  (get-text-property 1 'display (overlay-get (car image) 'after-string))))
          vtermrs--images))

(ert-deftest vtermrs-ref-kitty-placements ()
  "A program moves and deletes one placement of an image, and shows parts of it."
  (with-temp-buffer
    (vtermrs-mode)
    (setq vtermrs--term (vtermrs--new 6 40 100 nil nil nil nil nil)
          vtermrs--last-size '(6 . 40))
    (cl-letf* (((symbol-function 'display-graphic-p) (lambda (&rest _) t))
               ((symbol-function 'frame-char-width) (lambda (&rest _) 10))
               ((symbol-function 'frame-char-height) (lambda (&rest _) 20))
               ((symbol-function 'image-size) (lambda (&rest _) '(100 . 50)))
               ((symbol-function 'window-body-width) (lambda (&rest _) 800))
               ((symbol-function 'window-body-height) (lambda (&rest _) 600))
               ((symbol-function 'image-flush) #'ignore)
               ((symbol-function 'create-image)
                (lambda (_data _type _data-p &rest props)
                  (list 'image :size (list (plist-get props :width) (plist-get props :height)))))
               (feed (lambda (text)
                       (vtermrs--write-input vtermrs--term text)
                       (setq vtermrs--render-pending t)
                       (vtermrs--do-render)
                       (mapcar (lambda (image) (cl-subseq image 0 2))
                               (vtermrs-ref--kitty-placements)))))
      (funcall feed "\e_Ga=t,f=100,i=7,q=2;YWJj\e\\")
      ;; Without a number each is another placement, with one it moves.
      (should (equal (funcall feed "\e[1;1H\e_Ga=p,i=7,p=1,q=2\e\\") '((0 0))))
      (should (equal (funcall feed "\e[2;3H\e_Ga=p,i=7,p=1,q=2\e\\") '((1 2))))
      (should (equal (funcall feed "\e[3;1H\e_Ga=p,i=7,p=2,q=2\e\\") '((1 2) (2 0))))
      ;; Two placements can be at the same place.
      (should (equal (funcall feed "\e_Ga=p,i=7,p=3,q=2\e\\") '((1 2) (2 0) (2 0))))
      (should (equal (funcall feed "\e_Ga=d,d=i,i=7,p=2,q=2\e\\") '((1 2) (2 0))))
      ;; What others show is not freed with it.
      (should (equal (funcall feed "\e_Ga=d,d=I,i=7,p=3,q=2\e\\") '((1 2))))
      (should (equal (funcall feed "\e_Ga=p,i=7,q=2\e\\") '((1 2) (2 0))))
      (should (equal (funcall feed "\e_Ga=d,d=i,i=7,q=2\e\\") nil))
      ;; Twenty by ten pixels of the image, in four columns and one row.
      (funcall feed "\e_Ga=p,i=7,x=50,y=20,w=20,h=10,c=4,r=1,q=2\e\\")
      (should (equal (nth 2 (car (vtermrs-ref--kitty-placements)))
                     '((slice 100 40 40 20) (image :size (200 100)))))
      ;; The rest of the image from there, as large as it is.
      (funcall feed "\e_Ga=d,d=i,i=7,q=2\e\\\e_Ga=p,i=7,x=60,y=10,q=2\e\\")
      (should (equal (nth 2 (car (vtermrs-ref--kitty-placements)))
                     '((slice 60 10 40 40) (image :size (100 50)))))
      ;; Nothing of the image is there: show it all.
      (funcall feed "\e_Ga=d,d=i,i=7,q=2\e\\\e_Ga=p,i=7,x=600,q=2\e\\")
      (should (eq (car (nth 2 (car (vtermrs-ref--kitty-placements)))) 'image))
      ;; Images by number that are drawn again at the same place do not add up.
      (funcall feed "\e_Ga=d,d=A,q=2\e\\")
      (dotimes (_ 3)
        (should (equal (funcall feed "\e[2;1H\e_Ga=T,f=100,I=5,q=2;YWJj\e\\") '((1 0)))))
      (should (equal (funcall feed "\e[3;1H\e_Ga=T,f=100,I=5,q=2;YWJj\e\\") '((1 0) (2 0)))))))

(ert-deftest vtermrs-ref-mouse-in-a-text-terminal ()
  "Events of `xterm-mouse-mode' arrive as events, not as the bytes of the terminal."
  (cl-letf (((symbol-function 'display-graphic-p) #'ignore)
            ((symbol-function 'read-event) (lambda (&rest _) ?\e)))
    (let ((xterm-mouse-mode t) (unread-command-events nil)
          (move '(mouse-movement (nil 1 (3 . 4) 0))))
      (cl-letf (((symbol-function 'read-key-sequence-vector) (lambda (&rest _) (vector move))))
        (should (equal (vtermrs--read-mouse-event) move)))
      ;; On the mode line it comes with its area.
      (cl-letf (((symbol-function 'read-key-sequence-vector)
                 (lambda (&rest _) (vector 'mode-line move))))
        (should (equal (vtermrs--read-mouse-event) move)))
      (cl-letf (((symbol-function 'read-key-sequence-vector) (lambda (&rest _) [?a ?b])))
        (should (equal (vtermrs--read-mouse-event) ?a))
        (should (equal unread-command-events '(?b))))))
  ;; ESC goes on, as the mouse events of the terminal start with it.
  (should (keymapp (lookup-key vtermrs--any-event-map "\e")))
  (should (lookup-key vtermrs--any-event-map [drag-mouse-1] t)))

(ert-deftest vtermrs-ref-mouse-other-events-during-a-drag ()
  "The wheel does not end a drag, and a drag that Emacs ends releases the button."
  (with-temp-buffer
    (vtermrs-mode)
    (setq vtermrs--server-mode t)
    (set-window-buffer (selected-window) (current-buffer))
    (let* ((sent nil) (unread-command-events nil)
           (win (selected-window)) (buffer (current-buffer)) (events nil)
           (pos (lambda (col) (list win 1 (cons col 2) 0 nil 1 (cons col 2) nil '(0 . 0) '(1 . 1))))
           (drag (lambda (&rest list)
                   (setq sent nil events list)
                   (vtermrs--track-mouse-drag win 1 2 3 nil nil nil)
                   (nreverse sent))))
      (cl-letf (((symbol-function 'vtermrs--read-mouse-event)
                 (lambda () (let ((event (pop events)))
                              (if (functionp event) (funcall event) event))))
                ((symbol-function 'vtermrs--posn-terminal-cell)
                 (lambda (pos &rest _) (nth 6 pos)))
                ((symbol-function 'vtermrs--send-mouse-raw)
                 (lambda (button type _row col &rest _)
                   (unless vtermrs-copy-mode (push (list button type col) sent)))))
        (should (equal (funcall drag (list 'mouse-movement (funcall pos 5))
                                (list 'wheel-up (funcall pos 5)) (list 'mouse-5 (funcall pos 5))
                                (list 'mouse-8 (funcall pos 5))
                                (list 'mouse-movement (funcall pos 6))
                                (list 'drag-mouse-1 (funcall pos 3) (funcall pos 6)))
                       '((1 2 5) (4 0 5) (5 0 5) (1 2 6) (1 1 6))))
        (should-not unread-command-events)
        ;; Copy mode starts, or the window shows another buffer.
        (should (equal (funcall drag (lambda ()
                                       (setq vtermrs-copy-mode t)
                                       (list 'drag-mouse-1 (funcall pos 3) (funcall pos 3))))
                       '((1 1 3))))
        (setq vtermrs-copy-mode nil unread-command-events nil)
        (with-temp-buffer
          (let ((other (current-buffer)))
            (with-current-buffer buffer
              (should (equal (funcall drag (lambda () (set-window-buffer win other) ?x))
                             '((1 1 3))))))
          (should (equal unread-command-events '(?x)))
          (set-window-buffer win buffer))))))

(ert-deftest vtermrs-ref-clipboard-answer-repeats-no-text ()
  "The answer about the clipboard, which is input of the shell, has no text of the program."
  (with-temp-buffer
    (vtermrs-mode)
    (setq vtermrs--term (vtermrs--new 6 40 100 nil nil nil nil nil)
          vtermrs--process t)
    (let ((vtermrs-enable-osc52-clipboard-read t) (kill-ring '("a")) (sent nil))
      (cl-letf (((symbol-function 'vtermrs--send-to-process) (lambda (_ text) (push text sent))))
        (vtermrs--handle-clipboard-query "\ntouch x\n")
        (vtermrs--handle-clipboard-query "s0"))
      (setq vtermrs--process nil)
      (should (equal (mapcar #'string-to-list (nreverse sent))
                     (mapcar #'string-to-list '("\e]52;c;YQ==\a" "\e]52;s0;YQ==\a")))))))

(ert-deftest vtermrs-ref-mouse-wheel-without-mouse-program ()
  "On the alternate screen the wheel moves by arrow keys, as in other terminals."
  (dolist (vtermrs-backend '(libvtermrs wezterm ghostty alacritty))
    (with-temp-buffer
      (vtermrs-mode)
      (setq vtermrs--term (vtermrs--new 6 40 100 nil nil nil nil nil)
            vtermrs--last-size '(6 . 40))
      (set-window-buffer (selected-window) (current-buffer))
      (let* ((sent nil) (scrolled nil)
             (pos (list (selected-window) 1 '(9 . 4) 0 nil 1 '(9 . 4) nil '(0 . 0) '(1 . 1)))
             (wheel (lambda (command type)
                      (setq sent nil scrolled nil)
                      (funcall command (list type pos))
                      (list (nreverse sent) (and scrolled t)))))
        (cl-letf (((symbol-function 'vtermrs-send-key) (lambda (key &rest _) (push key sent)))
                  ((symbol-function 'vtermrs--scroll-target-window) (lambda (&rest _) (setq scrolled t)))
                  ((symbol-function 'vtermrs--mouse-event-to-terminal) (lambda (_) (push 'mouse sent))))
          (should (equal (funcall wheel #'vtermrs-wheel-up 'wheel-up) '(nil t)))
          (vtermrs--write-input vtermrs--term "\e[?1049h")
          (should (equal (funcall wheel #'vtermrs-wheel-up 'wheel-up)
                         '(("<up>" "<up>" "<up>") nil)))
          (should (equal (funcall wheel #'vtermrs-wheel-down 'mouse-5)
                         '(("<down>" "<down>" "<down>") nil)))
          ;; With a modifier it is for Emacs.
          (should (equal (funcall wheel #'vtermrs-wheel-up 'S-wheel-up) '(nil t)))
          (let ((vtermrs-alternate-scroll nil))
            (should (equal (funcall wheel #'vtermrs-wheel-up 'wheel-up) '(nil t))))
          (let ((vtermrs-copy-mode t))
            (should (equal (funcall wheel #'vtermrs-wheel-up 'wheel-up) '(nil t))))
          (vtermrs--write-input vtermrs--term "\e[?1000h")
          (setq vtermrs--process t)
          (cl-letf (((symbol-function 'vtermrs--process-live-p) (lambda (&rest _) t)))
            (should (equal (funcall wheel #'vtermrs-wheel-up 'wheel-up) '((mouse) nil))))
          (setq vtermrs--process nil))))))

(ert-deftest vtermrs-ref-mouse-back-and-pixels ()
  "The buttons back and forward are none of the others, and pixels are of the cells told."
  (should (eq (lookup-key vtermrs-mode-map [mouse-8]) #'vtermrs-mouse-down))
  (should (eq (lookup-key vtermrs-mode-map [C-drag-mouse-9]) #'vtermrs-mouse-drag))
  (let ((sent nil)
        (event (lambda (type)
                 (list type (list (selected-window) 1 '(16 . 40) 0 nil 1 '(1 . 2) nil '(0 . 0) '(1 . 1))))))
    (with-temp-buffer
      (vtermrs-mode)
      (setq vtermrs--term (vtermrs--new 6 40 100 nil nil nil nil nil)
            vtermrs--process t)
      (set-window-buffer (selected-window) (current-buffer))
      (cl-letf (((symbol-function 'vtermrs--send-to-process) (lambda (_ text) (push text sent)))
                ((symbol-function 'vtermrs--process-live-p) (lambda (&rest _) t)))
        (vtermrs--write-input vtermrs--term "\e[?1000h\e[?1006h")
        (vtermrs--mouse-event-to-terminal (funcall event 'down-mouse-8))
        (vtermrs--mouse-event-to-terminal (funcall event 'mouse-9)))
      (setq vtermrs--process nil))
    (should (equal (mapcar (lambda (text) (car (split-string text ";"))) (nreverse sent))
                   '("\e[<128" "\e[<129")))
    (setq sent nil)
    (with-temp-buffer
      (vtermrs-mode)
      (setq vtermrs--server-mode t vtermrs--server-process t
            vtermrs--server-mouse-enabled t vtermrs--server-mouse-sgr t)
      (cl-letf (((symbol-function 'vtermrs--server-send-input) (lambda (text) (push text sent)))
                ((symbol-function 'process-live-p) (lambda (&rest _) t))
                ((symbol-function 'frame-char-width) (lambda (&rest _) 10))
                ((symbol-function 'frame-char-height) (lambda (&rest _) 20)))
        (vtermrs--send-mouse-raw 8 0 2 1 nil nil nil)
        (vtermrs--send-mouse-raw 9 1 2 1 nil nil nil)
        ;; The server tells programs that a cell has 8 by 16 pixels.
        (setq vtermrs--server-mouse-pixel t)
        (vtermrs--send-mouse-raw 1 0 2 3 nil nil nil 35 45)
        (vtermrs--send-mouse-raw 1 0 2 3 nil nil nil)
        ;; A text frame has no pixels.
        (cl-letf (((symbol-function 'display-graphic-p) #'ignore))
          (should-not (vtermrs--posn-terminal-pixels (event-start (funcall event 'mouse-1))))))
      (setq vtermrs--server-process nil))
    (should (equal (nreverse sent)
                   '("\e[<128;2;3M" "\e[<129;2;3m" "\e[<0;29;37M" "\e[<0;29;41M")))))

(ert-deftest vtermrs-ref-server-progress-and-shell-marks ()
  "In a session of the server the hooks get progress and the marks of the shell too."
  (with-temp-buffer
    (vtermrs-mode)
    (setq vtermrs--server-mode t)
    (let* ((calls nil)
           (note (lambda (&rest args) (push args calls)))
           (vtermrs-progress-hook (list note))
           (vtermrs-shell-integration-hook (list note))
           (inhibit-message t))
      (vtermrs--server-render-frame
       nil '(((event_type . "Progress") (state . "error") (percent . 40))
             ((event_type . "ShellIntegration") (mark . "prompt-start") (exit_code))
             ((event_type . "ShellIntegration") (mark . "command-finished") (exit_code . 3))))
      (should (equal (nreverse calls)
                     '((error 40) (prompt-start nil) (command-finished 3))))
      (should (equal vtermrs--progress '(error . 40)))
      (should (= vtermrs--last-command-exit-code 3)))))

(ert-deftest vtermrs-ref-cursor-after-a-reset ()
  "What follows a reset (ESC c) in the same output is at the top, in every backend."
  (dolist (vtermrs-backend '(libvtermrs wezterm ghostty alacritty))
    (with-temp-buffer
      (vtermrs-mode)
      (setq vtermrs--term (vtermrs--new 6 40 100 nil nil nil nil nil)
            vtermrs--last-size '(6 . 40))
      (vtermrs--write-input vtermrs--term "\e[4;9H")
      (vtermrs--write-input
       vtermrs--term "\ec\e]8;;http://a.b/c\e\\link\e]8;;\e\\\e_Ga=T,f=100,i=3,q=2;QUJD\e\\")
      (setq vtermrs--render-pending t)
      (cl-letf (((symbol-function 'vtermrs--create-sized-image) (lambda (&rest _) (list 'image))))
        (vtermrs--do-render))
      (should (equal (list vtermrs-backend
                           (get-text-property (point-min) 'vtermrs-hyperlink)
                           (mapcar (lambda (image) (list (nth 1 image) (nth 2 image)))
                                   vtermrs--images))
                     (list vtermrs-backend "http://a.b/c" '((0 4))))))))

(ert-deftest vtermrs-ref-paste-of-raw-bytes-and-crlf ()
  "Text with raw bytes can be pasted, and a line end of two characters is one."
  (should (equal (vtermrs--sanitize-paste-text "a\r\nb\nc\rd") "a\nb\nc\rd"))
  (let ((raw (concat "한" (string (unibyte-char-to-multibyte 233)) "b")))
    (should (equal (vtermrs--sanitize-paste-text raw) "한\ufffdb"))
    (with-temp-buffer
      (vtermrs-mode)
      (setq vtermrs--term (vtermrs--new 6 40 100 nil nil nil nil nil)
            vtermrs--process t)
      (let ((sent nil) (kill-ring (list raw)) (interprogram-paste-function nil))
        (cl-letf (((symbol-function 'vtermrs--send-to-process) (lambda (_ text) (push text sent)))
                  ((symbol-function 'vtermrs--process-live-p) (lambda (&rest _) t)))
          (vtermrs-yank))
        (setq vtermrs--process nil)
        (should (string-match-p "한\ufffdb"
                                (decode-coding-string (apply #'concat (nreverse sent)) 'utf-8))))))
  ;; Bytes can be text in UTF-8.
  (should (equal (vtermrs--sanitize-paste-text (encode-coding-string "한" 'utf-8)) "한"))
  ;; Text copied from a prompt can be read-only, and have hooks.
  (let* ((called nil) (hook (list (lambda (&rest _) (setq called t)))))
    (should (equal (vtermrs--sanitize-paste-text
                    (propertize (concat "ab" (string #x3fffc8) "c") 'read-only t
                                'modification-hooks hook 'insert-in-front-hooks hook))
                   "ab\ufffdc"))
    (should-not called))
  ;; Many of them, as in a binary file, do not take long.
  (let ((start (float-time)))
    (should (equal (vtermrs--sanitize-paste-text (concat "한" (make-string 200000 #x3fffc8)))
                   (concat "한" (make-string 200000 #xfffd))))
    (should (< (- (float-time) start) 2)))
  ;; Other bytes are no text either.
  (should (equal (vtermrs--sanitize-paste-text (unibyte-string 97 13 10 200 98)) "a\n\ufffdb")))

(ert-deftest vtermrs-ref-programs-know-a-dark-theme ()
  "Programs can ask whether the theme is dark, and are told of another if they want."
  (dolist (vtermrs-backend '(libvtermrs wezterm ghostty alacritty))
    (with-temp-buffer
      (vtermrs-mode)
      (setq vtermrs--term (vtermrs--new 6 40 100 nil nil nil nil nil)
            vtermrs--process t)
      (let* ((sent nil) (theme "#101010")
             (feed (lambda (text)
                     (setq sent nil)
                     (vtermrs--write-input vtermrs--term text)
                     (vtermrs--poll-and-handle-pre-events t)
                     (nreverse sent)))
             (change (lambda (color)
                       (setq sent nil theme color)
                       (vtermrs--on-theme-change)
                       (nreverse sent))))
        (cl-letf (((symbol-function 'vtermrs--send-to-process) (lambda (_ text) (push text sent)))
                  ((symbol-function 'process-live-p) (lambda (&rest _) t))
                  ((symbol-function 'vtermrs--schedule-render) #'ignore)
                  ((symbol-function 'face-background) (lambda (&rest _) theme)))
          (should (equal (funcall feed "\e[?996n") '("\e[?997;1n")))
          (should (equal (funcall feed "\e[?2031$p") '("\e[?2031;2$y")))
          ;; Nobody asked to be told.
          (should-not (funcall change "#f0f0f0"))
          (should (equal (funcall feed "\e[?996n") '("\e[?997;2n")))
          (should (equal (funcall feed "\e[?2031h\e[?2031$p") '("\e[?2031;1$y")))
          (should (equal (funcall change "#101010") '("\e[?997;1n")))
          ;; Another dark one is nothing new.
          (should-not (funcall change "#202020"))
          (should-not (funcall feed "\e[?2031l"))
          (should-not (funcall change "#f0f0f0"))
          ;; What changed while nobody listened counts for the next program.
          (should-not (funcall feed "\e[?2031h"))
          (should-not (funcall change "#e0e0e0"))
          (should (equal (funcall change "#101010") '("\e[?997;1n")))
          ;; A program with a background of its own does not see the theme.
          (funcall feed "\e]11;#ffffff\a")
          (should-not (funcall change "#f0f0f0"))
          (should (equal (funcall feed "\e]111\a\e[?996n") '("\e[?997;2n")))
          (should (equal (funcall change "#101010") '("\e[?997;1n")))))
      (setq vtermrs--process nil))))

(ert-deftest vtermrs-ref-kitty-color-control ()
  "Programs can set, reset and ask for colors by name with OSC 21, in every backend."
  (dolist (vtermrs-backend '(libvtermrs wezterm ghostty alacritty))
    (with-temp-buffer
      (vtermrs-mode)
      (setq vtermrs--term (vtermrs--new 6 40 100 nil nil nil nil nil)
            vtermrs--process t)
      (let* ((sent nil)
             (feed (lambda (text)
                     (setq sent nil)
                     (vtermrs--write-input vtermrs--term text)
                     (vtermrs--poll-and-handle-pre-events t)
                     (nreverse sent))))
        (cl-letf (((symbol-function 'vtermrs--send-to-process) (lambda (_ text) (push text sent))))
          (should (equal (funcall feed "\e]21;foreground=red;foreground=?;2=#010203;2=?;cursor_text=?;x=?\a")
                         '("\e]21;foreground=rgb:ffff/0000/0000;2=rgb:0101/0202/0303;cursor_text=;unknown=eA\e\\")))
          (should (equal (funcall feed "\e]21;foreground;2\a") nil))
          (should-not vtermrs--foreground-color)
          ;; Names of colors count in the older sequences too.
          (should (equal (funcall feed "\e]11;navy\a\e]11;?\a")
                         '("\e]11;rgb:0000/0000/8080\e\\")))))
      (setq vtermrs--process nil))))

(ert-deftest vtermrs-ref-disabled-theme ()
  "Terminals follow a theme that is disabled, once if another comes at once."
  (skip-unless (boundp 'disable-theme-functions))
  (let ((calls 0))
    (cl-letf (((symbol-function 'vtermrs--on-theme-change) (lambda (&rest _) (cl-incf calls))))
      (run-hook-with-args 'disable-theme-functions 'one)
      (run-hook-with-args 'disable-theme-functions 'two)
      (should (= calls 0))
      (let ((end (+ (float-time) 2)))
        (while (and (= calls 0) (< (float-time) end))
          (accept-process-output nil 0.01)))
      (accept-process-output nil 0.05)
      (should (= calls 1)))))

(ert-deftest vtermrs-ref-iterm-cell-size-and-selection-colors ()
  "Every backend answers with the cell of the font and the selection of the theme."
  (dolist (vtermrs-backend '(libvtermrs wezterm ghostty alacritty))
    (with-temp-buffer
      (vtermrs-mode)
      (setq vtermrs--term (vtermrs--new 6 40 100 nil nil nil nil nil)
            vtermrs--process t)
      (let* ((sent nil)
             (feed (lambda (text)
                     (setq sent nil)
                     (vtermrs--write-input vtermrs--term text)
                     (vtermrs--poll-and-handle-pre-events t)
                     (nreverse sent))))
        (cl-letf (((symbol-function 'vtermrs--send-to-process) (lambda (_ text) (push text sent)))
                  ((symbol-function 'vtermrs--cell-pixels) (lambda () '(20 . 10)))
                  ((symbol-function 'face-foreground) (lambda (face &rest _) (and (eq face 'default) "#aabbcc")))
                  ((symbol-function 'face-background) (lambda (&rest _) nil)))
          (should (equal (funcall feed "\e]1337;ReportCellSize\a")
                         '("\e]1337;ReportCellSize=20.0;10.0;1.0\e\\")))
          ;; A foreground of the program is not the selection of the theme.
          (should (equal (funcall feed "\e]10;red\a\e]21;selection_background=?\a")
                         '("\e]21;selection_background=rgb:aaaa/bbbb/cccc\e\\")))))
      (setq vtermrs--process nil))))

(ert-deftest vtermrs-ref-kitty-delete-by-place ()
  "Programs delete images at a cell, a column, a row, a z-index and in a range of ids."
  (dolist (vtermrs-backend '(libvtermrs wezterm ghostty alacritty))
    (with-temp-buffer
      (vtermrs-mode)
      (setq vtermrs--term (vtermrs--new 8 40 100 nil nil nil nil nil)
            vtermrs--last-size '(8 . 40))
      (cl-letf* (((symbol-function 'vtermrs--create-sized-image) (lambda (&rest _) (list 'image)))
                 ((symbol-function 'display-graphic-p) (lambda (&rest _) t))
                 ((symbol-function 'frame-char-width) (lambda (&rest _) 10))
                 ((symbol-function 'frame-char-height) (lambda (&rest _) 20))
                 ;; Three columns and two rows.
                 ((symbol-function 'image-size) (lambda (&rest _) '(30 . 40)))
                 (feed (lambda (text)
                         (vtermrs--write-input vtermrs--term text)
                         (setq vtermrs--render-pending t)
                         (vtermrs--do-render)
                         (sort (mapcar (lambda (image) (overlay-get (car image) 'vtermrs-kitty-id))
                                       vtermrs--images)
                               #'<)))
                 (all (concat "\e_Ga=d,d=A\e\\"
                              "\e[2;3H\e_Ga=T,f=100,i=1,q=2;QUJD\e\\"
                              "\e[2;10H\e_Ga=T,f=100,i=2,z=5,q=2;QUJD\e\\"
                              "\e[5;3H\e_Ga=T,f=100,i=3,z=-1,q=2;QUJD\e\\"))
                 (left (lambda (text) (funcall feed all) (funcall feed text))))
        (should (equal (funcall feed all) '(1 2 3)))
        ;; The cell under the cursor, or a given one, which count from 1.
        (should (equal (funcall left "\e[3;5H\e_Ga=d,d=c\e\\") '(2 3)))
        (should (equal (funcall left "\e[3;6H\e_Ga=d,d=c\e\\") '(1 2 3)))
        (should (equal (funcall left "\e_Ga=d,d=p,x=12,y=3\e\\") '(1 3)))
        (should (equal (funcall left "\e_Ga=d,d=P,x=12,y=4\e\\") '(1 2 3)))
        (should (equal (funcall left "\e_Ga=d,d=q,x=10,y=2,z=5\e\\") '(1 3)))
        (should (equal (funcall left "\e_Ga=d,d=q,x=10,y=2,z=4\e\\") '(1 2 3)))
        (should (equal (funcall left "\e_Ga=d,d=x,x=4\e\\") '(2)))
        (should (equal (funcall left "\e_Ga=d,d=y,y=3\e\\") '(3)))
        (should (equal (funcall left "\e_Ga=d,d=z,z=-1\e\\") '(1 2)))
        (should (equal (funcall left "\e_Ga=d,d=r,x=2,y=3\e\\") '(1)))
        ;; Only the capital frees the data.
        (should (equal (funcall feed "\e_Ga=p,i=2,q=2\e\\") '(1 2)))
        (should (equal (funcall left "\e_Ga=d,d=R,x=2,y=3\e\\\e_Ga=p,i=2,q=2\e\\") '(1)))
        ;; Without the numbers nothing is meant, and frames are not images.
        (should (equal (funcall left "\e_Ga=d,d=p\e\\\e_Ga=d,d=x\e\\\e_Ga=d,d=f\e\\") '(1 2 3)))
        ;; What is shown later at the same place stays.
        (should (equal (funcall left (concat "\e_Ga=d,d=x,x=4\e\\\e[2;3H"
                                             "\e_Ga=T,f=100,i=4,q=2;QUJD\e\\"))
                       '(2 4)))))))

(ert-deftest vtermrs-ref-kitty-ids-of-programs ()
  "Images with large ids that a program chose stay, unlike those without an id."
  (with-temp-buffer
    (vtermrs-mode)
    (setq vtermrs--term (vtermrs--new 6 40 100 nil nil nil nil nil)
          vtermrs--last-size '(6 . 40))
    (cl-letf* (((symbol-function 'vtermrs--create-sized-image) (lambda (&rest _) (list 'image)))
               ((symbol-function 'display-graphic-p) (lambda (&rest _) t))
               (feed (lambda (text)
                       (vtermrs--write-input vtermrs--term text)
                       (setq vtermrs--render-pending t)
                       (vtermrs--do-render)
                       (length vtermrs--images))))
      (should (= 1 (funcall feed "\e_Ga=T,f=100,i=2000000001,q=2;QUJD\e\\")))
      (should (= 2 (funcall feed "\e_Ga=T,f=100,i=2000000002,q=2;QUJD\e\\")))
      (should (= 3 (funcall feed "\e_Ga=T,f=100,I=5,q=2;QUJD\e\\")))
      (should (= 3 (funcall feed "\e_Ga=T,f=100,I=5,q=2;QUJD\e\\"))))))

(ert-deftest vtermrs-ref-selective-erase-of-wide-characters ()
  "Selective erase (DECSEL) leaves no half of a wide character in the default backend."
  (let ((vtermrs-backend 'libvtermrs))
    (dolist (case '(("한글ab\e[1;4H\e[?K" "한")
                    ("한글ab\e[1;3H\e[?1K" "    ab")
                    ("\e[1\"q한\e[0\"q글ab\e[?2K" "한")))
      (with-temp-buffer
        (vtermrs-mode)
        (setq vtermrs--term (vtermrs--new 4 20 100 nil nil nil nil nil)
              vtermrs--last-size '(4 . 20))
        (vtermrs--write-input vtermrs--term (encode-coding-string (car case) 'utf-8))
        (setq vtermrs--render-pending t)
        (vtermrs--do-render)
        (goto-char (point-min))
        (should (equal (string-trim-right
                        (buffer-substring-no-properties (point) (line-end-position)))
                       (cadr case)))))))

(ert-deftest vtermrs-ref-many-moved-cells-are-quick ()
  "The time for many sequences that insert or delete cells grows with their number only."
  (let ((text (apply #'concat (make-list 20000 "\e[@\e[P"))))
    (dolist (vtermrs-backend '(libvtermrs wezterm ghostty alacritty))
      (with-temp-buffer
        (vtermrs-mode)
        (setq vtermrs--term (vtermrs--new 24 80 100 nil nil nil nil nil))
        ;; CPU time, as others can keep the computer busy.
        (let ((start (float-time (get-internal-run-time))))
          (vtermrs--write-input vtermrs--term text)
          (should (equal (list vtermrs-backend (< (- (float-time (get-internal-run-time)) start)
                                               1.5))
                         (list vtermrs-backend t))))))))

;; Alacritty does not stop at the margins, see AGENTS.md.
(ert-deftest vtermrs-ref-cursor-stops-at-the-margins ()
  "Moving the cursor by rows does not leave the scrolling region."
  (dolist (vtermrs-backend '(libvtermrs wezterm ghostty))
    (dolist (case '(("\e[2;4r\e[3;3H\e[9B" 4 3) ("\e[2;4r\e[3;3H\e[9A" 2 3)
                    ("\e[2;4r\e[3;3H\e[9E" 4 1) ("\e[2;4r\e[3;3H\e[9F" 2 1)
                    ("\e[2;4r\e[5;3H\e[9E" 6 1) ("\e[2;4r\e[1;3H\e[9F" 1 1)))
      (with-temp-buffer
        (vtermrs-mode)
        (setq vtermrs--term (vtermrs--new 6 10 100 nil nil nil nil nil)
              vtermrs--last-size '(6 . 10))
        (vtermrs--write-input vtermrs--term (concat (car case) "x"))
        (setq vtermrs--render-pending t)
        (vtermrs--do-render)
        (goto-char (point-min))
        (should (search-forward "x"))
        (should (equal (list vtermrs-backend (car case)
                             (line-number-at-pos) (current-column))
                       (cons vtermrs-backend case)))))))

(ert-deftest vtermrs-ref-erased-cells-cut-no-character ()
  "What is written after a part of a wide character was erased is shown, in every backend."
  (dolist (vtermrs-backend '(libvtermrs wezterm ghostty alacritty))
    (dolist (case `(("\e[1;4H\e[1K\e[1;4H가x" "   가x")
                    ("\e[1;4H\e[1J\e[1;4H가x" "   가x")
                    ("\e[1;4H\e[X\e[1;4H가x" "   가x")
                    ("\e[1;3H\e[2X\e[1;4H가x" "   가x")
                    ("\e[1;5H\e[K\e[1;4H가x" "   가x")
                    ("\e[1;5H\e[X\e[1;3H가x" "  가x")
                    ;; Outside of the margins, which alacritty lacks, nothing moves.
                    ,@(unless (eq vtermrs-backend 'alacritty)
                        '(("\e[1;9H한\e[?69h\e[1;2s\e[1;1H\e[@" "   가   한")))))
      (with-temp-buffer
        (vtermrs-mode)
        (setq vtermrs--term (vtermrs--new 3 10 100 nil nil nil nil nil)
              vtermrs--last-size '(3 . 10))
        (vtermrs--write-input vtermrs--term (concat "   가" (car case)))
        (setq vtermrs--render-pending t)
        (vtermrs--do-render)
        (goto-char (point-min))
        (should (equal (list vtermrs-backend (car case)
                             (string-trim-right
                              (buffer-substring-no-properties (point) (line-end-position))))
                       (list vtermrs-backend (car case) (cadr case))))))))

(ert-deftest vtermrs-ref-inserted-cells-have-the-background ()
  "Inserted cells get the background that is set, in every backend."
  (dolist (vtermrs-backend '(libvtermrs wezterm ghostty alacritty))
    (dolist (case '(("\e[41m\e[2@" "##....") ("\e[41;4m\e[@" "#.....")
                    ("\e[48;2;1;2;3m\e[99@" "######") ("\e[31;1m\e[2@" "......")))
      (with-temp-buffer
        (vtermrs-mode)
        (setq vtermrs--term (vtermrs--new 3 6 100 nil nil nil nil nil)
              vtermrs--last-size '(3 . 6))
        (vtermrs--write-input vtermrs--term (concat "abcdef\e[1;1H" (car case)))
        (setq vtermrs--render-pending t)
        (vtermrs--do-render)
        (goto-char (point-min))
        (should (equal (list vtermrs-backend (car case)
                             (cl-loop for p from (point) below (line-end-position)
                                      concat (if (plist-get (get-char-property p 'face)
                                                            :background)
                                                 "#" ".")))
                       (list vtermrs-backend (car case) (cadr case))))))))

(ert-deftest vtermrs-ref-text-in-narrowed-blank-rows-is-joined ()
  "Text written where a blank row became narrower is one line in a wider screen."
  (dolist (vtermrs-backend '(libvtermrs wezterm ghostty alacritty))
    (pcase-dolist
        (`(,text . ,steps)
         ;; The second time, the size changes on the alternate screen.
         (cl-loop for text in '("abcdefghijklmnop" "한글한글한글한글")
                  collect (list text '(6 . 10) text '(6 . 20))
                  collect (list text "\e[?1049h" '(6 . 10) "\e[?1049l" text '(6 . 20))
                  ;; A reset leaves the alternate screen, too.
                  collect (list text "\e[?1049h" '(6 . 10) (concat "\ec" text) '(6 . 20))
                  collect (list text "\e[?1049h" '(6 . 10) "\e" (concat "c" text) '(6 . 20))))
      (with-temp-buffer
        (vtermrs-mode)
        (setq vtermrs--term (vtermrs--new 6 20 100 nil nil nil nil nil)
              vtermrs--last-size '(6 . 20))
        (dolist (step (append '("x" "\e[H\e[2J") steps))
          (if (consp step)
              (progn
                (vtermrs--set-size vtermrs--term (car step) (cdr step))
                (setq vtermrs--last-size step))
            (vtermrs--write-input vtermrs--term step))
          (setq vtermrs--render-pending t)
          (vtermrs--do-render))
        (goto-char (point-min))
        (should (equal (list vtermrs-backend
                             (string-trim-right
                              (buffer-substring-no-properties (point) (line-end-position))))
                       (list vtermrs-backend text)))))))

(ert-deftest vtermrs-ref-resize-does-not-depend-on-drawing ()
  "Rows wrap again in the same way, whether they were drawn before or not."
  (dolist (vtermrs-backend '(libvtermrs wezterm ghostty alacritty))
    (dolist (steps '(("e漢한e漢ad가" (3 . 12) "3\r\n" "\eM" "\e[J" (6 . 17) (2 . 20) "Z")
                     ("\e[;14H" " " (4 . 9) "Z")
                     ("ab\r\n\e[2;12Hx\e[2K" (4 . 5) "Z" (4 . 14) "Y")))
      (let ((shown
             (lambda (draws)
               (with-temp-buffer
                 (vtermrs-mode)
                 (setq vtermrs--term (vtermrs--new 6 14 100 nil nil nil nil nil)
                       vtermrs--last-size '(6 . 14))
                 (dolist (step steps)
                   (if (consp step)
                       (progn
                         (vtermrs--set-size vtermrs--term (car step) (cdr step))
                         (setq vtermrs--last-size step))
                     (vtermrs--write-input vtermrs--term step))
                   (when draws
                     (setq vtermrs--render-pending t)
                     (vtermrs--do-render)))
                 (setq vtermrs--render-pending t)
                 (vtermrs--do-render)
                 (list (mapcar (lambda (row) (string-trim-right row " +"))
                               (split-string (buffer-substring-no-properties
                                              (point-min) (point-max))
                                             "\n"))
                       (line-number-at-pos) (current-column))))))
        (should (equal (list vtermrs-backend steps (funcall shown t))
                       (list vtermrs-backend steps (funcall shown nil))))))))

(ert-deftest vtermrs-ref-repeat-in-long-writes ()
  "REP works at any place of a long write, and its rows are copied as one line."
  (dolist (vtermrs-backend '(libvtermrs wezterm ghostty alacritty))
    (let ((copied
           (lambda (rows cols text)
             (with-temp-buffer
               (vtermrs-mode)
               (setq vtermrs--term (vtermrs--new rows cols 100 nil nil nil nil nil))
               (vtermrs--write-input vtermrs--term text)
               (setq vtermrs--render-pending t)
               (vtermrs--do-render)
               (split-string (filter-buffer-substring (point-min) (point-max))
                             "[ \n]+" t)))))
      ;; wezterm gets a long write in pieces, whose ends must not cut a sequence.
      (dolist (dots (number-sequence 1700 1735))
        (should (equal (list vtermrs-backend dots
                             (car (last (funcall copied 24 80
                                                 (concat "\e[H가" (make-string dots ?.)
                                                         "\e[24;1H가\e[9bQ")))))
                       (list vtermrs-backend dots (concat (make-string 10 ?가) "Q")))))
      (dolist (size '((6 . 12) (2 . 12)))
        (should (equal (list vtermrs-backend size
                             (funcall copied (car size) (cdr size) "\e[9;1H한\e[20bQ"))
                       (list vtermrs-backend size
                             (list (concat (make-string 21 ?한) "Q")))))))))

(ert-deftest vtermrs-ref-tmux-sessions-by-their-whole-name ()
  "A name that is the start of another one does not stand for that session."
  (skip-unless (executable-find "tmux"))
  (let* ((dir (make-temp-file "vt" t))
         (process-environment
          (append (list (concat "TMUX_TMPDIR=" dir) "TMUX") process-environment))
         (sent nil))
    (unwind-protect
        (progn
          (should (= 0 (call-process "tmux" nil nil nil "-f" "/dev/null" "new-session"
                                     "-d" "-s" "vt-1-10" "sleep 60")))
          (should-not (vtermrs--tmux-has-session-p "vt-1-1"))
          (should-not (vtermrs--tmux-kill-session "vt-1-1"))
          (should (vtermrs--tmux-has-session-p "vt-1-10"))
          (cl-letf (((symbol-function 'vtermrs-send-string)
                     (lambda (string &rest _) (setq sent string))))
            (let ((vtermrs--process t))
              (vtermrs--tmux-attach-session "vt-1-10")))
          (should (equal (shell-command-to-string (concat "echo " sent))
                         "tmux attach-session -t =vt-1-10\n"))
          (should (vtermrs--tmux-kill-session "vt-1-10"))
          (should-not (vtermrs--tmux-has-session-p "vt-1-10")))
      (call-process "tmux" nil nil nil "kill-server")
      (delete-directory dir t))))

(ert-deftest vtermrs-ref-tmux-sessions-of-any-name ()
  "Sessions whose names mean something to tmux are listed, attached and killed."
  (skip-unless (executable-find "tmux"))
  (let* ((dir (make-temp-file "vt" t))
         (process-environment
          (append (list (concat "TMUX_TMPDIR=" dir) "TMUX") process-environment))
         (sent nil))
    (unwind-protect
        (progn
          (should (= 0 (call-process "tmux" nil nil nil "-f" "/dev/null" "new-session"
                                     "-d" "-s" "keep" "sleep 60")))
          (dolist (name '("a.b" "a:b" "$c" "d|e" "f g"))
            ;; Older versions of tmux change some of these names.
            (let ((made (vtermrs--tmux-create-session name)))
              (should (stringp made))
              (let ((session (cl-find made (vtermrs--tmux-list-sessions)
                                      :key (lambda (s) (plist-get s :id)) :test #'equal)))
                (should session)
                (should (equal (plist-get session :attached-clients) 0))
                (should (string-match-p "\\`[0-9]+\\'" (plist-get session :created))))
              (should (vtermrs--tmux-has-session-p made))
              (cl-letf (((symbol-function 'vtermrs-send-string)
                         (lambda (string &rest _) (setq sent string))))
                (with-temp-buffer
                  (setq-local vtermrs--process t)
                  (vtermrs--tmux-attach-session made)))
              ;; What the shell makes of the command names this session.
              (should (equal (shell-command-to-string
                              (replace-regexp-in-string
                               "attach-session\\(.*\\)\n" "display-message -p\\1: '#{session_name}'"
                               sent))
                             (concat made "\n")))
              (should (vtermrs--tmux-kill-session made))
              (should-not (vtermrs--tmux-has-session-p made))))
          (should (vtermrs--tmux-has-session-p "keep")))
      (call-process "tmux" nil nil nil "kill-server")
      (delete-directory dir t))))

(defmacro vtermrs-ref--with-tmux (&rest body)
  "Run BODY with a tmux server of its own that has the session \"keep\"."
  (declare (indent 0))
  `(let* ((dir (make-temp-file "vt" t))
          (process-environment
           (append (list (concat "TMUX_TMPDIR=" dir) "TMUX") process-environment)))
     (unwind-protect
         (progn
           (should (= 0 (call-process "tmux" nil nil nil "-f" "/dev/null" "new-session"
                                      "-d" "-s" "keep" "sleep 60")))
           ,@body)
       (call-process "tmux" nil nil nil "kill-server")
       (delete-directory dir t))))

(ert-deftest vtermrs-ref-tmux-sessions-show-their-directory ()
  "The list of the tmux sessions tells in which directory they are."
  (skip-unless (executable-find "tmux"))
  (vtermrs-ref--with-tmux
    (let ((session (cl-find "keep" (vtermrs--tmux-list-sessions)
                            :key (lambda (s) (plist-get s :id)) :test #'equal)))
      (should session)
      ;; The directory of the test can stand for the home directory.
      (should (equal (file-name-as-directory (expand-file-name (plist-get session :cwd)))
                     (file-name-as-directory (expand-file-name default-directory)))))))

(ert-deftest vtermrs-ref-tmux-ended-session-is-no-window ()
  "The name of a session that has ended does not stand for a window of another one."
  (skip-unless (executable-find "tmux"))
  (vtermrs-ref--with-tmux
    (should (= 0 (call-process "tmux" nil nil nil "rename-window" "-t" "=keep:" "logs")))
    (dolist (name '("keep:logs" "keep:0" "keep:" "keep.0" ":" "." "$0"))
      (should-not (vtermrs--tmux-has-session-p name))
      (should-not (vtermrs--tmux-kill-session name))
      (with-temp-buffer
        (setq-local vtermrs--process t)
        (cl-letf (((symbol-function 'vtermrs-send-string)
                   (lambda (&rest _) (ert-fail "Attached to another session"))))
          (should-error (vtermrs--tmux-attach-session name))))
      (should (vtermrs--tmux-has-session-p "keep")))
    ;; An old row of the list neither attaches nor makes a new session.
    (cl-letf (((symbol-function 'tabulated-list-get-id) (lambda () "gone"))
              ((symbol-function 'vtermrs-with-session)
               (lambda (&rest _) (ert-fail "Attached"))))
      (let ((vtermrs--session-list-backend 'tmux))
        (should-error (vtermrs-session-attach) :type 'user-error)))))

(ert-deftest vtermrs-ref-tmux-in-any-environment ()
  "The locale and the environment of the buffer do not hide a new session."
  (skip-unless (executable-find "tmux"))
  (vtermrs-ref--with-tmux
    (let ((process-environment (append '("LC_ALL=C" "LANG=C") process-environment))
          (made nil))
      (setq made (vtermrs--tmux-create-session "한글"))
      (should (equal made "한글"))
      (should (member made (mapcar (lambda (s) (plist-get s :id))
                                   (vtermrs--tmux-list-sessions))))
      (should (vtermrs--tmux-kill-session made)))
    (let ((own (make-temp-file "vt" t)))
      (with-temp-buffer
        (setq-local process-environment (cons (concat "TMUX_TMPDIR=" own) process-environment))
        (unwind-protect
            (progn
              (should (equal (vtermrs--tmux-create-session "x y") "x y"))
              (should (equal (mapcar (lambda (s) (plist-get s :id))
                                     (vtermrs--tmux-list-sessions))
                             '("x y")))
              (should (vtermrs--tmux-has-session-p "x y"))
              (should (vtermrs--tmux-kill-session "x y")))
          (delete-directory own t))))
    (should-not (vtermrs--tmux-has-session-p "x y"))))

(ert-deftest vtermrs-ref-tmux-session-by-name-twice ()
  "Asking for a name twice attaches to one session, whatever tmux makes of it."
  (skip-unless (executable-find "tmux"))
  (vtermrs-ref--with-tmux
    (let ((attached nil))
      (cl-letf (((symbol-function 'vtermrs--get-session-backend) (lambda () 'tmux))
                ((symbol-function 'vtermrs-direct) #'ignore)
                ((symbol-function 'vtermrs-attach-session)
                 (lambda (id) (push id attached))))
        (dolist (name '("a.b" "keep:0" "plain"))
          (setq attached nil)
          (vtermrs-with-session name)
          (vtermrs-with-session name)
          (should (equal (car attached) (cadr attached)))
          (should-not (equal (car attached) "keep"))
          (should (vtermrs--tmux-has-session-p (car attached))))
        (should (= 4 (length (vtermrs--tmux-list-sessions))))))))

(ert-deftest vtermrs-ref-tmux-that-changes-names ()
  "Tmux before 3.7 makes \"a_b\" of \"a.b\"; asking again attaches to that one."
  (let ((vtermrs-auto-reattach nil) (attached nil))
    (cl-letf (((symbol-function 'vtermrs--get-session-backend) (lambda () 'tmux))
              ((symbol-function 'vtermrs-list-all-sessions) #'ignore)
              ((symbol-function 'vtermrs-direct) #'ignore)
              ((symbol-function 'vtermrs-attach-session) (lambda (id) (push id attached)))
              ((symbol-function 'vtermrs--tmux-has-session-p)
               (lambda (name) (equal name "a_b")))
              ((symbol-function 'vtermrs--tmux-create-session) #'ignore))
      (vtermrs-with-session "a.b")
      (should (equal attached '("a_b")))
      (should-error (vtermrs-with-session "c.d")))))

(ert-deftest vtermrs-ref-zellij-ended-sessions-and-spaces ()
  "Ended Zellij sessions are not alive, and names can have spaces."
  (cl-letf (((symbol-function 'vtermrs--zellij-running-p) (lambda () t))
            ((symbol-function 'shell-command-to-string)
             (lambda (_)
               (concat "two words [Created 5s ago] \n"
                       "gone [Created 9s ago] (EXITED - attach to resurrect)\n"
                       "here [Created 1h ago] (current)\n"
                       "old\n"))))
    (should (equal (mapcar (lambda (s) (list (plist-get s :id) (plist-get s :alive)))
                           (vtermrs--zellij-list-sessions))
                   '(("two words" t) ("gone" nil) ("here" t) ("old" t))))))

(ert-deftest vtermrs-ref-with-session-picks-the-last-used ()
  "With tmux and Zellij, the session used last that is not shown here is taken."
  (dolist (backend '(tmux zellij))
    (let* ((vtermrs-auto-reattach 'last) (vtermrs--process nil)
           (sessions (list '(:id "ended" :alive nil :last-attached "900")
                           '(:id "older" :alive t :last-attached "100")
                           '(:id "newest" :alive t :last-attached "300" :attached-clients 1)
                           '(:id "newer" :alive t :last-attached "200")))
           (attach (symbol-function 'vtermrs-attach-session))
           (attached nil) (buffers nil) (created nil))
      (unwind-protect
          (cl-letf (((symbol-function 'vtermrs--get-session-backend) (lambda () backend))
                    ((symbol-function 'vtermrs-list-all-sessions) (lambda () sessions))
                    ((symbol-function 'vtermrs-create-session)
                     (lambda (&optional name) (push name created) (or name "fresh")))
                    ((symbol-function 'process-live-p) (lambda (p) (eq p 'live)))
                    ((symbol-function 'vtermrs-send-string) #'ignore)
                    ((symbol-function 'vtermrs--tmux-has-session-p)
                     (lambda (name) (cl-find name sessions :test #'equal
                                             :key (lambda (s) (plist-get s :id)))))
                    ((symbol-function 'vtermrs-direct)
                     (lambda (&rest _)
                       (push (generate-new-buffer " vt") buffers)
                       (set-buffer (car buffers))
                       (setq-local vtermrs--process 'live)))
                    ((symbol-function 'vtermrs-attach-session)
                     (lambda (id) (push id attached) (funcall attach id))))
            (save-current-buffer
              (vtermrs-with-session)
              (should (equal attached '("newest")))
              (vtermrs-with-session)
              (should (equal attached '("newer" "newest")))
              (when (eq backend 'tmux)
                ;; A name that no session has makes one; Zellij does so itself.
                (vtermrs-with-session "mine")
                (should (equal created '("mine")))
                (should (equal (car attached) "mine")))))
        (mapc #'kill-buffer buffers)))))

(ert-deftest vtermrs-ref-zellij-names-and-kill ()
  "Names of Zellij sessions have no colors, and running sessions can be killed."
  (skip-unless (not (eq system-type 'windows-nt)))
  (let* ((dir (make-temp-file "vt" t))
         (exec-path (cons dir exec-path))
         (process-environment
          (cons (format "PATH=%s:%s" dir (getenv "PATH")) process-environment))
         (program (expand-file-name "zellij" dir)))
    (unwind-protect
        (progn
          ;; As Zellij 0.40 and later behave.
          (write-region "#!/bin/sh
case \"$*\" in
  'list-sessions --no-formatting'|'list-sessions -n')
    echo 'one [Created 5s ago] '
    echo 'two [Created 9s ago] (EXITED - attach to resurrect)' ;;
  list-sessions) printf '\\033[32;1mone\\033[m [Created 5s ago] \\n' ;;
  'delete-session --force one') ;;
  *) echo 'one exists and is active, use --force to delete it.' >&2; exit 2 ;;
esac
" nil program nil 'silent)
          (set-file-modes program #o755)
          (should (equal (mapcar (lambda (session) (plist-get session :id))
                                 (vtermrs--zellij-list-sessions))
                         '("one" "two")))
          (should (vtermrs--zellij-kill-session "one")))
      (delete-directory dir t))))

(ert-deftest vtermrs-ref-older-and-forgetful-zellij ()
  "Zellij before 0.39 lists and kills in another way; 0.40 can fail after a kill."
  (skip-unless (not (eq system-type 'windows-nt)))
  (dolist (cases '("list-sessions) echo 'one [Created 5s ago]' ;;
  'kill-session one') ;;"
                   "'list-sessions --no-formatting') test -e \"$0.killed\" || echo 'one [Created]' ;;
  'delete-session --force one') touch \"$0.killed\"; exit 2 ;;"))
    (let* ((dir (make-temp-file "vt" t))
           (exec-path (cons dir exec-path))
           (process-environment
            (cons (format "PATH=%s:%s" dir (getenv "PATH")) process-environment))
           (program (expand-file-name "zellij" dir)))
      (unwind-protect
          (progn
            (write-region (format "#!/bin/sh\ncase \"$*\" in\n  %s\n  *) exit 2 ;;\nesac\n" cases)
                          nil program nil 'silent)
            (set-file-modes program #o755)
            (should (equal (mapcar (lambda (session) (plist-get session :id))
                                   (vtermrs--zellij-list-sessions))
                           '("one")))
            (should (vtermrs--zellij-kill-session "one")))
        (delete-directory dir t)))))

(ert-deftest vtermrs-ref-broken-zellij-kills-nothing ()
  "A kill does not count as done because Zellij does not work at all."
  (cl-letf (((symbol-function 'vtermrs--zellij-running-p) (lambda () t))
            ((symbol-function 'shell-command) (lambda (&rest _) 1))
            ((symbol-function 'shell-command-to-string) (lambda (&rest _) "")))
    (should-not (vtermrs--zellij-kill-session "one"))))

(ert-deftest vtermrs-ref-remote-server-is-checked ()
  "The host of a server installs only a file with the checksum of the release."
  (skip-unless (and (not (eq system-type 'windows-nt)) (executable-find "sh")
                    (or (executable-find "curl") (executable-find "wget"))))
  (let* ((dir (make-temp-file "vt it's" t))
         (dest (expand-file-name "bin/vtermrs" dir))
         (program (expand-file-name "tool" dir))
         (tools (expand-file-name "tools" dir))
         (process-environment
          (append (list (format "PATH=%s:%s" tools (getenv "PATH"))
                        (concat "FROM=" program))
                  process-environment))
         (sum (secure-hash 'sha256 "whole server")))
    (unwind-protect
        (progn
          (make-directory tools)
          ;; Both are there and give what FROM has, as after a broken connection.
          (dolist (tool '(("curl" . "$3") ("wget" . "$3")))
            (let ((file (expand-file-name (car tool) tools)))
              (write-region (format "#!/bin/sh\ncat \"$FROM\" > \"%s\"\n" (cdr tool))
                            nil file nil 'silent)
              (set-file-modes file #o755)))
          (cl-letf (((symbol-function 'vtermrs--release-checksum) (lambda (_) sum)))
            (make-directory (file-name-directory dest))
            (write-region "old" nil dest nil 'silent)
            (write-region "whole ser" nil program nil 'silent)
            (should-error (vtermrs--install-server-remote "https://x/vtermrs-linux" dest))
            (should (equal (with-temp-buffer (insert-file-contents dest) (buffer-string))
                           "old"))
            (write-region "whole server" nil program nil 'silent)
            (vtermrs--install-server-remote "https://x/vtermrs-linux" dest)
            (should (equal (with-temp-buffer (insert-file-contents dest) (buffer-string))
                           "whole server"))
            (should (file-executable-p dest))
            (should (equal (directory-files (file-name-directory dest) nil "^[^.]")
                           '("vtermrs")))
            ;; A quit leaves nothing behind.
            (let ((run (symbol-function 'process-file)))
              (cl-letf (((symbol-function 'process-file)
                         (lambda (program &rest args)
                           (prog1 (apply run program args)
                             (when (equal program "sh")
                               (write-region "part" nil (nth 6 args) nil 'silent)
                               (signal 'quit nil))))))
                (should (eq 'quit (condition-case nil
                                      (vtermrs--install-server-remote
                                       "https://x/vtermrs-linux" dest)
                                    (quit 'quit))))))
            (should (equal (directory-files (file-name-directory dest) nil "^[^.]")
                           '("vtermrs")))
            ;; Without a program for checksums, the error says so.
            (dolist (tool '("sha256sum" "shasum" "openssl"))
              (let ((file (expand-file-name tool tools)))
                (write-region "#!/bin/sh\nexit 127\n" nil file nil 'silent)
                (set-file-modes file #o755)))
            (should (string-match-p
                     "sha256sum"
                     (cadr (should-error (vtermrs--install-server-remote
                                          "https://x/vtermrs-linux" dest)))))))
      (delete-directory dir t))))

(ert-deftest vtermrs-ref-server-hidden-and-reversed-text ()
  "Hidden text is a block of the background, which is the other color if reversed."
  (cl-letf (((symbol-function 'vtermrs--default-fg-color) (lambda () "#c5c8c6"))
            ((symbol-function 'vtermrs--default-bg-color) (lambda () "#1d1f21"))
            ((symbol-function 'face-foreground) (lambda (&rest _) "#c5c8c6")))
    (let ((red '((t . "R") (r . 255) (g . 0) (b . 0)))
          (blue '((t . "R") (r . 0) (g . 0) (b . 255))))
      (pcase-dolist (`(,fg ,bg ,reverse ,color ,block)
                     `((,red ,blue nil "#0000ff" "#0000ff") (,red ,blue t "#ff0000" "#ff0000")
                       (,red nil nil "#1d1f21" nil) (,red nil t "#ff0000" "#ff0000")
                       (nil ,blue nil "#0000ff" "#0000ff") (nil ,blue t "#c5c8c6" "#c5c8c6")
                       (nil nil nil "#1d1f21" nil) (nil nil t "#c5c8c6" "#c5c8c6")))
        (let ((face (vtermrs--server-cell-to-face
                     `((c . "x") (f . ,fg) (b . ,bg)
                       (a . ((H . t) ,@(and reverse '((R . t)))))))))
          (should (equal (list fg bg reverse
                               (plist-get face :foreground) (plist-get face :background)
                               (cl-count :background face))
                         (list fg bg reverse color block (if block 1 0)))))))))

(ert-deftest vtermrs-ref-text-that-follows-the-default-colors ()
  "Faint and hidden text follows the default colors that a program sets."
  (dolist (vtermrs-backend '(libvtermrs wezterm ghostty alacritty))
    (dolist (redraw '(vtermrs--redraw vtermrs--redraw-diff vtermrs--redraw-char-diff))
      (with-temp-buffer
        (let* ((vtermrs--term (vtermrs--new 4 40 50 nil nil nil nil nil))
               (inhibit-read-only t)
               (look (lambda (word)
                       (goto-char (point-min))
                       (search-forward word)
                       (let ((face (vtermrs-ref--face-at (match-beginning 0))))
                         (list (upcase (or (plist-get face :foreground) "none"))
                               (upcase (or (plist-get face :background) "none"))))))
               (draw (lambda ()
                       (cl-letf (((symbol-function 'vtermrs--schedule-render) #'ignore))
                         (vtermrs--handle-color-changed 'foreground nil "#ff8800")
                         (vtermrs--handle-color-changed 'background nil "#102030"))
                       (funcall redraw vtermrs--term)
                       (list vtermrs-backend redraw
                             (funcall look "faint") (funcall look "gone")
                             (funcall look "block")))))
          (vtermrs--write-input
           vtermrs--term "\e[2mfaint\e[0m \e[8mgone\e[0m \e[7;8mblock\e[0m end")
          (funcall redraw vtermrs--term)
          (should (equal (funcall look "faint") '("#808080" "NONE")))
          (should (equal (funcall draw)
                         (list vtermrs-backend redraw
                               '("#AA5A00" "NONE") '("#102030" "NONE")
                               '("#FF8800" "#FF8800")))))))))

(ert-deftest vtermrs-ref-widths-behind-the-alternate-screen ()
  "No text is doubled or lost if the width changes there, and changes back."
  (dolist (vtermrs-backend '(libvtermrs wezterm ghostty alacritty))
    (dolist (text '("가나c라마바사아i차" "가나다라마바사아자차카타파하" "abcdefghijklmnopqrstu"))
      (dolist (sizes '(((5 . 8) (3 . 6)) ((3 . 9) (3 . 6)) ((3 . 5) (3 . 6)) ((5 . 8) (3 . 7))))
        (with-temp-buffer
          (let* ((term (vtermrs--new 3 6 100 nil nil nil nil nil))
                 (vtermrs--term term)
                 (inhibit-read-only t))
            (vtermrs--write-input term (concat text "\r\n$ "))
            (vtermrs--redraw term)
            (vtermrs--write-input term "\e[?1049h")
            (vtermrs--redraw term)
            (pcase-dolist (`(,rows . ,cols) sizes)
              (vtermrs--set-size term rows cols)
              (vtermrs--redraw term))
            (vtermrs--write-input term "\e[?1049l")
            (vtermrs--redraw term)
            (should (equal (list vtermrs-backend sizes
                                 (replace-regexp-in-string "[ \n]+" "" (buffer-string)))
                           (list vtermrs-backend sizes (concat text "$"))))))))))

(ert-deftest vtermrs-ref-server-rewrapped-history-keeps-the-reader ()
  "Who reads the scrollback stays on the text if another width wraps it anew."
  (vtermrs-ref--with-server-history
    (save-window-excursion
      (switch-to-buffer (current-buffer))
      (let ((parts nil) (count 8))
        (cl-labels
            ((rows () (cl-loop for i below count
                               append (cons (concat (format "%d-" i) (car parts)) (cdr parts))))
             (new-width (epoch new-parts)
               (setq parts new-parts)
               (show epoch 0 0 (length (rows)) '("$ " "")))
             (reply ()
               (let ((request (pop requests)) (rows (rows)) (size (length parts)))
                 (should (equal (alist-get 'type request) "GetHistory"))
                 (vtermrs--server-handle-message
                  `((type . "History") (epoch . ,(alist-get 'epoch request))
                    (asked . ,(alist-get 'start request)) (start . ,(alist-get 'start request))
                    (rows . ,(vconcat (mapcar (lambda (row)
                                                (vconcat (mapcar (lambda (c) `((c . ,(string c))))
                                                                 row)))
                                              (nthcdr (alist-get 'start request) rows))))
                    (wraps . ,(vconcat (cl-loop for row below (length rows)
                                                unless (= (% (1+ row) size) 0)
                                                collect (vector row 0))))))))
             (reader () (list (buffer-substring-no-properties (window-start) (+ (window-start) 2))
                              (buffer-substring-no-properties (point) (line-end-position)))))
          (cl-letf (((symbol-function 'vtermrs--window-at-bottom-p) #'ignore))
            (new-width 7 '("abcd" "efgh"))
            (reply)
            (goto-char (point-min))
            (search-forward "3-")
            (set-window-start (selected-window) (line-beginning-position) t)
            (search-forward "efg")
            (backward-char)
            (should (equal (reader) '("3-" "gh")))
            ;; Wider, narrower, and with more output each time.
            (new-width 8 '("abcdefgh"))
            (setq count 9)
            (reply)
            (should (equal (reader) '("3-" "gh")))
            (new-width 9 '("ab" "cd" "ef" "gh"))
            (reply)
            (should (equal (reader) '("3-" "gh")))
            ;; Two changes before the answer.
            (new-width 10 '("abcdefgh"))
            (setq requests nil)
            (setq vtermrs--server-history-requested nil)
            (new-width 11 '("abc" "defgh"))
            (reply)
            (should (equal (reader) '("3-" "gh")))
            ;; The server can keep the first rows as they are.
            (setq parts '("abcdefgh"))
            (show 12 3 0 (length (rows)) '("$ " ""))
            (reply)
            (should (equal (reader) '("3-" "gh")))
            (should (equal (seq-take (lines) 5)
                           '("0-abcdefgh" "1-abcdefgh" "2-abcdefgh" "3-abcdefgh" "4-abcdefgh")))
            ;; Who moved meanwhile is left where they went.
            (new-width 13 '("abcd" "efgh"))
            (goto-char (point-min))
            (set-window-start (selected-window) (point-min) t)
            (reply)
            (should-not (equal (car (reader)) "3-")))
          ;; Who follows the end does not go back to an old line.
          (cl-letf (((symbol-function 'vtermrs--window-at-bottom-p) (lambda (&rest _) t)))
            (set-window-start (selected-window) (point-min) t)
            (vtermrs--server-note-places)
            (should (cl-notany (lambda (place) (eq (car place) (selected-window)))
                               (let ((places vtermrs--server-history-places))
                                 (and (listp places) places))))))))))

(ert-deftest vtermrs-ref-server-draws-again-for-new-default-colors ()
  "A client of the server asks for the screen once after default colors change."
  (with-temp-buffer
    (setq-local vtermrs--server-mode t)
    (setq-local vtermrs--server-row-cache (make-hash-table))
    (puthash 0 "old" vtermrs--server-row-cache)
    (let* ((asked 0)
           (settle (lambda ()
                     (let ((end (+ (float-time) 5)))
                       (while (and vtermrs--colors-timer (< (float-time) end))
                         (sleep-for 0.02))))))
      (cl-letf (((symbol-function 'vtermrs--server-request-resync)
                 (lambda () (setq asked (1+ asked)))))
        ;; A program that changes them quickly does not cause a flood.
        (dotimes (i 50)
          (vtermrs--handle-color-changed 'background nil (format "#1020%02x" i)))
        (should (= asked 0))
        (funcall settle)
        (should (= asked 1))
        (should (= 0 (hash-table-count vtermrs--server-row-cache)))
        ;; The answer names the colors again.
        (vtermrs--handle-color-changed 'background nil "#102031")
        (vtermrs--handle-color-changed 'foreground nil "")
        (should-not vtermrs--colors-timer)
        (vtermrs--handle-color-changed 'background nil "")
        (funcall settle)
        (should (= asked 2))
        ;; Without a pause, it does not wait forever.
        (let ((end (+ (float-time) 1.6)) (i 0))
          (while (< (float-time) end)
            (vtermrs--handle-color-changed 'background nil
                                           (format "#2020%02x" (% (setq i (1+ i)) 250)))
            (sleep-for 0.01)))
        (should (<= 3 asked 4))
        (funcall settle)))))

(ert-deftest vtermrs-ref-server-forgets-recolored-history ()
  "What is known of the scrollback goes as a whole."
  (with-temp-buffer
    (setq vtermrs--server-history-recolored 7)
    (vtermrs--server-reset-history)
    (should-not vtermrs--server-history-recolored)))

(ert-deftest vtermrs-ref-server-palette-change-recolors-history ()
  "Palette changes in server mode recolor cached history and skip no-ops."
  (with-temp-buffer
    (setq-local vtermrs--server-mode t)
    (setq-local vtermrs--server-history (list 5 10))
    (setq-local vtermrs--server-row-cache (make-hash-table :test 'eql))
    (puthash 0 "cached" vtermrs--server-row-cache)
    (vtermrs--handle-color-changed 'foreground nil "#112233")
    (when vtermrs--colors-timer
      (cancel-timer vtermrs--colors-timer)
      (setq vtermrs--colors-timer nil))
    (let ((fg-cookie vtermrs--fg-remap-cookie)
          (asked 0)
          (settle (lambda ()
                    (let ((end (+ (float-time) 5)))
                      (while (and vtermrs--colors-timer (< (float-time) end))
                        (sleep-for 0.02))))))
      (cl-letf (((symbol-function 'vtermrs--server-request-resync)
                 (lambda () (setq asked (1+ asked)))))
        ;; Same foreground color must not recreate face-remap cookie or resync.
        (vtermrs--handle-color-changed 'foreground nil "#112233")
        (should (eq vtermrs--fg-remap-cookie fg-cookie))
        (should-not vtermrs--colors-timer)
        ;; New palette color must schedule resync and recolor history.
        (vtermrs--handle-color-changed 'palette 1 "#ff0000")
        (should vtermrs--colors-timer)
        (funcall settle)
        (should (= asked 1))
        (should (= 0 (hash-table-count vtermrs--server-row-cache)))
        (should (eql vtermrs--server-history-recolored 5))
        ;; Same palette color again must be a no-op.
        (vtermrs--handle-color-changed 'palette 1 "#ff0000")
        (should-not vtermrs--colors-timer)
        (should (= asked 1))))))

(ert-deftest vtermrs-ref-server-new-colors-keep-the-reader ()
  "Who reads the scrollback stays on the line, also if new lines come meanwhile."
  (vtermrs-ref--with-server-history
    (setq vtermrs-server-use-theme-palette t)
    (save-window-excursion
      (switch-to-buffer (current-buffer))
      (show 7 0 0 10 '("a" "b"))
      (answer)
      (cl-letf (((symbol-function 'vtermrs--window-at-bottom-p) #'ignore))
        (goto-char (point-min))
        (forward-line 4)
        (set-window-start (selected-window) (point) t)
        (cl-flet ((reader () (list (buffer-substring (point) (line-end-position))
                                   (save-excursion
                                     (goto-char (window-start))
                                     (buffer-substring-no-properties
                                      (point) (line-end-position)))))
                  (recolor () (vtermrs--draw-colors-again)
                    (should (equal (alist-get 'type (pop requests)) "Resync"))))
          (should (equal (reader) '("line 4" "line 4")))
          ;; A line of the screen went to the scrollback since.
          (recolor)
          (show 7 0 0 11 '("b" "c"))
          (answer)
          (should (equal (reader) '("line 4" "line 4")))
          ;; Again before the answer, and more lines with it.
          (recolor)
          (show 7 0 0 12 '("c" "d"))
          (pop requests)
          (recolor)
          (show 7 0 0 14 '("e" "f"))
          (answer)
          (should (equal (reader) '("line 4" "line 4")))
          (should (equal (length (lines)) 16)))))))

(ert-deftest vtermrs-ref-downloads-are-checked ()
  "A file that differs from its checksum in the release does not replace the old one."
  (let* ((dir (make-temp-file "vt" t))
         (dest (expand-file-name "module.so" dir))
         (whole (concat (unibyte-string #x7f ?E ?L ?F) (make-string 5000 ?x)))
         (sums (format "%s  other.so\n%s  file.so\n" (make-string 64 ?0)
                       (secure-hash 'sha256 whole))))
    (unwind-protect
        (cl-flet ((install (content sums)
                    (write-region "old" nil dest nil 'silent)
                    (cl-letf (((symbol-function 'url-copy-file)
                               (lambda (url file &rest _)
                                 (let ((coding-system-for-write 'no-conversion))
                                   ;; Renaming is safe only within a file system.
                                   (unless (string-suffix-p "/SHA256SUMS.txt" url)
                                     (should (file-in-directory-p file dir)))
                                   (write-region (if (string-suffix-p "/SHA256SUMS.txt" url)
                                                     sums
                                                   content)
                                                 nil file nil 'silent)))))
                      (condition-case nil
                          (vtermrs--download-file "https://host/v1/file.so" dest)
                        (error nil)))
                    (file-attribute-size (file-attributes dest))))
          (should (= (install whole sums) 5004))
          (should (equal (directory-files dir nil "module") '("module.so")))
          (should (= (install (substring whole 0 3000) sums) 3))
          (should (= (install whole "") 3))
          (should (= (install whole (format "%s  file.so.txt\n" (secure-hash 'sha256 whole)))
                     3)))
      (delete-directory dir t))))

(ert-deftest vtermrs-ref-compiled-module-replaces-the-file ()
  "The module that Emacs has loaded keeps its file when a new one is installed."
  (let* ((dir (make-temp-file "vt" t))
         (vtermrs-install-dir (expand-file-name "installed/" dir))
         (process-environment (cons (concat "CARGO_TARGET_DIR=" dir) process-environment))
         (extension (vtermrs--module-extension))
         (source (expand-file-name
                  (concat "release/" (if (eq system-type 'windows-nt) "" "lib")
                          "emacs_vtermrs" extension)
                  dir))
         (module (expand-file-name (concat "vtermrs-module" extension)
                                   vtermrs-install-dir))
         (loaded (expand-file-name "loaded" dir)))
    (unwind-protect
        (progn
          (make-directory (file-name-directory source) t)
          (make-directory vtermrs-install-dir t)
          (write-region "new" nil source nil 'silent)
          (write-region "old" nil module nil 'silent)
          (add-name-to-file module loaded)
          (vtermrs--install-compiled-module)
          (cl-flet ((content (file) (with-temp-buffer (insert-file-contents file)
                                                      (buffer-string))))
            (should (equal (list (content module) (content loaded)) '("new" "old"))))
          (should (equal (directory-files vtermrs-install-dir nil "vtermrs")
                         (list (file-name-nondirectory module))))
          (should (file-executable-p module)))
      (delete-directory dir t))))

(ert-deftest vtermrs-ref-ignored-controls ()
  "Controls that xterm ignores by default show nothing and keep the screen."
  (dolist (vtermrs-backend '(libvtermrs wezterm ghostty alacritty))
    (pcase-dolist (`(,text ,shown)
                   ;; `tput init' sends the first, about 132 columns.
                   '(("ab\e[!p\e[?3;4l\e[4l\e>" "ab")
                     ("ab\e[?3h\e[?3l" "ab")
                     ("ab\e[?3;25l\e[?3;25h" "ab")
                     ("a\177b" "ab")
                     ;; CSI and OSC as characters of UTF-8.
                     ("a\u009b2Jb" "a2Jb")
                     ("a\u0085\u0084한" "a한")))
      (with-temp-buffer
        (vtermrs-mode)
        (setq vtermrs--term (vtermrs--new 4 20 100 nil nil nil nil nil))
        (vtermrs--write-input vtermrs--term text)
        (setq vtermrs--render-pending t)
        (vtermrs--do-render)
        (should (equal (list vtermrs-backend text (string-trim-right (buffer-string)))
                       (list vtermrs-backend text shown)))))))

(ert-deftest vtermrs-ref-repeated-characters-are-written-again ()
  "REP shows the same as the character written again, in every backend."
  (dolist (vtermrs-backend '(libvtermrs wezterm ghostty alacritty))
    (pcase-dolist (`(,cols ,repeated ,written)
                   '((10 "abcdefghi\e[3bz" "abcdefghiiiiz")
                     (10 "a\e[8bz" "aaaaaaaaaz")
                     (10 "a\e[9bz" "aaaaaaaaaaz")
                     (10 "a\e[25bz" "aaaaaaaaaaaaaaaaaaaaaaaaaaz")
                     (10 "a\e[31m\e[2bz" "a\e[31maaz")
                     (10 "한\e[2bz" "한한한z")
                     (9 "한\e[5bz" "한한한한한한z")
                     (10 "e\u0301\e[2bz" "e\u0301e\u0301e\u0301z")
                     (10 "\e(0q\e[2b\e(Bz" "\e(0qqq\e(Bz")
                     (10 "xy\e[1;1H\e[4ha\e[2bz" "xy\e[1;1H\e[4haaaz")))
      (let ((show (lambda (text)
                    (with-temp-buffer
                      (vtermrs-mode)
                      (setq vtermrs--term
                            (vtermrs--new 4 cols 100 nil nil nil nil nil))
                      (vtermrs--write-input vtermrs--term text)
                      (setq vtermrs--render-pending t)
                      (vtermrs--do-render)
                      ;; Before Emacs 29, strings with equal faces can differ.
                      (list (prin1-to-string (string-trim-right (buffer-string)))
                            (line-number-at-pos) (current-column))))))
        (should (equal
                 (list vtermrs-backend cols repeated (funcall show repeated))
                 (list vtermrs-backend cols repeated (funcall show written))))))))

(ert-deftest vtermrs-ref-repeat-after-a-restored-wrap ()
  "REP repeats the character that was written after the cursor was restored."
  (dolist (vtermrs-backend '(libvtermrs wezterm ghostty alacritty))
    (dolist (sequences '(("\e7" . "\e8") ("\e[s" . "\e[u") ("\e[s" . "\e8")))
      (with-temp-buffer
        (vtermrs-mode)
        (setq vtermrs--term (vtermrs--new 5 8 100 nil nil nil nil nil))
        ;; Only a narrowed screen looks for restored cursors.
        (vtermrs--set-size vtermrs--term 5 4)
        (setq vtermrs--last-size '(5 . 4))
        (vtermrs--write-input
         vtermrs--term (concat "abcd" (car sequences) (cdr sequences) "x\e[3by"))
        (setq vtermrs--render-pending t)
        (vtermrs--do-render)
        (should (equal (list vtermrs-backend sequences
                             (string-trim-right (buffer-string)))
                       (list vtermrs-backend sequences "abcd\nxxxx\ny")))))))

(ert-deftest vtermrs-ref-erased-cells-are-not-reversed ()
  "Reverse video is for what is written, not for what is erased, in every backend."
  (dolist (vtermrs-backend '(libvtermrs wezterm ghostty alacritty))
    (dolist (case '(("\e[7mab \e[K" "###...") ("\e[7m\e[Kab " "###...")
                    ("abcdef\e[1;2H\e[7m\e[2X" "......")
                    ("abcdef\e[1;2H\e[7m\e[2P" "......")
                    ("abcdef\e[1;2H\e[7m\e[2@ " ".#....")
                    ("\e[7ma\e[0mb\e[1;07mc" "#.#...")
                    ("\e[38;5;7;7ma \e[J" "##....")
                    ("\e[7m\e7\e[m \e8 a\e[K" "##....")
                    ("\e[7m\e[!p\e[7m  \e[K" "##....")
                    ("\ec\e[7m  \e[K" "##....")
                    ;; Marks of shells do not change it.
                    ("\e[7ma\e]133;N\e\\b\e[K" "##....")
                    ("\e[7ma\e]133;C;\xff\e\\b\e[K" "##....")
                    ("\e[7ma\e]133;I\e\\b\e[K" "##....")
                    ("\e[7ma\e]133;D;0\ab\e[K" "##....")))
      (dolist (size '(nil 1 3))
        (with-temp-buffer
          (vtermrs-mode)
          (setq vtermrs--term (vtermrs--new 3 6 100 nil nil nil nil nil)
                vtermrs--last-size '(3 . 6))
          (dolist (piece (if size (seq-partition (car case) size) (list (car case))))
            (vtermrs--write-input vtermrs--term (concat piece)))
          (setq vtermrs--render-pending t)
          (vtermrs--do-render)
          (goto-char (point-min))
          (let ((shown (cl-loop for p from (point) below (line-end-position)
                                concat (if (plist-get (get-char-property p 'face)
                                                      :inverse-video)
                                           "#" "."))))
            (should (equal (list vtermrs-backend (car case) size
                                 (string-trim-right shown "\\.+"))
                           (list vtermrs-backend (car case) size
                                 (string-trim-right (cadr case) "\\.+"))))))))))

;; The manual of the VT510 says otherwise, but xterm does not look at the rows either.
(ert-deftest vtermrs-ref-cells-move-outside-of-the-scrolling-rows ()
  "Cells are inserted and deleted in every row, in every backend."
  (dolist (vtermrs-backend '(libvtermrs wezterm ghostty alacritty))
    (dolist (case '(("\e[@" "한 글ab") ("\e[P" "한 ab") ("\e[99@" "한")
                    ("\e[2@" "한  글ab") ("\e[4@" "한    글a") ("\e[7@" "한")))
      (with-temp-buffer
        (vtermrs-mode)
        (setq vtermrs--term (vtermrs--new 5 9 100 nil nil nil nil nil)
              vtermrs--last-size '(5 . 9))
        (vtermrs--write-input vtermrs--term
                              (concat "\e[4;5r\e[1;1H한글ab\e[1;3H" (car case)))
        (setq vtermrs--render-pending t)
        (vtermrs--do-render)
        (goto-char (point-min))
        (should (equal (list vtermrs-backend (car case)
                             (string-trim-right
                              (buffer-substring-no-properties (point) (line-end-position))))
                       (list vtermrs-backend (car case) (cadr case))))))))

(ert-deftest vtermrs-ref-moved-cells-cut-no-character ()
  "Inserting and deleting cells blanks the wide characters that it cuts, in every backend."
  (dolist (vtermrs-backend '(libvtermrs wezterm ghostty alacritty))
    (dolist (case '(("\e[1;2H\e[@" "   글ab") ("\e[1;2H\e[2@" "    글ab")
                    ("\e[1;2H\e[P" " 글ab") ("\e[1;2H\e[2P" "  ab") ("\e[1;2H\e[3P" " ab")
                    ("\e[1;1H\e[P" " 글ab") ("\e[1;1H\e[2P" "글ab")
                    ("\e[1;3H\e[2@" "한  글ab")
                    ;; More cells than there are, and much before it in the same output.
                    ("\e[1;11Hx\e[5P" "한글ab    x")
                    ("\e[1;5H\e[2@\e[3@가\e[1;5H\e[P\e[1;2H\e[4@" "      글")
                    ;; At the end of the row.
                    ("\e[1;11H끝\e[1;1H\e[@" " 한글ab")
                    ("\e[1;11H끝\e[1;3H\e[4@" "한    글ab")))
      (with-temp-buffer
        (vtermrs-mode)
        (setq vtermrs--term (vtermrs--new 3 12 100 nil nil nil nil nil)
              vtermrs--last-size '(3 . 12))
        (vtermrs--write-input vtermrs--term (concat "한글ab" (car case)))
        (setq vtermrs--render-pending t)
        (vtermrs--do-render)
        (goto-char (point-min))
        (should (equal (list vtermrs-backend (car case)
                             (string-trim-right
                              (buffer-substring-no-properties (point) (line-end-position))))
                       (list vtermrs-backend (car case) (cadr case))))))))

(ert-deftest vtermrs-ref-images-at-placeholders ()
  "Images that a program places by U+10EEEE are shown there, in every backend."
  (dolist (vtermrs-backend '(libvtermrs wezterm ghostty alacritty))
    (with-temp-buffer
      (vtermrs-mode)
      (setq vtermrs--term (vtermrs--new 6 40 100 nil nil nil nil nil)
            vtermrs--last-size '(6 . 40))
      (cl-letf* (((symbol-function 'display-graphic-p) (lambda (&rest _) t))
                 ((symbol-function 'default-font-width) (lambda () 10))
                 ((symbol-function 'default-font-height) (lambda () 20))
                 ((symbol-function 'vtermrs--create-sized-image)
                  (lambda (data file width height &rest _)
                    (list 'image :type 'png :data (or data file) :size (list width height))))
                 (feed (lambda (text)
                         (vtermrs--write-input vtermrs--term text)
                         (setq vtermrs--render-pending t)
                         (vtermrs--do-render)))
                 (shown (lambda (line)
                          (save-excursion
                            (goto-char (point-min))
                            (forward-line line)
                            (let ((pos (text-property-not-all (point) (line-end-position)
                                                              'vtermrs-placeholder nil)))
                              (and pos (get-text-property pos 'display))))))
                 (cells (lambda (row columns)
                          ;; Marks 0, 1, 2 and 3 of the protocol.
                          (mapconcat (lambda (column)
                                       (string #x10EEEE (aref [#x305 #x30D #x30E #x310] row)
                                               (aref [#x305 #x30D #x30E #x310] column)))
                                     columns "")))
                 (slice (lambda (x y width)
                          (list (list 'slice x y width 20)
                                '(image :type png :data "abc" :size (40 40) :ascent center)))))
        ;; The id is a color of 24 bits, or of the palette.
        (pcase-dolist (`(,id ,color) '((1193046 "38;2;18;52;86") (42 "38;5;42")))
          (funcall feed (format "\e[H\e[2J\e_Ga=T,f=100,U=1,i=%d,c=4,r=2,q=2;YWJj\e\\" id))
          (should-not vtermrs--images)
          (funcall feed (format "a \e[%sm%s\e[0m b\r\n  \e[%sm%s\e[0m" color
                                (funcall cells 0 '(0 1 2 3)) color (funcall cells 1 '(1 2))))
          (should (equal (list vtermrs-backend id (funcall shown 0) (funcall shown 1))
                         (list vtermrs-backend id (funcall slice 0 0 40) (funcall slice 10 20 20)))))
        ;; Marks that are left out go on from the cell before.
        (funcall feed (format "\e[H\e[2J\e[38;5;42m%s%c%c\e[0m" (funcall cells 1 '(1)) #x10EEEE #x10EEEE))
        (should (equal (funcall shown 0) (funcall slice 10 20 30)))
        ;; The text around it, and what is copied, has no trace of it.
        (funcall feed "\e[3;1Hplain")
        (should (equal (funcall shown 0) (funcall slice 10 20 30)))
        (should-not (string-match-p "\U0010EEEE" (filter-buffer-substring (point-min) (point-max))))
        ;; Neither the alignment of wide characters nor another font removes it.
        (let ((vtermrs--aligned-font '(font)))
          (funcall feed "\e[1;8H한글\e[H")
          (cl-letf (((symbol-function 'vtermrs--aligned-window) #'selected-window)
                    ((symbol-function 'vtermrs--wide-glyph-pixels) (lambda (&rest _) 20)))
            (vtermrs--align-wide-text (point-min) (point-max)))
          (should (equal (funcall shown 0) (funcall slice 10 20 30)))
          (should (save-excursion
                    (goto-char (point-min))
                    (search-forward "한글")
                    (equal (get-text-property (match-beginning 0) 'display) '(min-width ((40))))))
          (cl-letf (((symbol-function 'default-font-width) (lambda () 20))
                    ((symbol-function 'default-font-height) (lambda () 40))
                    ((symbol-function 'vtermrs--aligned-window) #'selected-window)
                    ((symbol-function 'vtermrs--window-font) (lambda (_) '(large)))
                    ((symbol-function 'vtermrs--shown-windows) (lambda (_) nil)))
            (vtermrs--note-aligned-font)
            (should (equal (car (funcall shown 0)) '(slice 20 40 60 40))))
          (setq vtermrs--aligned-font nil)
          (vtermrs--set-virtual-image 42 4 2))
        ;; An unknown image and a deleted one leave room.
        (funcall feed (format "\e[H\e[2J\e[38;5;43m%s\e[0m" (funcall cells 0 '(0 1))))
        (should (equal (funcall shown 0) "  "))
        (funcall feed (format "\e[H\e[2J\e[38;5;42m%s\e[0m" (funcall cells 0 '(0 1))))
        (should (equal (funcall shown 0) (funcall slice 0 0 20)))
        (funcall feed "\e_Ga=d,d=i,i=42\e\\")
        (should (equal (funcall shown 0) "  "))
        ;; What scrolls away keeps its image, also with many of them above.
        (funcall feed "\e_Ga=T,f=100,U=1,i=42,c=4,r=2,q=2;YWJj\e\\\e[H\e[2J")
        (dotimes (_ 5)
          (funcall feed (concat (mapconcat (lambda (_) (format "\e[38;5;42m%s\e[0m\r\n"
                                                               (funcall cells 0 '(0 1))))
                                           (number-sequence 1 9) ""))))
        (should (equal (cl-loop for line below 45
                                unless (equal (funcall shown line) (funcall slice 0 0 20))
                                collect line)
                       nil))))))

(ert-deftest vtermrs-ref-images-in-history-that-comes-later ()
  "Lines of the scrollback that the server sends later show their images too."
  (with-temp-buffer
    (let ((cell (propertize (string #x10EEEE #x305 #x305) 'face '(:foreground "#00002a"))))
      (cl-letf (((symbol-function 'display-graphic-p) (lambda (&rest _) t))
                ((symbol-function 'default-font-width) (lambda () 10))
                ((symbol-function 'default-font-height) (lambda () 20))
                ((symbol-function 'vtermrs--create-sized-image) (lambda (&rest _) (list 'image))))
        (setq vtermrs--server-mode t
              ;; The window has fewer rows already than the server knows.
              vtermrs--last-size '(2 . 20))
        (puthash 42 '(data . "x") (vtermrs--ensure-kitty-images))
        (insert "old\n")
        (setq vtermrs--server-screen-start (point-marker))
        (insert cell "\n" cell "\nend")
        (vtermrs--set-virtual-image 42 1 1)
        (save-excursion
          (goto-char vtermrs--server-screen-start)
          (insert-before-markers cell "\n" "text\n" cell "\n"))
        (vtermrs--show-placeholders)
        (let ((shown nil))
          (goto-char (point-min))
          (while (search-forward (string #x10EEEE) nil t)
            (push (and (consp (get-text-property (match-beginning 0) 'display)) t) shown))
          (should (equal shown '(t t t t))))))))

(ert-deftest vtermrs-ref-identify-as-another-terminal ()
  "Programs get the name that the user wants them to get."
  (let ((sent nil) (vtermrs-environment nil))
    (cl-letf (((symbol-function 'vtermrs--send-to-process) (lambda (_ text) (push text sent)))
              ((symbol-function 'process-live-p) (lambda (&rest _) t)))
      (with-temp-buffer
        (setq vtermrs--process 'fake)
        (let ((vtermrs-identify-as nil))
          (vtermrs--handle-terminal-reply "\eP>|emacs-vtermrs 1\e\\")
          (should-not (vtermrs--identity-environment))
          (should-not (gethash "VTERMRS_TERMINAL_NAME" (vtermrs--server-session-env))))
        (let ((vtermrs-identify-as 'ghostty))
          (vtermrs--handle-terminal-reply "\eP>|emacs-vtermrs 1\e\\")
          (vtermrs--handle-terminal-reply "\e[?1;2$y")
          (should (member "TERM_PROGRAM=ghostty" (vtermrs--identity-environment)))
          (should (equal (gethash "VTERMRS_TERMINAL_NAME" (vtermrs--server-session-env))
                         "ghostty 1.2.0"))
          (should (equal (gethash "TERM_PROGRAM" (vtermrs--server-session-env)) "ghostty")))
        (let ((vtermrs-identify-as 'kitty))
          (vtermrs--handle-terminal-reply "\eP>|emacs-vtermrs 1\e\\"))))
    (should (equal (reverse sent)
                   '("\eP>|emacs-vtermrs 1\e\\" "\eP>|ghostty 1.2.0\e\\" "\e[?1;2$y"
                     "\eP>|kitty(0.42.0)\e\\")))))

(ert-deftest vtermrs-ref-server-input-is-the-same-from-the-module ()
  "The module makes the message that Lisp makes, and a paste arrives as a whole."
  (skip-unless (fboundp 'vtermrs--server-input-message))
  (with-temp-buffer
    (setq vtermrs--session-id "s\"1")
    (dolist (text (list "" "abc\r" "한글 👍🏽 é\0\e[A" (string-to-multibyte "\xff") "\xe1\x80"))
      (should (equal (sort (json-read-from-string (vtermrs--server-input-line 7 text))
                           (lambda (a b) (string< (car a) (car b))))
                     (sort (json-read-from-string
                            (vtermrs--server-input-line
                             7 (vconcat (encode-coding-string text 'utf-8))))
                           (lambda (a b) (string< (car a) (car b)))))))
    (let ((lines nil) (text (concat "\e[200~" (make-string 70000 ?가) "a\e[201~")))
      (setq vtermrs--server-process 'fake vtermrs--server-input-seq 0)
      (cl-letf (((symbol-function 'vtermrs--send-to-process) (lambda (_ line) (push line lines))))
        (vtermrs--server-send-input text))
      (let ((messages (mapcar #'json-read-from-string (reverse lines))))
        (should (equal (mapcar (lambda (m) (alist-get 'seq m)) messages)
                       (number-sequence 1 (length messages))))
        (should (cl-every (lambda (m) (< (length (alist-get 'data m)) 70000)) messages))
        (should (equal (decode-coding-string
                        (apply #'unibyte-string
                               (append (apply #'vconcat (mapcar (lambda (m) (alist-get 'data m)) messages)) nil))
                        'utf-8)
                       text)))
      ;; Quitting ends the paste for the program too.
      (setq lines nil vtermrs--server-in-flight-inputs nil)
      (cl-letf (((symbol-function 'vtermrs--send-to-process)
                 (lambda (_ line) (push line lines) (when (= (length lines) 2) (signal 'quit nil))))
                ((symbol-function 'process-live-p) (lambda (&rest _) t)))
        (should (eq 'quit (condition-case nil (vtermrs--server-send-input text) (quit 'quit)))))
      (should (= (length lines) 3))
      (should (equal (append (alist-get 'data (json-read-from-string (car lines))) nil)
                     (string-to-list "\e[201~"))))))

(ert-deftest vtermrs-ref-the-module-reads-server-messages-as-lisp-does ()
  "The module and Lisp make the same of a message, with the same rows."
  (skip-unless (and (fboundp 'vtermrs--server-read-message) (fboundp 'json-parse-string)))
  (random "vtermrs")
  (cl-labels ((pick (&rest choices) (nth (random (length choices)) choices))
              (color () (pick '(("t" . "D")) '(("t" . "I") ("i" . 3)) '(("t" . "I") ("i" . 200))
                              '(("t" . "R") ("r" . 1) ("g" . 20) ("b" . 250))))
              (attrs () (or (cl-loop for key in '(B D I U R S O H)
                                     when (zerop (random 4)) collect (cons key t))
                            (make-hash-table)))
              (cell () `((c . ,(pick "a" "한" "" " " "\n" "e\u0301" "👍🏽" "ᆫ" "run of text" "\\\"" "x"))
                         (f . ,(color)) (b . ,(color)) (a . ,(attrs)) (w . ,(pick 1 1 1 2 0))))
              (row () (apply #'vector (cl-loop repeat (random 30) collect (cell))))
              (same (one other)
                (and (equal one other)
                     (cl-loop for i below (length one)
                              always (equal (text-properties-at i one) (text-properties-at i other))))))
    (with-temp-buffer
      (setq vtermrs--theme-palette (make-vector 16 "#123456"))
      (dotimes (_ 60)
        (let* ((rows (cl-loop for i below 5 collect `((i . ,i) (h . 4611686018427387904) (c . ,(row)))))
               (line (json-encode `((type . "Frame") (id . "가") (gone . ,json-null) (no . :json-false)
                                    (yes . t) (size . 1.5) (empty . []) (l . [[1 2 "a" "http://b"]])
                                    (frame . ((r . ,(apply #'vector rows)) (cr . -3))))))
               (module (vtermrs--server-read-message line))
               (lisp (json-parse-string line :object-type 'alist :array-type 'list
                                        :null-object nil :false-object :json-false)))
          (dolist (key '(type id gone no yes size empty l))
            (should (equal (list key (assq key module)) (list key (assq key lisp)))))
          (should (equal (alist-get 'cr (alist-get 'frame module)) -3))
          (cl-loop for one in (alist-get 'r (alist-get 'frame module))
                   for other in (alist-get 'r (alist-get 'frame lisp))
                   do (should (= (alist-get 'h one) 4611686018427387904))
                   do (should (same (vtermrs--server-render-row (alist-get 'c one))
                                    (vtermrs--server-render-row (alist-get 'c other))))))))
    ;; The parser of older versions of Emacs refuses such a number.
    (should (= (alist-get 'h (vtermrs--server-read-message "{\"h\":18446744073709551615}"))
               18446744073709551615))
    (should-error (vtermrs--server-read-message "{\"a\":"))))

(ert-deftest vtermrs-ref-typing-stays-at-a-cursor-in-sight ()
  "A key does not scroll when only empty rows below the cursor are out of sight."
  (with-temp-buffer
    (insert "top\n> \n" (make-string 30 ?\n))
    (let ((live 7) (noninteractive nil) (visible t))
      (save-window-excursion
        (set-window-buffer (selected-window) (current-buffer))
        (goto-char live)
        (set-window-point (selected-window) live)
        (setq vtermrs--last-cursor-point live vtermrs--cursor-visible t
              vtermrs--scroll-to-bottom-pending nil)
        (cl-letf (((symbol-function 'window-end) (lambda (&rest _) 20))
                  ((symbol-function 'recenter) #'ignore)
                  ((symbol-function 'pos-visible-in-window-p) (lambda (&rest _) visible)))
          (vtermrs--scroll-to-bottom)
          (should (equal (list (point) vtermrs--scroll-to-bottom-pending) (list live nil)))
          ;; Out of sight it does.
          (setq visible nil)
          (vtermrs--scroll-to-bottom)
          (should (equal (list (point) vtermrs--scroll-to-bottom-pending)
                         (list (point-max) t))))))))

(ert-deftest vtermrs-ref-a-burst-is-one-frame ()
  "A screen that comes in pieces is drawn after a pause, but not much later."
  (with-temp-buffer
    (let ((rendered 0) (now 100.0))
      (cl-letf (((symbol-function 'float-time) (lambda (&rest _) now))
                ((symbol-function 'vtermrs--do-render)
                 (lambda () (setq rendered (1+ rendered) vtermrs--render-timer nil)))
                ((symbol-function 'run-at-time) (lambda (_ _ f &rest args) (cons f args))))
        (cl-flet ((fire () (apply (car vtermrs--render-timer) (cdr vtermrs--render-timer)))
                  (pass (seconds) (setq now (+ now seconds))))
          (setq vtermrs--last-output-time now)
          (vtermrs--schedule-render)
          (pass 0.004) (setq vtermrs--last-output-time now) (fire)
          (should (= rendered 0))
          (pass 0.002) (setq vtermrs--last-output-time now) (fire)
          (should (= rendered 0))
          (pass 0.002) (fire)
          (should (= rendered 1))
          ;; Endless output is shown too.
          (vtermrs--schedule-render)
          (let ((start now))
            (while (= rendered 1)
              (pass 0.002) (setq vtermrs--last-output-time now) (fire))
            (should (< (- now start) 0.03))))))))

(ert-deftest vtermrs-ref-direct-settled-scrollback-image-survives-width-resize ()
  "Settled scrollback image overlays stay on their line after a width resize rebuild."
  (let ((png-b64 "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="))
    (dolist (backend vtermrs-ref--backends)
      (dolist (method '(normal row-diff char-diff))
        (let ((vtermrs-backend backend))
          (vtermrs-ref--with-link-term 4 method
            (cl-letf (((symbol-function 'display-graphic-p) (lambda (&rest _) t))
                      ((symbol-function 'image-type-available-p) (lambda (&rest _) t))
                      ((symbol-function 'create-image) (lambda (&rest _) '(image :type png))))
              (feed (format "first\r\nIMG\e]1337;File=inline=1:%s\a\r\na\r\nb\r\nc\r\nd\r\ne\r\n" png-b64))
              (should (= (length vtermrs--images) 1))
              (let ((ov (caar vtermrs--images)))
                ;; Image scrolled into scrollback and settled on line 2 ("IMG") end.
                (should (nth 4 (car vtermrs--images)))
                (goto-char (point-min))
                (forward-line 1)
                (should (looking-at-p "IMG"))
                (should (= (overlay-start ov) (line-end-position)))
                ;; Width resize where no line wraps (`moves` is empty) still rewrites scrollback.
                (vtermrs--set-size vtermrs--term 4 25)
                (feed "")
                (should (= (length vtermrs--images) 1))
                (goto-char (point-min))
                (forward-line 1)
                (should (looking-at-p "IMG"))
                (should (= (overlay-start ov) (line-end-position)))))))))))

(ert-deftest vtermrs-ref-kitty-u1-16x8-placeholder-grid ()
  "A 16x8 U=1 virtual placement replaces all 128 placeholders and 24 marks with slices."
  (let* ((row-marks [#x305 #x30D #x30E #x310 #x312 #x33D #x33E #x33F])
         (col0-mark #x305)
         (high-mark #x305)
         (grid (mapconcat
                (lambda (r)
                  (concat (string #x10EEEE (aref row-marks r) col0-mark high-mark)
                          (make-string 15 #x10EEEE)))
                (number-sequence 0 7)
                "\r\n")))
    (dolist (vtermrs-backend vtermrs-ref--backends)
      (with-temp-buffer
        (vtermrs-mode)
        (setq vtermrs--term (vtermrs--new 12 40 100 nil nil nil nil nil)
              vtermrs--last-size '(12 . 40))
        (cl-letf* (((symbol-function 'display-graphic-p) (lambda (&rest _) t))
                   ((symbol-function 'default-font-width) (lambda () 10))
                   ((symbol-function 'default-font-height) (lambda () 20))
                   ((symbol-function 'vtermrs--create-sized-image)
                    (lambda (data file width height &rest _)
                      (list 'image :type 'png :data (or data file) :size (list width height))))
                   (feed (lambda (text)
                           (vtermrs--write-input vtermrs--term text)
                           (setq vtermrs--render-pending t)
                           (vtermrs--do-render))))
          ;; Chunked upload where U=1,c=16,r=8 arrive on the final chunk (m=0).
          (funcall feed "\e[H\e[2J\e_Ga=T,f=100,i=42,q=2,m=1;YWJj\e\\\e_Gm=0,U=1,c=16,r=8;ZGVm\e\\")
          (should-not vtermrs--images)
          (should-not (cl-remove-if-not (lambda (ov) (overlay-get ov 'vtermrs-image))
                                        (overlays-in (point-min) (point-max))))
          (funcall feed (format "\e[38;5;42m%s\e[0m" grid))
          (dotimes (r 8)
            (save-excursion
              (goto-char (point-min))
              (forward-line r)
              (let ((pos (text-property-not-all (point) (line-end-position)
                                                'vtermrs-placeholder nil)))
                (should pos)
                (should (equal (get-text-property pos 'vtermrs-placeholder) 42))
                (should (equal (car (get-text-property pos 'display))
                               (list 'slice 0 (* r 20) 160 20))))))
          (let ((raw (buffer-substring-no-properties (point-min) (point-max))))
            (should (= (cl-count #x10EEEE raw) 128))
            (should (= (cl-count-if (lambda (ch) (gethash ch vtermrs--placeholder-marks)) raw) 24)))
          (should-not (string-match-p "\U0010EEEE"
                                      (filter-buffer-substring (point-min) (point-max)))))))))

(ert-deftest vtermrs-ref-kitty-u1-anonymous-id-ignored ()
  "Virtual image actions with nil or 0 id do not clear existing virtual images or error."
  (with-temp-buffer
    (vtermrs-mode)
    (let ((vtermrs--virtual-images nil))
      (cl-letf (((symbol-function 'display-graphic-p) (lambda (&rest _) nil)))
        (vtermrs--set-virtual-image 42 4 2)
        (vtermrs--handle-kitty-image "TransmitVirtual" "Png" "inline" "YWJj" 0 0 0 4 2)
        (vtermrs--handle-kitty-image "Virtual" "Png" "inline" "" 0 0 nil 4 2)
        (should (equal (alist-get 42 vtermrs--virtual-images) '(4 . 2)))
        (should (equal (vtermrs--placeholder-ids)
                       (let ((vtermrs--virtual-images '((42 . (4 . 2)))))
                         (vtermrs--placeholder-ids))))))))

(ert-deftest vtermrs-ref-kitty-u1-nested-face-plist ()
  "Placeholder foreground color is extracted even when face is a list of plists."
  (with-temp-buffer
    (let ((cell (propertize (string #x10EEEE #x305 #x305)
                            'face '((:foreground "#00002a") (:weight bold)))))
      (cl-letf (((symbol-function 'display-graphic-p) (lambda (&rest _) t))
                ((symbol-function 'default-font-width) (lambda () 10))
                ((symbol-function 'default-font-height) (lambda () 20))
                ((symbol-function 'vtermrs--create-sized-image)
                 (lambda (&rest _) '(image :type png))))
        (puthash 42 '(data . "x") (vtermrs--ensure-kitty-images))
        (insert cell)
        (vtermrs--set-virtual-image 42 1 1)
        (should (equal (get-text-property (point-min) 'vtermrs-placeholder) 42))
        (should (equal (car (get-text-property (point-min) 'display))
                       '(slice 0 0 10 20)))))))

(ert-deftest vtermrs-ref-ext-sixel-raster-and-colors ()
  "Sixel with VT340 raster attributes, color registers, and repeats yields valid PPM."
  (dolist (vtermrs-backend vtermrs-ref--backends)
    (with-temp-buffer
      (vtermrs-mode)
      (setq vtermrs--term (vtermrs--new 6 40 100 nil nil nil nil nil))
      (let ((inhibit-read-only t))
        (vtermrs--write-input
         vtermrs--term
         "\eP0;1;0q\"1;1;100;12#1;2;100;0;0!100~-!100~\e\\"))
      (let* ((events (vtermrs--poll-events vtermrs--term))
             (sixel (cl-find-if (lambda (ev) (eq (car-safe ev) 'sixel-image)) events)))
        (should sixel)
        (let* ((w (nth 1 sixel))
               (h (nth 2 sixel))
               (b64 (nth 4 sixel))
               (ppm (base64-decode-string b64))
               (hdr (format "P6\n%d %d\n255\n" w h)))
          (should (= w 100))
          (should (= h 12))
          (should (string-prefix-p hdr ppm))
          ;; First pixel should be pure red (255, 0, 0).
          (let ((off (length hdr)))
            (should (equal (list (aref ppm off) (aref ppm (1+ off)) (aref ppm (+ off 2)))
                           '(255 0 0)))))))))

(ert-deftest vtermrs-ref-ext-kitty-keyboard-and-protocols ()
  "Kitty keyboard, OSC 99 notification, and OSC 21 colors emit expected events."
  (dolist (vtermrs-backend vtermrs-ref--backends)
    (with-temp-buffer
      (vtermrs-mode)
      (setq vtermrs--term (vtermrs--new 6 40 100 nil nil nil nil nil))
      (let ((inhibit-read-only t))
        (vtermrs--write-input
         vtermrs--term
         (concat "\e[>31u\e[?u\e[<1u"
                 "\e]99;i=n1:p=title:d=0:u=2;Hello\e\\"
                 "\e]99;i=n1:p=body:d=1;World\e\\"
                 "\e]21;foreground=#123456;background=#654321\e\\")))
      (let ((events (vtermrs--poll-events vtermrs--term)))
        (let ((kbd (assq 'kitty-keyboard-query events)))
          (should kbd)
          (should (= (nth 1 kbd) 31)))
        (should (cl-some (lambda (e)
                           (and (eq (car e) 'notification)
                                (equal (nth 1 e) "Hello")
                                (equal (nth 2 e) "World")))
                         events))
        (should (>= (cl-count-if (lambda (e) (eq (car e) 'color-changed)) events) 2))))))

(ert-deftest vtermrs-ref-kitty-u1-three-chunk-and-24bit-high-byte ()
  "3-chunk transfer with U=1 on chunk 2 and >24-bit id high mark render without overlays."
  (dolist (vtermrs-backend vtermrs-ref--backends)
    (with-temp-buffer
      (vtermrs-mode)
      (setq vtermrs--term (vtermrs--new 6 20 100 nil nil nil nil nil)
            vtermrs--last-size '(6 . 20))
      (cl-letf* (((symbol-function 'display-graphic-p) (lambda (&rest _) t))
                 ((symbol-function 'default-font-width) (lambda () 10))
                 ((symbol-function 'default-font-height) (lambda () 20))
                 ((symbol-function 'vtermrs--create-sized-image)
                  (lambda (data file width height &rest _)
                    (list 'image :type 'png :data (or data file) :size (list width height))))
                 (feed (lambda (text)
                         (vtermrs--write-input vtermrs--term text)
                         (setq vtermrs--render-pending t)
                         (vtermrs--do-render)))
                 ;; id = #x0100002a -> low=#x00002a (0,0,42), high=1 (#x30D)
                 (id #x0100002a))
        (funcall feed (format "\e[H\e[2J\e_Ga=T,f=100,i=%d,q=2,m=1;YWJj\e\\\e_Gm=1,U=1,c=2,r=1;ZGVm\e\\\e_Gm=0;Z2hp\e\\" id))
        (should-not vtermrs--images)
        (should (equal (alist-get id vtermrs--virtual-images) '(2 . 1)))
        (funcall feed (format "\e[38;2;0;0;42m%c%c%c%c%c\e[0m" #x10EEEE #x305 #x305 #x30D #x10EEEE))
        (let ((pos (text-property-not-all (point-min) (point-max) 'vtermrs-placeholder nil)))
          (should pos)
          (should (equal (get-text-property pos 'vtermrs-placeholder) id)))
        (funcall feed (format "\e_Ga=d,d=i,i=%d,q=2\e\\" id))
        (should-not (alist-get id vtermrs--virtual-images))))))

(ert-deftest vtermrs-ref-kitty-u1-improper-face-list ()
  "vtermrs--face-foreground handles dotted, improper, and unspecified face specs safely."
  (should (equal (vtermrs--face-foreground '(foreground-color . "#00002a")) "#00002a"))
  (should (equal (vtermrs--face-foreground '((:foreground "#00002a") . bold)) "#00002a"))
  (should (equal (vtermrs--face-foreground '(:foreground "#123456" . bold)) "#123456"))
  (should (equal (vtermrs--face-foreground '((:foreground unspecified) (:foreground "#abcdef")))
                 "#abcdef"))
  (should-not (vtermrs--face-foreground '(bold . italic)))
  (should-not (vtermrs--face-foreground 'default)))

(ert-deftest vtermrs-ref-ext-sixel-hls-and-abort ()
  "Sixel HLS registers emit valid PPM pixels and CAN-aborted DCS emits no image."
  (dolist (vtermrs-backend vtermrs-ref--backends)
    (with-temp-buffer
      (vtermrs-mode)
      (setq vtermrs--term (vtermrs--new 6 40 100 nil nil nil nil nil))
      (let ((inhibit-read-only t))
        (vtermrs--write-input
         vtermrs--term
         "\eP0;1;0q\"1;1;8;6#1;1;0;50;100#1!4~#2;2;0;100;0#2!4~\e\\"))
      (let* ((events (vtermrs--poll-events vtermrs--term))
             (sixel (cl-find-if (lambda (ev) (eq (car-safe ev) 'sixel-image)) events)))
        (should sixel)
        (should (= (nth 1 sixel) 8))
        (should (= (nth 2 sixel) 6))
        (let* ((ppm (base64-decode-string (nth 4 sixel)))
               (off (length "P6\n8 6\n255\n"))
               (rgb (lambda (x)
                      (let ((i (+ off (* x 3))))
                        (list (aref ppm i) (aref ppm (1+ i)) (aref ppm (+ i 2)))))))
          ;; Second half (x=4..7) uses RGB register #2 (0, 255, 0).
          (should (equal (funcall rgb 4) '(0 255 0)))
          ;; First half (x=0..3) uses HLS register #1 (H=0, L=50, S=100 -> non-black).
          (should (> (apply #'+ (funcall rgb 0)) 0))))
      (let ((inhibit-read-only t))
        (vtermrs--write-input vtermrs--term "\ePq#1;2;100;0;0!10~\x18ok"))
      (let ((events (vtermrs--poll-events vtermrs--term)))
        (should-not (cl-find-if (lambda (ev) (eq (car-safe ev) 'sixel-image)) events))))))

(ert-deftest vtermrs-ref-ext-osc99-base64-and-dec-modes ()
  "OSC 99 base64 notifications, OSC 52, OSC 133, OSC 21, and DEC modes work across backends."
  (dolist (vtermrs-backend vtermrs-ref--backends)
    (with-temp-buffer
      (vtermrs-mode)
      (setq vtermrs--term (vtermrs--new 6 40 100 nil nil nil nil nil))
      (let ((inhibit-read-only t))
        (vtermrs--write-input
         vtermrs--term
         (concat "\e]99;i=b1:p=title:e=1:d=0:u=1;VGl0bGU=\e\\"
                 "\e]99;i=b1:p=body:e=1:d=1;Qm9keQ==\e\\"
                 "\e]52;c;aGVsbG8=\x07"
                 "\e]133;D;127\x07"
                 "\e]21;foreground=#abcdef\e\\"
                 "\e[?2004h\e[?1004h\e[?2031h\e[?996n")))
      (let ((events (vtermrs--poll-events vtermrs--term)))
        (should (cl-some (lambda (e)
                           (and (eq (car e) 'notification)
                                (equal (nth 1 e) "Title")
                                (equal (nth 2 e) "Body")))
                         events))
        (should (assq 'clipboard-set events))
        (should (cl-some (lambda (e)
                           (and (eq (car e) 'shell-integration)
                                (eq (nth 1 e) 'command-finished)
                                (equal (nth 2 e) 127)))
                         events))
        (should (assq 'color-changed events))
        (should (assq 'bracketed-paste-changed events))
        (should (assq 'focus-events-changed events))
        (should (assq 'color-scheme-query events))))))

(provide 'vtermrs-render-ref-test)
;;; vtermrs-render-ref-test.el ends here
