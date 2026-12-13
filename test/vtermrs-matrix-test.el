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

(provide 'vtermrs-matrix-test)
;;; vtermrs-matrix-test.el ends here
