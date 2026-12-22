;;; vtermrs-matrix-test.el --- Cross-matrix parity, state, and malformed/boundary tests -*- lexical-binding: t; -*-

(require 'ert)
(require 'cl-lib)
(require 'vtermrs)

(defconst vtermrs-matrix--backends '(libvtermrs wezterm alacritty ghostty))

;;; ============================================================
;;; Matrix 1: 4-Backend + Server Mode Key Encoding Parity
;;; ============================================================

(ert-deftest vtermrs-matrix-key-encoding-4backends-and-server-parity ()
  "Matrix: core keys and control/alt combos produce identical bytes across all 4
VT backends and Server mode (vtermrs--key-to-bytes)."
  (let ((cases '(("a" nil nil t "\x01")
                 ("c" nil nil t "\x03")
                 ("d" nil nil t "\x04")
                 ("z" nil nil t "\x1a")
                 ("/" nil nil t "\x1f")
                 ("<backspace>" nil nil t "\x08")
                 ("<backspace>" nil t t "\x1b\x08")
                 ("a" nil t nil "\ea")
                 ("<return>" nil nil nil "\r")
                 ("<tab>" nil nil nil "\t")
                 ("<escape>" nil nil nil "\x1b"))))
    (dolist (backend vtermrs-matrix--backends)
      (let ((vtermrs-backend backend))
        (with-temp-buffer
          (let ((term (vtermrs--new 6 40 50 nil nil nil nil nil)))
            (dolist (c cases)
              (pcase-let ((`(,key ,shift ,meta ,ctrl ,expected) c))
                (let ((sent nil))
                  (cl-letf (((symbol-function 'vtermrs--flush-output)
                             (lambda (s) (setq sent (concat sent s)))))
                    (vtermrs--update term key shift meta ctrl))
                  (should (equal (list backend key shift meta ctrl sent)
                                 (list backend key shift meta ctrl expected))))))))))
    ;; Server mode parity on same cases + pseudo-key suppression
    (dolist (c cases)
      (pcase-let ((`(,key ,shift ,meta ,ctrl ,expected) c))
        (should (equal (list 'server key shift meta ctrl
                             (vtermrs--key-to-bytes key shift meta ctrl))
                       (list 'server key shift meta ctrl expected)))))
    (dolist (pseudo '("<clear_scrollback>" "<start_paste>" "<end_paste>" ""))
      (should-not (vtermrs--key-to-bytes pseudo nil nil nil)))))

;;; ============================================================
;;; Matrix 2: 4-Backend SGR Full Attribute, Reset & Malformed Matrix
;;; ============================================================

(ert-deftest vtermrs-matrix-sgr-attributes-resets-and-malformed-4backends ()
  "Matrix: all SGR attributes (1,2,3,4,7,8,9), individual resets (22..29),
and malformed/overflow SGR sequences behave safely across all 4 backends."
  (dolist (backend vtermrs-matrix--backends)
    (let ((vtermrs-backend backend)
          (vtermrs-render-method 'normal))
      (with-temp-buffer
        (let ((term (vtermrs--new 8 60 50 nil nil nil nil nil)))
          ;; Individual attributes + individual resets
          (vtermrs--write-input
           term
           (concat
            "\033[1mB\033[22m"    ; bold then reset
            "\033[3mI\033[23m"    ; italic then reset
            "\033[4mU\033[24m"    ; underline then reset
            "\033[7mR\033[27m"    ; reverse then reset
            "\033[9mS\033[29m"    ; strike then reset
            "\033[38;2;10;20;30;48;2;40;50;60;8mH\033[28m" ; conceal then reset
            "N"                   ; plain normal char
            "\r\n"
            ;; Malformed / out-of-range / truncated SGR must not crash or corrupt "OK"
            "\033[38;2;999;0;0m\033[38;5;999m\033[38;2m\033[38;5m\033[4:99m\033[999999999m\033[0mOK"))
          (let ((inhibit-read-only t))
            (vtermrs--redraw term))
          (let ((line1 (buffer-substring-no-properties
                        (point-min)
                        (save-excursion (goto-char (point-min)) (line-end-position)))))
            (should (string-prefix-p "BIURSHN" line1)))
          ;; Check exact attributes on each char of line 1
          (should (eq (plist-get (get-text-property 1 'face) :weight) 'bold))
          (should (eq (plist-get (get-text-property 2 'face) :slant) 'italic))
          (should (plist-get (get-text-property 3 'face) :underline))
          (should (eq (plist-get (get-text-property 4 'face) :inverse-video) t))
          (should (eq (plist-get (get-text-property 5 'face) :strike-through) t))
          ;; Conceal: fg matches bg (#28323C)
          (let ((h-face (get-text-property 6 'face)))
            (should (equal (upcase (plist-get h-face :background)) "#28323C"))
            (should (equal (upcase (plist-get h-face :foreground)) "#28323C")))
          ;; After SGR 28 reset, 'N' has original fg (#0A141E), NOT concealed bg
          (let ((n-face (get-text-property 7 'face)))
            (should (equal (upcase (plist-get n-face :foreground)) "#0A141E")))
          ;; Line 2 after malformed SGR contains OK
          (save-excursion
            (goto-char (point-min))
            (forward-line 1)
            (should (string-prefix-p "OK" (buffer-substring-no-properties
                                           (point) (line-end-position))))))))))

;;; ============================================================
;;; Matrix 3: 4-Backend Malformed UTF-8 & Resize Boundary Matrix
;;; ============================================================

(ert-deftest vtermrs-matrix-malformed-utf8-and-resize-boundaries-4backends ()
  "Matrix: invalid UTF-8 bytes, truncated escapes, and extreme resize dimensions
never crash or corrupt subsequent Korean output across all 4 backends."
  (dolist (backend vtermrs-matrix--backends)
    (let ((vtermrs-backend backend)
          (vtermrs-render-method 'normal))
      (with-temp-buffer
        (let ((term (vtermrs--new 6 40 100 nil nil nil nil nil)))
          ;; Invalid UTF-8 + truncated CSI + valid Korean
          (vtermrs--write-input term (unibyte-string #xff #xc0 #xaf #xed #xa0 #x80))
          (vtermrs--write-input term "\033[1;2\x18한글OK\r\n")
          ;; Extreme resize boundaries: 0x0, 1x1, 1x2, 80x200, back to 6x40
          (dolist (sz '((0 . 0) (1 . 1) (1 . 2) (80 . 200) (6 . 40)))
            (vtermrs--set-size term (car sz) (cdr sz)))
          (vtermrs--write-input term "\r\nALIVE")
          (let ((inhibit-read-only t))
            (vtermrs--redraw term))
          (should (string-match-p "ALIVE" (buffer-substring-no-properties
                                           (point-min) (point-max)))))))))

;;; ============================================================
;;; Matrix 4: Cross-State Matrix (Direct/Server x Normal/Alt x Cursor x CopyMode)
;;; ============================================================

(ert-deftest vtermrs-matrix-cross-state-direct-and-server-copy-cursor ()
  "Matrix: Direct & Server modes x Normal/Alt screen x Visible/Hidden cursor x
Copy-Mode On/Off preserve cursor visibility, mouse gating, and buffer integrity."
  ;; Direct mode matrix
  (dolist (alt-p '(nil t))
    (dolist (cursor-vis '(t nil))
      (let ((vtermrs-backend 'libvtermrs)
            (vtermrs-enable-frame-coalescing nil)
            (buf (generate-new-buffer " *vtermrs-matrix-direct*")))
        (unwind-protect
            (save-window-excursion
              (switch-to-buffer buf)
              (vtermrs-mode)
              (let ((term (vtermrs--new 6 40 50 nil nil nil nil nil)))
                (setq vtermrs--term term)
                (when alt-p
                  (vtermrs--write-input term "\033[?1049h"))
                (vtermrs--write-input term (if cursor-vis "\033[?25h" "\033[?25l"))
                (vtermrs--write-input term "\033[?1000hINIT")
                (vtermrs--handle-events (vtermrs--poll-events term))
                (vtermrs--do-render)
                (should (eq (not (null cursor-type)) cursor-vis))
                (should (vtermrs-mouse-enabled-p))
                ;; Enter copy-mode: cursor always visible, mouse paused
                (vtermrs-copy-mode 1)
                (should cursor-type)
                (should-not (vtermrs-mouse-enabled-p))
                ;; Incoming DECSCUSR + DECTCEM during copy-mode must NOT hide cursor
                (vtermrs--handle-cursor-shape-changed 'underline)
                (vtermrs--handle-cursor-visibility cursor-vis)
                (should (eq cursor-type 'hbar))
                ;; Exit copy-mode: exact cursor-vis & shape restored, mouse resumed
                (vtermrs-copy-mode -1)
                (should (eq cursor-type (if cursor-vis 'hbar nil)))
                (should (vtermrs-mouse-enabled-p))))
          (when (buffer-live-p buf)
            (kill-buffer buf))))))
  ;; Server mode matrix (cursor visible vs hidden x copy-mode)
  (dolist (cursor-vis '(t nil))
    (let ((buf (generate-new-buffer " *vtermrs-matrix-server*")))
      (unwind-protect
          (save-window-excursion
            (switch-to-buffer buf)
            (vtermrs-mode)
            (setq vtermrs--server-mode t)
            (let ((cv (if cursor-vis t :json-false)))
              (vtermrs--server-render-frame
               `((full . t) (nr . 2) (nc . 10) (cr . 0) (cc . 1) (cv . ,cv)
                 (r . [((i . 0) (c . [((c . "1"))]))]))
               nil)
              (should (eq (not (null cursor-type)) cursor-vis))
              (vtermrs-copy-mode 1)
              (should cursor-type)
              ;; Incoming frame while in copy-mode must NOT mutate buffer or hide cursor
              (vtermrs--server-render-frame
               `((full . t) (nr . 2) (nc . 10) (cr . 0) (cc . 1) (cv . ,cv)
                 (r . [((i . 0) (c . [((c . "2"))]))]))
               nil)
              (should (equal (buffer-substring-no-properties (point-min) (point-max)) "1"))
              (should cursor-type)
              (vtermrs-copy-mode -1)
              (should (equal (buffer-substring-no-properties (point-min) (point-max)) "2"))
              (should (eq (not (null cursor-type)) cursor-vis))))
        (when (buffer-live-p buf)
          (kill-buffer buf))))))

;;; ============================================================
;;; Matrix 5: Elisp Palette, Color Stack, OSC 7 & Server Malformed Boundaries
;;; ============================================================

(ert-deftest vtermrs-matrix-elisp-malformed-and-boundary-inputs ()
  "Matrix: color conversion, color response encoding, XTPUSHCOLORS/XTPOPCOLORS,
OSC 7 directory handling, and Server frame rendering tolerate malformed/boundary inputs."
  ;; Color conversion edge cases
  (should (equal (vtermrs--color-to-hex "#123456") "#123456"))
  (should (equal (vtermrs--color-to-hex "#abcdef") "#ABCDEF"))
  (should-not (vtermrs--color-to-hex "unspecified"))
  (should-not (vtermrs--color-to-hex "unspecified-fg"))
  (should-not (vtermrs--color-to-hex "unspecified-bg"))
  (should-not (vtermrs--color-to-hex ""))
  (should-not (vtermrs--color-to-hex nil))
  (should-not (vtermrs--color-to-hex 42))
  (should-not (vtermrs--color-to-hex "#GGGGGG"))

  ;; Color query encoding edge cases
  (should (equal (vtermrs--encode-color-response 'foreground nil "#123456")
                 "\e]10;rgb:1212/3434/5656\e\\"))
  (should (equal (vtermrs--encode-color-response 'background nil "#abcdef")
                 "\e]11;rgb:abab/cdcd/efef\e\\"))
  (should (equal (vtermrs--encode-color-response 'cursor nil "#00ff80")
                 "\e]12;rgb:0000/ffff/8080\e\\"))
  (should-not (vtermrs--encode-color-response 'unknown nil "#123456"))
  (should-not (vtermrs--encode-color-response 'foreground nil nil))
  (should-not (vtermrs--encode-color-response 'foreground nil "#ZZZZZZ"))

  ;; Color stack overflow (>16 pushes), underflow, and 0/negative pop counts
  (with-temp-buffer
    (setq-local vtermrs--custom-palette nil)
    (setq-local vtermrs--color-stack nil)
    (dotimes (_ 25)
      (vtermrs--handle-color-stack-push nil))
    (should (<= (length vtermrs--color-stack) 16))
    (vtermrs--handle-color-changed 'palette 1 "#112233")
    (vtermrs--handle-color-stack-pop 0)
    (should-not vtermrs--custom-palette)
    (vtermrs--handle-color-stack-pop -5)
    (vtermrs--handle-color-stack-pop 999)
    (should-not vtermrs--color-stack))

  ;; OSC 7 directory edge cases (empty, nil, malformed percent, TRAMP)
  (with-temp-buffer
    (setq default-directory "/tmp/")
    (vtermrs--handle-directory-changed "")
    (should (equal default-directory "/tmp/"))
    (vtermrs--handle-directory-changed nil)
    (should (equal default-directory "/tmp/"))
    (vtermrs--handle-directory-changed "/tmp/bad%ZZdir")
    (should (stringp default-directory)))

  ;; Server frame malformed payloads must not throw errors
  (with-temp-buffer
    (vtermrs--server-render-frame nil nil)
    (vtermrs--server-render-frame '((full . t)) nil)
    (vtermrs--server-render-frame '((full . t) (nr . 0) (nc . 0) (cr . -1) (cc . -1) (cv . t) (r . [])) nil)))

;;; ============================================================
;;; Matrix 6: 4-Renderer Equivalence Matrix (normal / row-diff / char-diff / prerender)
;;; ============================================================

(ert-deftest vtermrs-matrix-4renderers-identical-text-and-faces ()
  "Matrix: normal, row-diff, char-diff, invalid-method fallback, and prerender
produce identical buffer text and face properties on complex Korean + SGR 8 conceal +
curly underline + underline color + reverse."
  (let ((payload (concat
                  "\033[1;38;2;255;100;50m한글Bold\033[0m "
                  "\033[4:3;58;2;0;200;255mWave\033[0m "
                  "\033[38;2;1;2;3;48;2;10;20;30;8mHide\033[0m\r\n"
                  "\033[7mRev\033[0m Plain"))
        (face-at (lambda (pos)
                   (or (get-text-property pos 'face)
                       (cl-some (lambda (o) (overlay-get o 'face))
                                (overlays-at pos)))))
        (results nil))
    (dolist (method '(normal row-diff char-diff unknown-fallback))
      (let ((vtermrs-backend 'wezterm)
            (vtermrs-render-method method)
            (vtermrs-enable-frame-coalescing nil)
            (buf (generate-new-buffer (format " *vtermrs-m6-%s*" method))))
        (unwind-protect
            (save-window-excursion
              (switch-to-buffer buf)
              (vtermrs-mode)
              (let ((term (vtermrs--new 6 50 50 nil nil nil nil nil)))
                (setq vtermrs--term term)
                (vtermrs--write-input term payload)
                (setq vtermrs--render-pending t)
                (vtermrs--do-render)
                ;; Second incremental update to exercise diff renderers
                (vtermrs--write-input term "!")
                (setq vtermrs--render-pending t)
                (vtermrs--do-render)
                (should (vtermrs--get-prerendered-frame term))
                (let* ((txt (buffer-substring-no-properties (point-min) (point-max)))
                       (f-han (funcall face-at 1))
                       (wave-pos (save-excursion
                                   (goto-char (point-min))
                                   (search-forward "Wave" nil t)
                                   (- (point) 4)))
                       (hide-pos (save-excursion
                                   (goto-char (point-min))
                                   (search-forward "Hide" nil t)
                                   (- (point) 4)))
                       (rev-pos (save-excursion
                                  (goto-char (point-min))
                                  (search-forward "Rev" nil t)
                                  (- (point) 3))))
                  (should (string-match-p "한글Bold Wave Hide" txt))
                  (should (string-match-p "Rev Plain!" txt))
                  (should (eq (plist-get f-han :weight) 'bold))
                  (should (equal (upcase (plist-get f-han :foreground)) "#FF6432"))
                  (should (equal (plist-get (funcall face-at wave-pos) :underline)
                                 '(:color "#00C8FF" :style wave)))
                  (let ((hf (funcall face-at hide-pos)))
                    (should (equal (upcase (plist-get hf :background)) "#0A141E"))
                    (should (equal (upcase (plist-get hf :foreground)) "#0A141E")))
                  (should (eq (plist-get (funcall face-at rev-pos) :inverse-video) t))
                  (push (cons method txt) results))))
          (when (buffer-live-p buf)
            (kill-buffer buf)))))
    ;; All renderers must produce identical visible text (ignoring trailing space padding)
    (let* ((norm (lambda (s)
                   (mapconcat #'string-trim-right (split-string s "\n") "\n")))
           (ref (funcall norm (cdar results))))
      (dolist (r (cdr results))
        (should (equal (funcall norm (cdr r)) ref))))))

;;; ============================================================
;;; Matrix 7: 4-Backend CSI/DECSTBM Out-of-Range & REP Freeze Guard
;;; ============================================================

(ert-deftest vtermrs-matrix-4backends-decstbm-oob-and-rep-freeze-guard ()
  "Matrix: inverted/huge DECSTBM margins, out-of-bounds CUP, ED 3 J, and huge
REP (CSI 999999999 b) never freeze or crash across all 4 backends."
  (dolist (backend vtermrs-matrix--backends)
    (let ((vtermrs-backend backend)
          (vtermrs-render-method 'normal)
          (t0 (float-time)))
      (with-temp-buffer
        (let ((term (vtermrs--new 6 40 50 nil nil nil nil nil)))
          ;; Inverted margin (5;2), huge margin (0;999), OOB CUP (999;999),
          ;; huge REP freeze attack, ED 3 J, then clean reset + "SAFE"
          (vtermrs--write-input
           term
           "\033[5;2r\033[0;999r\033[999;999HX\033[999999999b\033[3J\033[r\033[2J\033[HSAFE")
          (let ((inhibit-read-only t))
            (vtermrs--redraw term))
          (should (< (- (float-time) t0) 2.0))
          (should (string-match-p "SAFE" (buffer-substring-no-properties
                                          (point-min) (point-max)))))))))

;;; ============================================================
;;; Matrix 8: Server Mode Split/Corrupted JSON, Diff-Before-Full & Full Key Table
;;; ============================================================

(ert-deftest vtermrs-matrix-server-malformed-diff-and-full-key-table ()
  "Matrix: Server diff frames with nil cache or OOB row indices never error,
and vtermrs--key-to-bytes covers F1..F12, arrows, nav keys, and edge inputs."
  ;; Diff frame arriving before any full frame + OOB/negative row index
  (with-temp-buffer
    (setq-local vtermrs--server-row-cache nil)
    (vtermrs--server-render-frame
     '((nr . 3) (nc . 10) (cr . 0) (cc . 0) (cv . t)
       (r . [((i . 999) (c . [((c . "X"))]))
             ((i . -1) (c . [((c . "Y"))]))
             ((i . 0) (c . [((c . "Z")) ((c . "") (w . 0))]))]))
     nil)
    (should (string-match-p "Z" (buffer-substring-no-properties (point-min) (point-max)))))

  ;; Full special key table parity in Server mode
  (let ((special-cases '(("<up>" nil nil nil "\033[A")
                         ("<down>" nil nil nil "\033[B")
                         ("<right>" nil nil nil "\033[C")
                         ("<left>" nil nil nil "\033[D")
                         ("<home>" nil nil nil "\033[H")
                         ("<end>" nil nil nil "\033[F")
                         ("<delete>" nil nil nil "\033[3~")
                         ("<prior>" nil nil nil "\033[5~")
                         ("<next>" nil nil nil "\033[6~")
                         ("<f1>" nil nil nil "\033OP")
                         ("<f2>" nil nil nil "\033OQ")
                         ("<f3>" nil nil nil "\033OR")
                         ("<f4>" nil nil nil "\033OS")
                         (" " nil nil t "\x00")
                         ("/" nil nil t "\x1f"))))
    (dolist (c special-cases)
      (pcase-let ((`(,k ,s ,m ,ctrl ,exp) c))
        (should (equal (list k (vtermrs--key-to-bytes k s m ctrl))
                       (list k exp)))))))

;;; ============================================================
;;; Matrix 9: OSC 51 Security Allowlist & Error Isolation
;;; ============================================================

(ert-deftest vtermrs-matrix-osc51-allowlist-and-error-isolation ()
  "Matrix: OSC 51 rejects non-allowlisted commands, isolates errors inside
allowlisted commands, and safely ignores nil/empty commands."
  (let* ((ran nil)
         (vtermrs-eval-cmds (list (list "allowed-ok" (lambda (&rest args) (setq ran args)))
                                  (list "allowed-err" (lambda (&rest _) (error "boom"))))))
    ;; Non-allowlisted command MUST NOT run
    (vtermrs--handle-emacs-shell-command "shell-command" '("echo pwned"))
    (should-not ran)
    ;; Nil / empty command must not error
    (vtermrs--handle-emacs-shell-command nil nil)
    (vtermrs--handle-emacs-shell-command "" nil)
    ;; Erroring allowlisted command must be caught cleanly
    (vtermrs--handle-emacs-shell-command "allowed-err" '("x"))
    ;; Valid allowlisted command executes with exact args
    (vtermrs--handle-emacs-shell-command "allowed-ok" '("arg1" "arg2"))
    (should (equal ran '("arg1" "arg2")))))

;;; ============================================================
;;; Matrix 10: Server Filter Split/Corrupt JSON & End-to-End Copy-Mode Deferral
;;; ============================================================

(ert-deftest vtermrs-matrix-server-filter-split-corrupt-json-and-copy-mode-e2e ()
  "Matrix: vtermrs--server-filter handles byte-split JSON, recovers after corrupt
JSON lines, and defers+replays Frame messages across vtermrs-copy-mode end-to-end."
  (let ((buf (generate-new-buffer " *vtermrs-m10-server-filter*")))
    (unwind-protect
        (save-window-excursion
          (switch-to-buffer buf)
          (vtermrs-mode)
          (setq vtermrs--server-mode t)
          (let* ((fake-proc 'mock-server-proc)
                 (frame1-json (concat (json-encode
                                       `((type . "Frame")
                                         (frame . ((full . t) (nr . 1) (nc . 10)
                                                   (cr . 0) (cc . 2) (cv . t)
                                                   (r . [((i . 0) (c . [((c . "O")) ((c . "K"))]))])))))
                                      "\n"))
                 (frame2-json (concat (json-encode
                                       `((type . "Frame")
                                         (frame . ((full . t) (nr . 1) (nc . 10)
                                                   (cr . 0) (cc . 2) (cv . t)
                                                   (r . [((i . 0) (c . [((c . "N")) ((c . "W"))]))])))))
                                      "\n")))
            (cl-letf (((symbol-function 'process-buffer) (lambda (_p) buf)))
              ;; 1. Corrupt JSON line + split valid Frame1 across 2 chunks
              (let ((mid (/ (length frame1-json) 2)))
                (vtermrs--server-filter fake-proc (concat "{corrupt-json\n" (substring frame1-json 0 mid)))
                (vtermrs--server-filter fake-proc (substring frame1-json mid)))
              (should (equal (buffer-substring-no-properties (point-min) (point-max)) "OK"))
              ;; 2. Enter copy-mode -> Frame2 arrives via server-filter -> deferred, NOT dropped!
              (vtermrs-copy-mode 1)
              (vtermrs--server-filter fake-proc frame2-json)
              (should (equal (buffer-substring-no-properties (point-min) (point-max)) "OK"))
              (should vtermrs--server-deferred-frames)
              ;; 3. Exit copy-mode -> Frame2 replays automatically!
              (vtermrs-copy-mode -1)
              (should (equal (buffer-substring-no-properties (point-min) (point-max)) "NW")))))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

;;; ============================================================
;;; Matrix 11: Inline Image & Hyperlink Malformed Input Guards
;;; ============================================================

(ert-deftest vtermrs-matrix-inline-image-and-hyperlink-malformed-guards ()
  "Matrix: Sixel image handler and OSC 8 hyperlink handlers tolerate nil,
out-of-bounds dimensions, disabled flags, and malformed base64 without error."
  (with-temp-buffer
    (let ((vtermrs-enable-inline-images nil))
      (vtermrs--handle-sixel-image 10 10 "AAAA"))
    (let ((vtermrs-enable-inline-images t))
      (vtermrs--handle-sixel-image 0 10 "AAAA")
      (vtermrs--handle-sixel-image -5 10 "AAAA")
      (vtermrs--handle-sixel-image 5000 10 "AAAA")
      (vtermrs--handle-sixel-image 10 10 nil)
      (vtermrs--handle-sixel-image 10 10 "!!!invalid!!!"))
    ;; OSC 8 link spans are kept newest first and bounded
    (dotimes (i (+ 10 vtermrs--max-hyperlink-spans))
      (vtermrs--handle-hyperlink-span (list "https://example.com" i 0 "x" nil)))
    (should (= (length vtermrs--hyperlink-spans) vtermrs--max-hyperlink-spans))
    (should (= (nth 1 (car vtermrs--hyperlink-spans))
               (+ 9 vtermrs--max-hyperlink-spans)))))

;;; ============================================================
;;; Matrix 12: Lifecycle Cleanup Idempotency & Malformed Event Tuples
;;; ============================================================

(ert-deftest vtermrs-matrix-lifecycle-cleanup-idempotent-and-malformed-events ()
  "Matrix: vtermrs--cleanup is idempotent when called multiple times, and
vtermrs--handle-events safely ignores nil/unknown/truncated tuples while coalescing bells."
  (let ((ding-count 0)
        (vtermrs-enable-bell t))
    (with-temp-buffer
      (cl-letf (((symbol-function 'ding) (lambda (&optional _arg) (setq ding-count (1+ ding-count)))))
        (vtermrs--handle-events
         '(nil
           (unknown-event 1 2 3)
           (bell)
           (bell)
           (bell)
           (title-changed "Safe\nTitle")))
        (should (= ding-count 1))
        (should (equal vtermrs--title "SafeTitle")))
      ;; Calling cleanup twice must never error
      (vtermrs--cleanup)
      (vtermrs--cleanup))))

;;; ============================================================
;;; Matrix 13: Kitty Image / Badge / Clipboard Query / Unscroll Guards
;;; ============================================================

(ert-deftest vtermrs-matrix-kitty-image-badge-clipboard-unscroll-malformed ()
  "Matrix: malformed args to unscroll, clipboard-query, badge-changed, and kitty-image
must never crash, must sanitize mode-line badge injection, must ignore unknown kitty actions,
and must block ../ path traversal on kitty temp-file deletion."
  (with-temp-buffer
    ;; 1. Unscroll non-integer / negative / zero
    (setq vtermrs--term 'dummy-term)
    (vtermrs--handle-unscroll nil)
    (vtermrs--handle-unscroll "bad")
    (vtermrs--handle-unscroll -5)
    (vtermrs--handle-unscroll 0)
    (setq vtermrs--term nil)

    ;; 2. Clipboard query with nil / string / integer / symbol selection
    (let ((vtermrs-enable-osc52-clipboard t))
      (cl-letf (((symbol-function 'gui-get-selection) (lambda (&rest _) "clip"))
                ((symbol-function 'vtermrs-send-string) (lambda (&rest _) nil)))
        (vtermrs--handle-clipboard-query nil)
        (vtermrs--handle-clipboard-query "c")
        (vtermrs--handle-clipboard-query 123)
        (vtermrs--handle-clipboard-query 'clipboard)))

    ;; 3. Badge changed: non-string ignored, control chars stripped, % escaped for mode-line
    (setq mode-line-process nil)
    (vtermrs--handle-badge-changed 12345)
    (should-not mode-line-process)
    (vtermrs--handle-badge-changed "ok\n100%bad")
    (should (stringp mode-line-process))
    (should-not (string-match-p "\n" mode-line-process))
    (should (string-match-p "100%%bad" mode-line-process))

    ;; 4. Kitty image: nil source-type, unknown action, and ../ delete traversal guard
    (let ((vtermrs-enable-inline-images t)
          (displayed 0)
          (deleted nil))
      (cl-letf (((symbol-function 'display-graphic-p) (lambda (&rest _) t))
                ((symbol-function 'vtermrs--kitty-display-image)
                 (lambda (&rest _) (setq displayed (1+ displayed))))
                ((symbol-function 'file-exists-p) (lambda (_) t))
                ((symbol-function 'delete-file)
                 (lambda (p &rest _) (push p deleted))))
        ;; Nil / non-string source-type must not error
        (vtermrs--handle-kitty-image "TransmitAndDisplay" "Png" nil nil 10 10 1)
        (vtermrs--handle-kitty-image "TransmitAndDisplay" "Png" 999 nil 10 10 2)
        ;; Unknown action must NOT fall through to display
        (vtermrs--handle-kitty-image "Query" "Png" "inline" (base64-encode-string "x") 10 10 3)
        (vtermrs--handle-kitty-image nil "Png" "inline" (base64-encode-string "x") 10 10 4)
        (should (= displayed 0))
        ;; Delete with ../ traversal escaping temporary-file-directory must NOT delete
        (vtermrs--ensure-kitty-images)
        (let ((traversal (concat (file-name-as-directory (temporary-file-directory))
                                 "../outside-vtermrs-secret.png")))
          (puthash 99 (cons 'file traversal) vtermrs--kitty-images)
          (vtermrs--handle-kitty-image "Delete" "Png" "inline" nil nil nil 99)
          (should-not deleted))))))

;;; ============================================================
;;; Matrix 14: Bracketed Paste Injection, send-string & Mouse Guards
;;; ============================================================

(ert-deftest vtermrs-matrix-paste-injection-send-string-and-mouse-guards ()
  "Matrix: vtermrs-send-string ignores non-strings, vtermrs-yank neutralizes embedded
ESC[201~ bracketed-paste escape sequences, and mouse handler ignores non-cons events."
  (with-temp-buffer
    ;; 1. vtermrs-send-string with non-string inputs must not error
    (vtermrs-send-string nil)
    (vtermrs-send-string 42)
    (vtermrs-send-string 'sym)

    ;; 2. vtermrs-yank must strip embedded \e[201~ bracketed-paste terminator
    (let ((sent nil)
          (vtermrs--term 'dummy-term))
      (cl-letf (((symbol-function 'current-kill)
                 (lambda (&rest _) "safe\e[201~rm -rf /\e[200~tail"))
                ((symbol-function 'vtermrs-send-key) (lambda (&rest _) nil))
                ((symbol-function 'vtermrs--send-string)
                 (lambda (_term s) (push s sent) nil)))
        (vtermrs-yank)
        (should (= (length sent) 1))
        (should-not (string-match-p "\e\\[201~" (car sent)))
        (should (string-match-p "safe" (car sent)))))

    ;; 3. vtermrs--mouse-event-to-terminal with malformed non-cons events
    (should-not (vtermrs--mouse-event-to-terminal nil))
    (should-not (vtermrs--mouse-event-to-terminal 123))
    (should-not (vtermrs--mouse-event-to-terminal 'down-mouse-1))))

;;; ============================================================
;;; Matrix 15: vtermrs-compat Boundary Arguments
;;; ============================================================

(ert-deftest vtermrs-matrix-compat-layer-boundary-args ()
  "Matrix: vtermrs-compat helpers handle nil, non-integer, zero, and negative args safely."
  (let ((orig-goto (and (fboundp 'vterm--goto-line) (symbol-function 'vterm--goto-line)))
        (orig-del (and (fboundp 'vterm--delete-lines) (symbol-function 'vterm--delete-lines))))
    (unwind-protect
        (progn
          (fmakunbound 'vterm--goto-line)
          (fmakunbound 'vterm--delete-lines)
          (load "vtermrs-compat" nil t)
          (with-temp-buffer
            (insert "line1\nline2\nline3\n")
            (vterm--goto-line)
            (vterm--goto-line nil)
            (vterm--goto-line "bad")
            (vterm--goto-line -5)
            (should (= (line-number-at-pos) 1))
            (vterm--delete-lines)
            (vterm--delete-lines nil)
            (vterm--delete-lines "bad")
            (vterm--delete-lines -3)))
      (when orig-goto (fset 'vterm--goto-line orig-goto))
      (when orig-del (fset 'vterm--delete-lines orig-del)))))

;;; ============================================================
;;; Matrix 16: TRAMP OSC 7 Percent-Decoding & Literal Percent
;;; ============================================================

(ert-deftest vtermrs-matrix-tramp-osc7-percent-decode-and-literal-percent ()
  "Matrix: OSC 7 directory change over TRAMP must percent-decode %XX (spaces & UTF-8)
while preserving the TRAMP remote prefix and leaving literal non-hex % intact."
  (with-temp-buffer
    (setq default-directory "/ssh:bazzite:/home/timlee/")
    (vtermrs--handle-directory-changed "/home/timlee/my%20project")
    (should (equal default-directory "/ssh:bazzite:/home/timlee/my project/"))
    (vtermrs--handle-directory-changed "/home/timlee/%EC%84%9C%EC%8B%9D")
    (should (equal default-directory "/ssh:bazzite:/home/timlee/서식/"))
    (vtermrs--handle-directory-changed "/home/timlee/100%done")
    (should (equal default-directory "/ssh:bazzite:/home/timlee/100%done/"))))

;;; ============================================================
;;; Matrix 17: Server Color & Cell Malformed Non-Alist Guards
;;; ============================================================

(ert-deftest vtermrs-matrix-server-cell-and-color-malformed-non-alist ()
  "Matrix: malformed non-alist color, cell, and attrs payloads from server JSON
must return nil safely instead of throwing wrong-type-argument listp."
  (should-not (vtermrs--server-color-to-face-spec "#ff0000" :foreground))
  (should-not (vtermrs--server-color-to-face-spec 123 :background))
  (should-not (vtermrs--server-color-to-face-spec [1 2 3] :foreground))
  (should-not (vtermrs--server-cell-to-face "not-a-cell"))
  (should-not (vtermrs--server-cell-to-face 42))
  (should-not (vtermrs--server-cell-to-face [1 2]))
  (should-not (vtermrs--server-cell-to-face '((f . "bad") (b . 99) (a . "bad-attrs")))))

;;; ============================================================
;;; Matrix 18: Server Rendering (Vector Rows, Newline Invariant, Cursor Non-Mutation)
;;; ============================================================

(ert-deftest vtermrs-matrix-server-rendering-vector-rows-newline-and-cursor-no-mutate ()
  "Matrix: server renderer must handle legacy vector-of-vectors full frames,
sanitize CR/LF inside cells, ignore malformed non-list cells/diffs/events,
and never mutate buffer text when positioning cursor past EOL."
  ;; 1. vtermrs--server-render-row: sanitize CR/LF and skip non-alist cells
  (let ((rendered (vtermrs--server-render-row
                   (vector '((c . "A")) '((c . "x\ny\rz")) "malformed-cell" '((c . "B"))))))
    (should-not (string-match-p "[\r\n]" rendered))
    (should (string-prefix-p "A" rendered))
    (should (string-suffix-p "B" rendered)))

  ;; 2. Legacy vector-of-vectors full-frame format in both normal mode & copy-mode
  (with-temp-buffer
    (setq vtermrs--server-mode t
          vtermrs-copy-mode nil
          vtermrs--server-row-cache (make-hash-table :test 'eql))
    (let ((legacy-frame
           `((rows . ,(vector (vector '((c . "A")) '((c . "B")))
                              (vector '((c . "C")))))
             (cursor_row . 999)
             (cursor_col . 20)
             (cursor_visible . t)
             (num_rows . 2)
             (num_cols . 20)
             (events . ,(vector "malformed-event")))))
      ;; Copy-mode deferral must not crash on vector row
      (setq vtermrs-copy-mode t)
      (vtermrs--server-render-frame legacy-frame (vector "malformed-event"))
      (should (= (length vtermrs--server-deferred-frames) 1))
      ;; Normal rendering must render cleanly AND out-of-bounds cursor_row=999 must NOT pad last line
      (setq vtermrs-copy-mode nil)
      (vtermrs--server-render-frame legacy-frame (vector "malformed-event"))
      (should (equal (buffer-string) "AB\nC"))
      ;; Malformed diff entry (non-list) must not crash
      (vtermrs--server-render-frame
       `((full . :json-false)
         (rows . ,(vector "malformed-diff-row"))
         (num_rows . 2)
         (num_cols . 20))
       nil)
      (should (equal (buffer-string) "AB\nC")))))

;;; ============================================================
;;; Matrix 19: Char-Diff Buffer Desync Must Never Delete Across Newline
;;; ============================================================

(ert-deftest vtermrs-matrix-char-diff-desync-never-eats-next-row-newline ()
  "Matrix: when a buffer line length desyncs from char-diff's prev_rows cache,
char-diff must safely resync that line instead of deleting across the newline
and corrupting the next terminal row."
  (with-temp-buffer
    (let ((term (vtermrs--new 4 20 100 nil nil nil nil nil)))
      (vtermrs--write-input term "AAAAAAAAAA\r\nBBBBBBBBBB")
      (vtermrs--redraw-char-diff term)
      ;; Simulate external shortening of row 0 ("AAAAAAAAAA" -> "AA")
      (let ((inhibit-read-only t))
        (goto-char (point-min))
        (delete-region (+ (point-min) 2) (line-end-position)))
      ;; Now rewrite row 0 with shorter text and run char-diff
      (vtermrs--write-input term "\x1b[1;1H\x1b[KNEW0")
      (vtermrs--redraw-char-diff term)
      (let ((lines (split-string (buffer-string) "\n")))
        (should (equal (string-trim-right (nth 0 lines)) "NEW0"))
        (should (equal (string-trim-right (nth 1 lines)) "BBBBBBBBBB"))))))

;;; ============================================================
;;; Matrix 20: Row-Diff Must Preserve Non-Vtermrs External Overlays
;;; ============================================================

(ert-deftest vtermrs-matrix-row-diff-preserves-external-overlays ()
  "Matrix: row-diff line updates must only remove 'vtermrs overlays and
must preserve external user/package overlays (isearch, hl-line, avy, etc.)."
  (with-temp-buffer
    (let ((term (vtermrs--new 4 20 100 nil nil nil nil nil)))
      (vtermrs--write-input term "hello\r\nworld")
      (vtermrs--redraw-diff term)
      (let ((ext-ov (make-overlay (point-min) (+ (point-min) 3))))
        (overlay-put ext-ov 'vtermrs-test-external t)
        (vtermrs--write-input term "\x1b[1;1H\x1b[Khello2")
        (vtermrs--redraw-diff term)
        (should (cl-some (lambda (ov) (overlay-get ov 'vtermrs-test-external))
                         (overlays-in (point-min) (point-max))))))))

(provide 'vtermrs-matrix-test)
;;; vtermrs-matrix-test.el ends here
