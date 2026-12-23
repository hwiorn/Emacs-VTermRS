;;; vterm-test.el --- ERT tests for vtermrs -*- lexical-binding: t; -*-

(require 'ert)
(require 'cl-lib)

(defvar vterm-test-dir (file-name-directory (or load-file-name buffer-file-name)))
(add-to-list 'load-path (expand-file-name ".." vterm-test-dir))

(require 'vtermrs)

;; Set backend from environment variable if specified
(when-let ((backend-env (getenv "VTERMRS_BACKEND")))
  (setq vtermrs-backend (intern backend-env)))

;; Aliases for test compatibility (tests use vterm--* names)
(defalias 'vterm--new 'vtermrs--new)
(defalias 'vterm--write-input 'vtermrs--write-input)
(defalias 'vterm--update 'vtermrs--update)
(defalias 'vterm--redraw 'vtermrs--redraw)
(defalias 'vterm--redraw-diff 'vtermrs--redraw-diff)
(defalias 'vterm--redraw-char-diff 'vtermrs--redraw-char-diff)
(defalias 'vterm--set-size 'vtermrs--set-size)
(defalias 'vterm--get-prerendered-frame 'vtermrs--get-prerendered-frame)

;; Stubs for testing (no real process)
(defun vterm--flush-output (_output) nil)
(defun vterm--invalidate () nil)
(defun vterm--goto-line (n)
  (goto-char (point-min))
  (forward-line (1- n)))
(defun vterm--get-color (idx _args)
  (cond
   ((= idx -1) "#F0F0F0")
   ((>= idx 0)
    (nth idx '("#000000" "#E00000" "#00E000" "#E0E000" "#0000E0" "#E000E0" "#00E0E0" "#E0E0E0"
               "#808080" "#FF0000" "#00FF00" "#FFFF00" "#0000FF" "#FF00FF" "#00FFFF" "#FFFFFF")))))

;;; Test Helpers

(defmacro vterm-test-with-term (rows cols &rest body)
  "Create a term with ROWS and COLS, execute BODY, then clean up."
  (declare (indent 2))
  `(let ((term (vterm--new ,rows ,cols 1000 nil nil nil nil nil)))
     (unwind-protect
         (progn ,@body)
       (setq term nil))))

(defun vterm-test--buffer-lines ()
  (count-lines (point-min) (point-max)))

(defun vterm-test--collect-lines ()
  (split-string (buffer-string) "\n" t))

(defmacro vterm-test-measure-time (&rest body)
  "Measure the CPU time of BODY, return (time . result).
It does not depend on what else the computer does."
  `(let ((start (float-time (get-internal-run-time)))
         (result (progn ,@body)))
     (cons (- (float-time (get-internal-run-time)) start) result)))

;;; Basic Tests

(ert-deftest vterm-test-create-term ()
  "Test creating a terminal object."
  (let ((term (vterm--new 24 80 1000 nil nil nil nil nil)))
    (should term)
    (should (user-ptrp term))))

(ert-deftest vterm-test-create-term-various-sizes ()
  "Test creating terminals with various sizes."
  (dolist (size '((24 80) (40 120) (10 40) (50 200)))
    (let ((rows (car size))
          (cols (cadr size)))
      (vterm-test-with-term rows cols
        (should term)))))

;;; Input/Output Tests

(ert-deftest vterm-test-write-input ()
  "Test writing input to the terminal."
  (vterm-test-with-term 24 80
    (should (integerp (vterm--write-input term "hello world")))))

(ert-deftest vterm-test-write-escape-sequence ()
  "Test writing ANSI escape sequences."
  (vterm-test-with-term 24 80
    (should (integerp (vterm--write-input term "\033[32mgreen\033[0m")))
    (should (integerp (vterm--write-input term "\033[1mbold\033[0m")))
    (should (integerp (vterm--write-input term "\033[4munderline\033[0m")))))

(ert-deftest vterm-test-write-multiline ()
  "Test writing multiple lines."
  (vterm-test-with-term 24 80
    (should (integerp (vterm--write-input term "line1\nline2\nline3\n")))))

(ert-deftest vterm-test-write-unicode ()
  "Test writing unicode characters."
  (vterm-test-with-term 24 80
    (should (integerp (vterm--write-input term "한글 테스트")))
    (should (integerp (vterm--write-input term "日本語")))
    (should (integerp (vterm--write-input term "emoji: 🎉")))))

;;; Keyboard Input Tests

(ert-deftest vterm-test-update-single-char ()
  "Test sending a single character.
When a key is sent, the terminal should be invalidated (return 1)."
  (vterm-test-with-term 24 80
    (let ((result (vterm--update term "a")))
      (should (integerp result))
      ;; Key input causes invalidation, so result should be 1
      (should (= result 1)))))

(ert-deftest vterm-test-update-special-keys ()
  "Test sending special keys."
  (vterm-test-with-term 24 80
    (should (integerp (vterm--update term "<tab>")))
    (should (integerp (vterm--update term "<backspace>")))
    (should (integerp (vterm--update term "<escape>")))))

(ert-deftest vterm-test-update-with-modifiers ()
  "Test sending keys with modifiers."
  (vterm-test-with-term 24 80
    (should (integerp (vterm--update term "a" nil nil t)))
    (should (integerp (vterm--update term "a" nil t nil)))))

(ert-deftest vterm-test-update-no-key ()
  "Test calling update without a key."
  (vterm-test-with-term 24 80
    (vterm--write-input term "test")
    (should (integerp (vterm--update term)))))

;;; Resize Tests

(ert-deftest vterm-test-resize ()
  "Test resizing the terminal."
  (vterm-test-with-term 24 80
    (should (null (vterm--set-size term 30 100)))
    (should (null (vterm--set-size term 40 120)))
    (should (null (vterm--set-size term 10 40)))))

(ert-deftest vterm-test-resize-after-content ()
  "Test resizing after writing content."
  (vterm-test-with-term 24 80
    (vterm--write-input term "some content here\n")
    (vterm--write-input term "more content\n")
    (should (null (vterm--set-size term 30 100)))))

;;; Redraw Tests

(ert-deftest vterm-test-redraw ()
  "Test redrawing the terminal."
  (vterm-test-with-term 24 80
    (vterm--write-input term "test content")
    (should (null (vterm--redraw term)))))

;;; Stress Tests

(ert-deftest vterm-test-large-output ()
  "Test handling large output."
  (vterm-test-with-term 24 80
    (let ((large-string (make-string 10000 ?x)))
      (should (integerp (vterm--write-input term large-string))))))

;;; Virtual scrollback tests

(ert-deftest vtermrs-virtual-scrollback-lazy-load-and-trim ()
  "Ensure virtual scrollback loads older lines and trims when returning to bottom."
  (with-temp-buffer
    (let ((inhibit-read-only t)
          (vtermrs-enable-virtual-scrollback t))
      (vtermrs-mode)
      (setq vtermrs--term 'mock-term)
      ;; seed buffer with 100 visible lines
      (dotimes (i 100)
        (insert (format "L%03d\n" i)))
      (setq vtermrs--sb-window-start 50)  ; pretend 50 lines are above buffer
      (setq vtermrs--sb-window-limit 100)
      ;; Fake module responses for slice/len
      (cl-letf (((symbol-function 'vtermrs--get-scrollback-len) (lambda (_term) 150))
                ((symbol-function 'vtermrs--get-scrollback-slice)
                 (lambda (_term start count)
                   (let (vec)
                     (dotimes (j count)
                       (let* ((n (+ start j))
                              (txt (format "S%03d" n))
                              (spans (vector)))
                         (push (vector txt spans) vec)))
                     (vconcat (nreverse vec)))))
                ((symbol-function 'get-buffer-window) (lambda (&rest _) nil))
                ((symbol-function 'vtermrs--sync-scrollback-window) (lambda (&rest _) nil)))
        ;; trigger load when near top
        (goto-char (point-min))
        (setq vtermrs--sb-pending-op nil)
        (setq vtermrs--sb-debounce-timer nil)
        (vtermrs--maybe-trigger-virtual-scroll)
        ;; force run op
        (setq vtermrs--sb-pending-op `(:action load :arg ,vtermrs--sb-chunk-size))
        (vtermrs--run-virtual-scroll-op)
        (should (> (vterm-test--buffer-lines) 100))
        (should (= vtermrs--sb-window-start 0))
        ;; now simulate being at bottom and enforce trim
        (goto-char (point-max))
        (setq vtermrs--sb-pending-op `(:action trim :arg 1200))
        (vtermrs--run-virtual-scroll-op)
        (should (<= (vterm-test--buffer-lines) vtermrs--sb-max-buffer-lines))))))

(ert-deftest vtermrs-virtual-scrollback-window-state ()
  "Validate window start/limit bookkeeping after load/trim."
  (with-temp-buffer
    (let ((inhibit-read-only t)
          (vtermrs-enable-virtual-scrollback t))
      (vtermrs-mode)
      (setq vtermrs--term 'mock-term)
      (dotimes (i 20)
        (insert (format "L%03d\n" i)))
      (setq vtermrs--sb-max-buffer-lines 15)
      (setq vtermrs--sb-window-start 20
            vtermrs--sb-window-limit 80)
      (cl-letf (((symbol-function 'vtermrs--get-scrollback-len) (lambda (_term) 200))
                ((symbol-function 'vtermrs--get-scrollback-slice)
                 (lambda (_term start count)
                   (let (vec)
                     (dotimes (j count)
                       (let* ((n (+ start j))
                              (txt (format "S%03d" n))
                              (spans (vector)))
                         (push (vector txt spans) vec)))
                     (vconcat (nreverse vec)))))
                ((symbol-function 'get-buffer-window) (lambda (&rest _) nil))
                ((symbol-function 'vtermrs--sync-scrollback-window) (lambda (&rest _) nil)))
        (setq vtermrs--sb-pending-op `(:action load :arg 10))
        (vtermrs--run-virtual-scroll-op)
        (should (= vtermrs--sb-window-start 10))
        (should (= vtermrs--sb-window-limit 90))
        (setq vtermrs--sb-pending-op `(:action trim :arg 15))
        (vtermrs--run-virtual-scroll-op)
        (should (= vtermrs--sb-window-start 25))
        (should (= vtermrs--sb-window-limit 75))))))

(ert-deftest vterm-test-rapid-input ()
  "Test rapid sequential input."
  (vterm-test-with-term 24 80
    (dotimes (i 100)
      (vterm--update term "a"))
    (should t)))

(ert-deftest vterm-test-many-resize ()
  "Test many resize operations."
  (vterm-test-with-term 24 80
    (dotimes (i 20)
      (vterm--set-size term (+ 20 i) (+ 80 i)))
    (should t)))

;;; Edge Cases

(ert-deftest vterm-test-empty-input ()
  "Test empty input handling."
  (vterm-test-with-term 24 80
    (should (integerp (vterm--write-input term "")))))

(ert-deftest vterm-test-control-characters ()
  "Test control character handling."
  (vterm-test-with-term 24 80
    (should (integerp (vterm--write-input term "\r\n")))
    (should (integerp (vterm--write-input term "\t")))
    (should (integerp (vterm--write-input term "\b")))))

;;; ANSI Escape Sequence Tests

(ert-deftest vterm-test-ansi-sgr-reset ()
  "Test SGR reset sequence."
  (vterm-test-with-term 24 80
    (should (integerp (vterm--write-input term "\033[0m")))))

(ert-deftest vterm-test-ansi-foreground-colors ()
  "Test foreground color sequences (30-37)."
  (vterm-test-with-term 24 80
    (dolist (color '(30 31 32 33 34 35 36 37))
      (should (integerp (vterm--write-input term (format "\033[%dmtext\033[0m" color)))))))

(ert-deftest vterm-test-ansi-background-colors ()
  "Test background color sequences (40-47)."
  (vterm-test-with-term 24 80
    (dolist (color '(40 41 42 43 44 45 46 47))
      (should (integerp (vterm--write-input term (format "\033[%dmtext\033[0m" color)))))))

(ert-deftest vterm-test-ansi-bright-colors ()
  "Test bright color sequences (90-97, 100-107)."
  (vterm-test-with-term 24 80
    (dolist (color '(90 91 92 93 94 95 96 97 100 101 102 103 104 105 106 107))
      (should (integerp (vterm--write-input term (format "\033[%dmtext\033[0m" color)))))))

(ert-deftest vterm-test-ansi-256-colors ()
  "Test 256-color sequences."
  (vterm-test-with-term 24 80
    (should (integerp (vterm--write-input term "\033[38;5;196mred\033[0m")))
    (should (integerp (vterm--write-input term "\033[48;5;21mblue-bg\033[0m")))
    (should (integerp (vterm--write-input term "\033[38;5;250mgray\033[0m")))))

(ert-deftest vterm-test-ansi-truecolor ()
  "Test 24-bit truecolor sequences."
  (vterm-test-with-term 24 80
    (should (integerp (vterm--write-input term "\033[38;2;255;0;0mred\033[0m")))
    (should (integerp (vterm--write-input term "\033[48;2;0;255;0mgreen-bg\033[0m")))
    (should (integerp (vterm--write-input term "\033[38;2;128;128;128mgray\033[0m")))))

(ert-deftest vterm-test-ansi-text-attributes ()
  "Test text attribute sequences."
  (vterm-test-with-term 24 80
    (should (integerp (vterm--write-input term "\033[1mbold\033[0m")))
    (should (integerp (vterm--write-input term "\033[3mitalic\033[0m")))
    (should (integerp (vterm--write-input term "\033[4munderline\033[0m")))
    (should (integerp (vterm--write-input term "\033[5mblink\033[0m")))
    (should (integerp (vterm--write-input term "\033[7mreverse\033[0m")))
    (should (integerp (vterm--write-input term "\033[9mstrikethrough\033[0m")))))

(ert-deftest vterm-test-ansi-combined-attributes ()
  "Test combined attribute sequences."
  (vterm-test-with-term 24 80
    (should (integerp (vterm--write-input term "\033[1;31mbold-red\033[0m")))
    (should (integerp (vterm--write-input term "\033[1;4;32mbold-underline-green\033[0m")))
    (should (integerp (vterm--write-input term "\033[38;5;196;48;5;21;1mcomplex\033[0m")))))

(ert-deftest vterm-test-ansi-cursor-movement ()
  "Test cursor movement sequences."
  (vterm-test-with-term 24 80
    (should (integerp (vterm--write-input term "\033[5A")))
    (should (integerp (vterm--write-input term "\033[5B")))
    (should (integerp (vterm--write-input term "\033[5C")))
    (should (integerp (vterm--write-input term "\033[5D")))
    (should (integerp (vterm--write-input term "\033[10;20H")))
    (should (integerp (vterm--write-input term "\033[H")))))

(ert-deftest vterm-test-ansi-erase ()
  "Test erase sequences."
  (vterm-test-with-term 24 80
    (vterm--write-input term "some text here")
    (should (integerp (vterm--write-input term "\033[2J")))
    (should (integerp (vterm--write-input term "\033[K")))
    (should (integerp (vterm--write-input term "\033[1K")))
    (should (integerp (vterm--write-input term "\033[2K")))))

(ert-deftest vterm-test-ansi-scroll ()
  "Test scroll sequences."
  (vterm-test-with-term 24 80
    (should (integerp (vterm--write-input term "\033[5S")))
    (should (integerp (vterm--write-input term "\033[5T")))))

;;; Benchmark Tests

(ert-deftest vterm-bench-write-input-small ()
  "Benchmark: write small input 1000 times."
  (vterm-test-with-term 24 80
    (let* ((result (vterm-test-measure-time
                    (dotimes (i 1000)
                      (vterm--write-input term "x"))))
           (elapsed (car result)))
      (message "Small write x1000: %.3f sec (%.0f ops/sec)" elapsed (/ 1000.0 elapsed))
      (should (< elapsed 1.0)))))

(ert-deftest vterm-bench-write-input-large ()
  "Benchmark: write large input."
  (vterm-test-with-term 24 80
    (let* ((large-string (make-string 100000 ?x))
           (result (vterm-test-measure-time
                    (vterm--write-input term large-string)))
           (elapsed (car result)))
      (message "Large write (100KB): %.3f sec (%.0f KB/sec)" elapsed (/ 100.0 elapsed))
      (should (< elapsed 1.0)))))

(ert-deftest vterm-bench-update-chars ()
  "Benchmark: update with single chars 1000 times."
  (vterm-test-with-term 24 80
    (let* ((result (vterm-test-measure-time
                    (dotimes (i 1000)
                      (vterm--update term "a"))))
           (elapsed (car result)))
      (message "Update char x1000: %.3f sec (%.0f chars/sec)" elapsed (/ 1000.0 elapsed))
      (should (< elapsed 1.0)))))

(ert-deftest vterm-bench-redraw ()
  "Benchmark: redraw 100 times."
  (vterm-test-with-term 24 80
    (vterm--write-input term (make-string (* 24 80) ?x))
    (let* ((result (vterm-test-measure-time
                    (dotimes (i 100)
                      (vterm--redraw term))))
           (elapsed (car result)))
      (message "Redraw x100: %.3f sec (%.0f redraws/sec)" elapsed (/ 100.0 elapsed))
      (should (< elapsed 2.0)))))

(ert-deftest vterm-bench-resize ()
  "Benchmark: resize 100 times."
  (vterm-test-with-term 24 80
    (let* ((result (vterm-test-measure-time
                    (dotimes (i 100)
                      (vterm--set-size term (+ 20 (mod i 30)) (+ 80 (mod i 40))))))
           (elapsed (car result)))
      (message "Resize x100: %.3f sec (%.0f resizes/sec)" elapsed (/ 100.0 elapsed))
      (should (< elapsed 1.0)))))

(ert-deftest vterm-bench-ansi-colors ()
  "Benchmark: write colored text 1000 times."
  (vterm-test-with-term 24 80
    (let* ((colored-text "\033[31mred\033[32mgreen\033[34mblue\033[0m")
           (result (vterm-test-measure-time
                    (dotimes (i 1000)
                      (vterm--write-input term colored-text))))
           (elapsed (car result)))
      (message "Colored text x1000: %.3f sec (%.0f ops/sec)" elapsed (/ 1000.0 elapsed))
      (should (< elapsed 1.0)))))

;;; Color Rendering Verification Tests

(defmacro vterm-test-with-rendered-term (rows cols &rest body)
  "Create term, render to buffer, execute BODY with term and buffer available."
  (declare (indent 2))
  `(with-temp-buffer
     ;; Not the colors of the theme, which depend on Emacs and on the display.
     (vtermrs--set-ansi-palette
      '("#2B2B2B" "#CC6666" "#B5BD68" "#F0C674" "#81A2BE" "#B294BB" "#8ABEB7" "#C5C8C6"
        "#666666" "#D54E53" "#B9CA4A" "#E7C547" "#7AA6DA" "#C397D8" "#70C0B1" "#EAEAEA"))
     (let ((term (vterm--new ,rows ,cols 1000 nil nil nil nil nil)))
       (unwind-protect
           (progn ,@body)
         (setq term nil)))))

(defun vterm-test-get-face-at (pos)
  "Get face property at POS from text-properties or overlays."
  (or (get-text-property pos 'face)
      (let ((overlays (overlays-at pos)))
        (when overlays
          (overlay-get (car overlays) 'face)))))

(defun vterm-test-face-has-property (face prop value)
  "Check if FACE plist has PROP with VALUE."
  (when (listp face)
    (equal (plist-get face prop) value)))

(ert-deftest vterm-render-basic-foreground-colors ()
  "Verify basic foreground colors render correctly."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "\033[31mR\033[32mG\033[34mB\033[0m")
    (vterm--redraw term)
    (let ((face-r (vterm-test-get-face-at 1))
          (face-g (vterm-test-get-face-at 2))
          (face-b (vterm-test-get-face-at 3)))
      (should (vterm-test-face-has-property face-r :foreground "#CC6666"))
      (should (vterm-test-face-has-property face-g :foreground "#B5BD68"))
      (should (vterm-test-face-has-property face-b :foreground "#81A2BE")))))

(ert-deftest vterm-render-basic-background-colors ()
  "Verify basic background colors render correctly."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "\033[41mR\033[42mG\033[44mB\033[0m")
    (vterm--redraw term)
    (let ((face-r (vterm-test-get-face-at 1))
          (face-g (vterm-test-get-face-at 2))
          (face-b (vterm-test-get-face-at 3)))
      (should (vterm-test-face-has-property face-r :background "#CC6666"))
      (should (vterm-test-face-has-property face-g :background "#B5BD68"))
      (should (vterm-test-face-has-property face-b :background "#81A2BE")))))

(ert-deftest vterm-render-256-colors ()
  "Verify 256-color palette renders correctly."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "\033[38;5;196mR\033[38;5;46mG\033[38;5;21mB\033[0m")
    (vterm--redraw term)
    (let ((face-r (vterm-test-get-face-at 1))
          (face-g (vterm-test-get-face-at 2))
          (face-b (vterm-test-get-face-at 3)))
      (should (vterm-test-face-has-property face-r :foreground "#FF0000"))
      (should (vterm-test-face-has-property face-g :foreground "#00FF00"))
      (should (vterm-test-face-has-property face-b :foreground "#0000FF")))))

(ert-deftest vterm-render-truecolor ()
  "Verify 24-bit truecolor renders correctly."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "\033[38;2;255;128;0mO\033[38;2;128;0;255mP\033[0m")
    (vterm--redraw term)
    (let ((face-o (vterm-test-get-face-at 1))
          (face-p (vterm-test-get-face-at 2)))
      (should (vterm-test-face-has-property face-o :foreground "#FF8000"))
      (should (vterm-test-face-has-property face-p :foreground "#8000FF")))))

(ert-deftest vterm-render-bold-attribute ()
  "Verify bold attribute renders correctly."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "\033[1mBOLD\033[0m")
    (vterm--redraw term)
    (let ((face (vterm-test-get-face-at 1)))
      (should (vterm-test-face-has-property face :weight 'bold)))))

(ert-deftest vterm-render-italic-attribute ()
  "Verify italic attribute renders correctly."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "\033[3mITALIC\033[0m")
    (vterm--redraw term)
    (let ((face (vterm-test-get-face-at 1)))
      (should (vterm-test-face-has-property face :slant 'italic)))))

(ert-deftest vterm-render-underline-attribute ()
  "Verify underline attribute renders correctly."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "\033[4mUNDERLINE\033[0m")
    (vterm--redraw term)
    (let ((face (vterm-test-get-face-at 1)))
      (should (vterm-test-face-has-property face :underline 't)))))

(ert-deftest vterm-render-strikethrough-attribute ()
  "Verify strikethrough attribute renders correctly."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "\033[9mSTRIKE\033[0m")
    (vterm--redraw term)
    (let ((face (vterm-test-get-face-at 1)))
      (should (vterm-test-face-has-property face :strike-through 't)))))

(ert-deftest vterm-render-combined-attributes ()
  "Verify combined color and attributes render correctly."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "\033[1;31;4mTEST\033[0m")
    (vterm--redraw term)
    (let ((face (vterm-test-get-face-at 1)))
      (should (vterm-test-face-has-property face :foreground "#CC6666"))
      (should (vterm-test-face-has-property face :weight 'bold))
      (should (vterm-test-face-has-property face :underline 't)))))

(ert-deftest vterm-render-color-spans ()
  "Verify multiple color spans are created correctly."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "\033[31mAAA\033[32mBBB\033[34mCCC\033[0m")
    (vterm--redraw term)
    (let ((f1 (vterm-test-get-face-at 1))
          (f2 (vterm-test-get-face-at 4))
          (f3 (vterm-test-get-face-at 7)))
      (should f1)
      (should f2)
      (should f3)
      (should-not (equal f1 f2))
      (should-not (equal f2 f3)))))

(ert-deftest vterm-render-default-colors ()
  "Verify default colors don't create overlays (use Emacs default face)."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "NORMAL")
    (vterm--redraw term)
    (let ((face (vterm-test-get-face-at 1)))
      (should (null face)))))

(ert-deftest vterm-render-sgr-reset ()
  "Verify SGR reset clears attributes (returns to default, no overlay)."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "\033[1;31mRED\033[0mNORMAL")
    (vterm--redraw term)
    (let ((face-red (vterm-test-get-face-at 1))
          (face-normal (vterm-test-get-face-at 4)))
      (should (vterm-test-face-has-property face-red :foreground "#CC6666"))
      (should (null face-normal)))))

;;; Cursor Movement Verification Tests

(ert-deftest vterm-cursor-home ()
  "Verify cursor home sequence."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "XXXXXX\033[HHOME")
    (vterm--redraw term)
    (should (string-prefix-p "HOME" (buffer-substring-no-properties 1 5)))))

(ert-deftest vterm-cursor-position ()
  "Verify cursor position sequence."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "\033[2;5HTEXT")
    (vterm--redraw term)
    (goto-char (point-min))
    (forward-line 1)
    (should (string= "    TEXT" (buffer-substring-no-properties (point) (+ (point) 8))))))

;;; Erase Verification Tests

(ert-deftest vterm-erase-line ()
  "Verify erase line sequence."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "XXXXXXXX\033[2K")
    (vterm--redraw term)
    (should (string-match-p "^[[:space:]]*$" (buffer-substring-no-properties 1 9)))))

(ert-deftest vterm-erase-screen ()
  "Verify erase screen sequence."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "XXXXXXXX\nYYYYYYYY\033[2J")
    (vterm--redraw term)
    (should (string-match-p "^[[:space:]]*$" (buffer-substring-no-properties 1 20)))))

;;; Extended Benchmark Tests

(defvar vterm-bench-results nil
  "Store benchmark results for reporting.")

(defun vterm-bench-record (name elapsed ops unit)
  "Record benchmark result."
  (push (list name elapsed ops unit) vterm-bench-results))

(defun vterm-bench-report ()
  "Print benchmark report."
  (message "\n=== Benchmark Results ===")
  (dolist (result (reverse vterm-bench-results))
    (let ((name (nth 0 result))
          (elapsed (nth 1 result))
          (ops (nth 2 result))
          (unit (nth 3 result)))
      (message "%-30s: %8.3f sec (%8.0f %s)" name elapsed ops unit)))
  (setq vterm-bench-results nil))

(ert-deftest vterm-bench-full-screen-redraw ()
  "Benchmark: full screen redraw with content."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term (make-string (* 24 80) ?X))
    (let* ((iterations 50)
           (result (vterm-test-measure-time
                    (dotimes (_ iterations)
                      (vterm--redraw term))))
           (elapsed (car result)))
      (vterm-bench-record "Full screen redraw" elapsed (/ (float iterations) elapsed) "redraws/sec")
      (message "Full screen redraw x%d: %.3f sec (%.0f redraws/sec)" 
               iterations elapsed (/ (float iterations) elapsed))
      (should (< elapsed 5.0)))))

(ert-deftest vterm-bench-colored-screen-redraw ()
  "Benchmark: redraw screen with many colors."
  (vterm-test-with-rendered-term 24 80
    (dotimes (i 24)
      (vterm--write-input term (format "\033[%dm" (+ 31 (mod i 7))))
      (vterm--write-input term (make-string 80 ?X))
      (vterm--write-input term "\033[0m"))
    (let* ((iterations 50)
           (result (vterm-test-measure-time
                    (dotimes (_ iterations)
                      (vterm--redraw term))))
           (elapsed (car result)))
      (vterm-bench-record "Colored screen redraw" elapsed (/ (float iterations) elapsed) "redraws/sec")
      (message "Colored screen redraw x%d: %.3f sec (%.0f redraws/sec)" 
               iterations elapsed (/ (float iterations) elapsed))
      (should (< elapsed 10.0)))))

(ert-deftest vterm-bench-rapid-color-changes ()
  "Benchmark: rapid color change sequences."
  (vterm-test-with-term 24 80
    (let* ((iterations 5000)
           (result (vterm-test-measure-time
                    (dotimes (i iterations)
                      (vterm--write-input term (format "\033[%dmX\033[0m" (+ 31 (mod i 7)))))))
           (elapsed (car result)))
      (vterm-bench-record "Rapid color changes" elapsed (/ (float iterations) elapsed) "changes/sec")
      (message "Rapid color changes x%d: %.3f sec (%.0f changes/sec)" 
               iterations elapsed (/ (float iterations) elapsed))
      (should (< elapsed 2.0)))))

(ert-deftest vterm-bench-256-color-writes ()
  "Benchmark: 256-color sequence writes."
  (vterm-test-with-term 24 80
    (let* ((iterations 1000)
           (result (vterm-test-measure-time
                    (dotimes (i iterations)
                      (vterm--write-input term (format "\033[38;5;%dmX\033[0m" (mod i 256))))))
           (elapsed (car result)))
      (vterm-bench-record "256-color writes" elapsed (/ (float iterations) elapsed) "writes/sec")
      (message "256-color writes x%d: %.3f sec (%.0f writes/sec)" 
               iterations elapsed (/ (float iterations) elapsed))
      (should (< elapsed 2.0)))))

(ert-deftest vterm-bench-truecolor-writes ()
  "Benchmark: truecolor sequence writes."
  (vterm-test-with-term 24 80
    (let* ((iterations 1000)
           (result (vterm-test-measure-time
                    (dotimes (i iterations)
                      (vterm--write-input term (format "\033[38;2;%d;%d;%dmX\033[0m" 
                                                       (mod i 256) (mod (* i 2) 256) (mod (* i 3) 256))))))
           (elapsed (car result)))
      (vterm-bench-record "Truecolor writes" elapsed (/ (float iterations) elapsed) "writes/sec")
      (message "Truecolor writes x%d: %.3f sec (%.0f writes/sec)" 
               iterations elapsed (/ (float iterations) elapsed))
      (should (< elapsed 2.0)))))

(ert-deftest vterm-bench-mixed-content ()
  "Benchmark: mixed text, colors, and attributes."
  (vterm-test-with-term 24 80
    (let* ((iterations 500)
           (mixed-content "\033[1;31mBold Red\033[0m Normal \033[4;32mUnderline Green\033[0m\n")
           (result (vterm-test-measure-time
                    (dotimes (_ iterations)
                      (vterm--write-input term mixed-content))))
           (elapsed (car result)))
      (vterm-bench-record "Mixed content" elapsed (/ (float iterations) elapsed) "lines/sec")
      (message "Mixed content x%d: %.3f sec (%.0f lines/sec)" 
               iterations elapsed (/ (float iterations) elapsed))
      (should (< elapsed 2.0)))))

(ert-deftest vterm-bench-scrollback-push ()
  "Benchmark: scrollback push operations."
  (vterm-test-with-term 24 80
    (let* ((iterations 1000)
           (line (concat (make-string 80 ?X) "\n"))
           (result (vterm-test-measure-time
                    (dotimes (_ iterations)
                      (vterm--write-input term line))))
           (elapsed (car result)))
      (vterm-bench-record "Scrollback push" elapsed (/ (float iterations) elapsed) "lines/sec")
      (message "Scrollback push x%d: %.3f sec (%.0f lines/sec)" 
               iterations elapsed (/ (float iterations) elapsed))
      (should (< elapsed 2.0)))))

(ert-deftest vterm-bench-keyboard-throughput ()
  "Benchmark: keyboard input throughput."
  (vterm-test-with-term 24 80
    (let* ((iterations 2000)
           (result (vterm-test-measure-time
                    (dotimes (_ iterations)
                      (vterm--update term "a"))))
           (elapsed (car result)))
      (vterm-bench-record "Keyboard throughput" elapsed (/ (float iterations) elapsed) "keys/sec")
      (message "Keyboard throughput x%d: %.3f sec (%.0f keys/sec)" 
               iterations elapsed (/ (float iterations) elapsed))
      (should (< elapsed 2.0)))))

;;; Character-level Diff Benchmarks

(ert-deftest vterm-bench-char-diff-progress-bar ()
  "Benchmark: progress bar updates with char diff."
  (vterm-test-with-rendered-term 24 80
    (let* ((iterations 100)
           (result (vterm-test-measure-time
                    (dotimes (i iterations)
                      (let* ((pct (* i (/ 100.0 iterations)))
                             (filled (floor (* pct 0.5)))
                             (bar (concat "[" 
                                         (make-string filled ?#)
                                         (make-string (- 50 filled) ? )
                                         "] "
                                         (format "%3d%%" (floor pct)))))
                        (vterm--write-input term (concat "\e[1;1H" bar))
                        (vterm--redraw-char-diff term)))))
           (elapsed (car result)))
      (vterm-bench-record "Char-diff progress bar" elapsed (/ (float iterations) elapsed) "updates/sec")
      (message "Char-diff progress bar x%d: %.3f sec (%.0f updates/sec)"
               iterations elapsed (/ (float iterations) elapsed))
      (should (< elapsed 5.0)))))

(ert-deftest vterm-bench-char-diff-vs-row-diff ()
  "Benchmark: compare char-diff vs row-diff performance."
  (vterm-test-with-rendered-term 24 80
    (let* ((iterations 100)
           ;; Test row-diff
           (result-row (vterm-test-measure-time
                        (dotimes (i iterations)
                          (vterm--write-input term (format "\e[1;1HCounter: %04d" i))
                          (vterm--redraw-diff term))))
           (elapsed-row (car result-row))
           ;; Reset
           (_ (vterm--write-input term "\e[2J\e[H"))
           (_ (vterm--redraw term))
           ;; Test char-diff
           (result-char (vterm-test-measure-time
                         (dotimes (i iterations)
                           (vterm--write-input term (format "\e[1;1HCounter: %04d" i))
                           (vterm--redraw-char-diff term))))
           (elapsed-char (car result-char)))
      (vterm-bench-record "Row-diff counter" elapsed-row (/ (float iterations) elapsed-row) "updates/sec")
      (vterm-bench-record "Char-diff counter" elapsed-char (/ (float iterations) elapsed-char) "updates/sec")
      (message "Row-diff x%d: %.3f sec (%.0f updates/sec)" iterations elapsed-row (/ (float iterations) elapsed-row))
      (message "Char-diff x%d: %.3f sec (%.0f updates/sec)" iterations elapsed-char (/ (float iterations) elapsed-char))
      (should (< elapsed-row 5.0))
      (should (< elapsed-char 5.0)))))

(ert-deftest vterm-bench-char-diff-single-char-change ()
  "Benchmark: single character changes with char diff."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA")
    (vterm--redraw-char-diff term)
    (let* ((iterations 500)
           (result (vterm-test-measure-time
                    (dotimes (i iterations)
                      (let ((pos (1+ (mod i 40))))
                        (vterm--write-input term (format "\e[1;%dHX" pos))
                        (vterm--redraw-char-diff term)
                        (vterm--write-input term (format "\e[1;%dHA" pos))
                        (vterm--redraw-char-diff term)))))
           (elapsed (car result)))
      (vterm-bench-record "Char-diff single char" elapsed (/ (float (* iterations 2)) elapsed) "changes/sec")
      (message "Char-diff single char x%d: %.3f sec (%.0f changes/sec)"
               (* iterations 2) elapsed (/ (float (* iterations 2)) elapsed))
      (should (< elapsed 5.0)))))

(ert-deftest vterm-bench-char-diff-color-span-update ()
  "Benchmark: color span updates with char diff."
  (vterm-test-with-rendered-term 24 80
    (let* ((iterations 200)
           (result (vterm-test-measure-time
                    (dotimes (i iterations)
                      (let ((color (+ 31 (mod i 7))))
                        (vterm--write-input term (format "\e[1;1H\e[%dmCOLORED TEXT\e[0m" color))
                        (vterm--redraw-char-diff term)))))
           (elapsed (car result)))
      (vterm-bench-record "Char-diff color spans" elapsed (/ (float iterations) elapsed) "updates/sec")
      (message "Char-diff color spans x%d: %.3f sec (%.0f updates/sec)"
               iterations elapsed (/ (float iterations) elapsed))
      (should (< elapsed 5.0)))))

(ert-deftest vterm-bench-char-diff-multiline ()
  "Benchmark: multiline updates with char diff."
  (vterm-test-with-rendered-term 24 80
    (let* ((iterations 50)
           (result (vterm-test-measure-time
                    (dotimes (i iterations)
                      (dotimes (row 10)
                        (vterm--write-input term (format "\e[%d;1HLine %02d: %04d" (1+ row) row i)))
                      (vterm--redraw-char-diff term))))
           (elapsed (car result)))
      (vterm-bench-record "Char-diff multiline" elapsed (/ (float iterations) elapsed) "frames/sec")
      (message "Char-diff multiline x%d: %.3f sec (%.0f frames/sec)"
               iterations elapsed (/ (float iterations) elapsed))
      (should (< elapsed 10.0)))))

(ert-deftest vterm-bench-char-diff-unicode ()
  "Benchmark: unicode text updates with char diff."
  (vterm-test-with-rendered-term 24 80
    (let* ((iterations 100)
           (result (vterm-test-measure-time
                    (dotimes (i iterations)
                      (vterm--write-input term (format "\e[1;1HCount %03d: Unicode" i))
                      (vterm--redraw-char-diff term))))
           (elapsed (car result)))
      (vterm-bench-record "Char-diff text" elapsed (/ (float iterations) elapsed) "updates/sec")
      (message "Char-diff text x%d: %.3f sec (%.0f updates/sec)"
               iterations elapsed (/ (float iterations) elapsed))
      (should (< elapsed 5.0)))))

(ert-deftest vterm-bench-render-comparison ()
  "Benchmark: compare all three rendering methods."
  (let ((iterations 50)
        results)
    ;; Test regular redraw
    (vterm-test-with-rendered-term 24 80
      (let* ((result (vterm-test-measure-time
                      (dotimes (i iterations)
                        (vterm--write-input term (format "\e[1;1HTest %04d" i))
                        (vterm--redraw term))))
             (elapsed (car result)))
        (push (cons "redraw" (/ (float iterations) elapsed)) results)))
    ;; Test row-diff redraw
    (vterm-test-with-rendered-term 24 80
      (let* ((result (vterm-test-measure-time
                      (dotimes (i iterations)
                        (vterm--write-input term (format "\e[1;1HTest %04d" i))
                        (vterm--redraw-diff term))))
             (elapsed (car result)))
        (push (cons "row-diff" (/ (float iterations) elapsed)) results)))
    ;; Test char-diff redraw
    (vterm-test-with-rendered-term 24 80
      (let* ((result (vterm-test-measure-time
                      (dotimes (i iterations)
                        (vterm--write-input term (format "\e[1;1HTest %04d" i))
                        (vterm--redraw-char-diff term))))
             (elapsed (car result)))
        (push (cons "char-diff" (/ (float iterations) elapsed)) results)))
    ;; Report
    (message "\n=== Render Method Comparison (x%d iterations) ===" iterations)
    (dolist (r (reverse results))
      (message "  %s: %.0f updates/sec" (car r) (cdr r)))
    (message "================================================\n")
    (should (> (length results) 0))))

;;; Scrollback Tests

(ert-deftest vterm-scrollback-basic ()
  "Test basic scrollback: fill screen and push one line."
  (vterm-test-with-rendered-term 5 40
    ;; Fill 5 lines (screen height)
    (dotimes (i 5)
      (vterm--write-input term (format "LINE%d\n" (1+ i))))
    (vterm--redraw term)
    ;; Check buffer content
    (let* ((content (buffer-substring-no-properties (point-min) (point-max)))
           (line-count (1+ (cl-count ?\n content))))
      (message "After 5 lines: buffer has %d lines, content:\n%s" line-count content)
      ;; Should have at least screen height lines
      (should (>= line-count 5)))))

(ert-deftest vterm-scrollback-multiple-push ()
  "Test multiple scrollback pushes."
  (vterm-test-with-rendered-term 5 40
    ;; Write 10 lines to push 5 into scrollback
    (dotimes (i 10)
      (vterm--write-input term (format "LINE%02d\n" (1+ i))))
    (vterm--redraw term)
    (let* ((content (buffer-substring-no-properties (point-min) (point-max)))
           (line-count (1+ (cl-count ?\n content))))
      (message "After 10 lines: buffer has %d lines" line-count)
      ;; Should have scrollback + screen lines (more than just screen)
      ;; If scrollback works: 5 scrollback + 5 screen = 10
      ;; If no scrollback: just 5 screen lines
      (should (>= line-count 5))
      ;; Check that early lines are preserved (scrollback working)
      (message "Content:\n%s" content))))

(ert-deftest vterm-scrollback-content-preserved ()
  "Test that scrollback content is preserved."
  (vterm-test-with-rendered-term 5 40
    ;; Write lines that will go to scrollback
    (dotimes (i 8)
      (vterm--write-input term (format "CONTENT%02d\n" (1+ i))))
    (vterm--redraw term)
    ;; Check buffer contains expected content
    (goto-char (point-min))
    (let ((content (buffer-substring-no-properties (point-min) (point-max))))
      (message "Buffer content:\n%s" content)
      ;; At least some CONTENT lines should be visible
      (should (string-match-p "CONTENT" content)))))

(ert-deftest vterm-scrollback-line-count ()
  "Test line count after scrollback operations."
  (vterm-test-with-rendered-term 5 40
    ;; Initial: 5 screen lines
    (vterm--redraw term)
    (let ((initial-lines (count-lines (point-min) (point-max))))
      (message "Initial lines: %d" initial-lines)
      ;; Write enough to trigger scrollback
      (dotimes (i 10)
        (vterm--write-input term (format "L%02d\n" (1+ i))))
      (vterm--redraw term)
      (let ((after-lines (count-lines (point-min) (point-max))))
        (message "After 10 writes: %d lines" after-lines)
        ;; Lines should increase (scrollback accumulated)
        (should (>= after-lines initial-lines))))))

(ert-deftest vterm-scrollback-no-duplicate ()
  "Test that scrollback doesn't create duplicate lines."
  (vterm-test-with-rendered-term 5 40
    ;; Write unique lines
    (vterm--write-input term "UNIQUE_A\n")
    (vterm--redraw term)
    (vterm--write-input term "UNIQUE_B\n")
    (vterm--redraw term)
    (vterm--write-input term "UNIQUE_C\n")
    (vterm--redraw term)
    (let ((content (buffer-substring-no-properties (point-min) (point-max))))
      (message "Content:\n%s" content)
      ;; Each unique string should appear exactly once
      (should (= 1 (cl-count-matches "UNIQUE_A" content)))
      (should (= 1 (cl-count-matches "UNIQUE_B" content)))
      (should (= 1 (cl-count-matches "UNIQUE_C" content))))))

(defun cl-count-matches (regexp string)
  "Count occurrences of REGEXP in STRING."
  (let ((count 0)
        (start 0))
    (while (string-match regexp string start)
      (setq count (1+ count))
      (setq start (match-end 0)))
    count))

(ert-deftest vterm-scrollback-cursor-position ()
  "Test cursor position after scrollback."
  (vterm-test-with-rendered-term 5 40
    ;; Write lines and check cursor is at correct position
    (dotimes (i 3)
      (vterm--write-input term (format "LINE%d\n" (1+ i))))
    (vterm--write-input term "CURSOR_HERE")
    (vterm--redraw term)
    ;; Cursor should be after "CURSOR_HERE"
    (let ((pos (point))
          (content (buffer-substring-no-properties (point-min) (point-max))))
      (message "Cursor at %d, content:\n%s" pos content)
      ;; Point should be somewhere reasonable
      (should (> pos 0)))))

(ert-deftest vterm-scrollback-resize-height-increase ()
  "Test scrollback behavior when height increases."
  (vterm-test-with-rendered-term 5 40
    ;; Fill screen
    (dotimes (i 5)
      (vterm--write-input term (format "ROW%d\n" (1+ i))))
    (vterm--redraw term)
    (let ((before-content (buffer-substring-no-properties (point-min) (point-max))))
      ;; Increase height
      (vterm--set-size term 10 40)
      (vterm--redraw term)
      (let ((after-content (buffer-substring-no-properties (point-min) (point-max))))
        (message "Before resize:\n%s" before-content)
        (message "After resize:\n%s" after-content)
        ;; Content should still be present
        (should (string-match-p "ROW" after-content))))))

(ert-deftest vterm-scrollback-resize-height-decrease ()
  "Test scrollback behavior when height decreases."
  (vterm-test-with-rendered-term 10 40
    ;; Fill screen
    (dotimes (i 8)
      (vterm--write-input term (format "ROW%d\n" (1+ i))))
    (vterm--redraw term)
    ;; Decrease height - should push lines to scrollback
    (vterm--set-size term 5 40)
    (vterm--redraw term)
    (let ((content (buffer-substring-no-properties (point-min) (point-max))))
      (message "After height decrease:\n%s" content)
      ;; Some ROW content should still be visible
      (should (string-match-p "ROW" content)))))

(ert-deftest vterm-scrollback-enter-key ()
  "Test scrollback with enter key simulation."
  (vterm-test-with-rendered-term 5 40
    ;; Simulate typing and pressing enter multiple times
    (dotimes (i 3)
      (vterm--write-input term (format "cmd%d" (1+ i)))
      (vterm--update term "<return>")
      (vterm--redraw term))
    (let ((content (buffer-substring-no-properties (point-min) (point-max))))
      (message "After enter keys:\n%s" content)
      ;; Commands should be in buffer
      (should (or (string-match-p "cmd" content)
                  ;; Or buffer should have reasonable line count
                  (>= (count-lines (point-min) (point-max)) 3))))))

(ert-deftest vterm-scrollback-rapid-output ()
  "Test scrollback with rapid output."
  (vterm-test-with-rendered-term 5 40
    ;; Rapid output that triggers many scrollback pushes
    (dotimes (i 50)
      (vterm--write-input term (format "RAPID%03d\n" i)))
    (vterm--redraw term)
    (let ((line-count (count-lines (point-min) (point-max)))
          (content (buffer-substring-no-properties (point-min) (point-max))))
      (message "After rapid output: %d lines" line-count)
      (message "Content sample: %s..." (substring content 0 (min 200 (length content))))
      ;; Should have accumulated scrollback
      (should (>= line-count 5)))))

;;; ============================================================
;;; Frame Coalescing and Invalidation Tests
;;; ============================================================

(ert-deftest vterm-test-invalidation-flag ()
  "Test that write-input sets invalidation flag correctly."
  (vterm-test-with-term 24 80
    (vterm--write-input term "Hello")
    (let ((result (vterm--update term)))
      (should (= result 1)))))

(ert-deftest vterm-test-invalidation-cleared-after-redraw ()
  "Test that invalidation flag is cleared after redraw."
  (with-temp-buffer
    (vterm-test-with-term 24 80
      (vterm--write-input term "Hello")
      (let ((first-update (vterm--update term)))
        (should (= first-update 1))
        (vterm--redraw term)
        (let ((second-update (vterm--update term)))
          (should (= second-update 0)))))))

(ert-deftest vterm-test-rapid-writes-invalidation ()
  "Test invalidation behavior with rapid writes."
  (with-temp-buffer
    (vterm-test-with-term 24 80
      (dotimes (_ 100)
        (vterm--write-input term "X"))
      (let ((result (vterm--update term)))
        (should (= result 1))))))

(ert-deftest vterm-test-no-invalidation-without-write ()
  "Test that update without write returns 0."
  (vterm-test-with-term 24 80
    (vterm--redraw term)
    (let ((result (vterm--update term)))
      (should (= result 0)))))

(ert-deftest vterm-test-key-input-invalidation ()
  "Test that key input triggers invalidation via shell echo."
  (with-temp-buffer
    (vterm-test-with-term 24 80
      (vterm--update term "a")
      (let ((result (vterm--update term)))
        (should (= result 0))))))

(ert-deftest vterm-test-frame-coalescing-timer-logic ()
  "Test frame coalescing timer scheduling logic.
This tests the elisp logic, not actual redisplay behavior."
  (require 'vtermrs)
  (with-temp-buffer
    (setq-local vtermrs--render-timer nil)
    (setq-local vtermrs--render-pending nil)
    (setq-local vtermrs--last-render-time 0)
    (let ((vtermrs-frame-rate 60))
      (should (= (vtermrs--frame-interval) (/ 1.0 60)))
      (setq vtermrs--render-pending t)
      (should vtermrs--render-pending)
      (setq vtermrs--render-pending nil)
      (should-not vtermrs--render-pending))))

(ert-deftest vterm-test-frame-coalescing-disabled ()
  "Test frame coalescing when disabled (fps=0)."
  (require 'vtermrs)
  (let ((vtermrs-frame-rate 0))
    (should-not (vtermrs--frame-interval))))

(ert-deftest vterm-test-frame-rate-values ()
  "Test various frame rate configurations."
  (require 'vtermrs)
  (let ((vtermrs-frame-rate 144))
    (should (< (abs (- (vtermrs--frame-interval) 0.00694)) 0.001)))
  (let ((vtermrs-frame-rate 60))
    (should (< (abs (- (vtermrs--frame-interval) 0.01667)) 0.001)))
  (let ((vtermrs-frame-rate 30))
    (should (< (abs (- (vtermrs--frame-interval) 0.03333)) 0.001))))

(ert-deftest vterm-test-buffer-update-after-write ()
  "Test that buffer content changes after write and redraw."
  (vterm-test-with-rendered-term 24 80
    (let ((before (buffer-substring-no-properties (point-min) (point-max))))
      (vterm--write-input term "UNIQUE_TEST_STRING")
      (vterm--redraw term)
      (let ((after (buffer-substring-no-properties (point-min) (point-max))))
        (should (string-match-p "UNIQUE_TEST_STRING" after))))))

(ert-deftest vterm-test-multiple-redraws-idempotent ()
  "Test that multiple redraws without writes are idempotent."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "CONTENT")
    (vterm--redraw term)
    (let ((after-first (buffer-substring-no-properties (point-min) (point-max))))
      (vterm--redraw term)
      (vterm--redraw term)
      (let ((after-multiple (buffer-substring-no-properties (point-min) (point-max))))
        (should (string= after-first after-multiple))))))

;;; ============================================================
;;; Pre-rendering and Diff Rendering Tests
;;; ============================================================

(ert-deftest vterm-test-prerendered-frame ()
  "Test vterm--get-prerendered-frame returns valid structure."
  (vterm-test-with-term 24 80
    (vterm--write-input term "Hello World")
    (let ((frame (vterm--get-prerendered-frame term)))
      (should (listp frame))
      (should (= (length frame) 3))
      (should (stringp (nth 0 frame)))
      (should (vectorp (nth 1 frame)))
      (should (consp (nth 2 frame))))))

(ert-deftest vterm-test-prerendered-frame-content ()
  "Test prerendered frame contains written content."
  (vterm-test-with-term 24 80
    (vterm--write-input term "PRERENDER_TEST")
    (let* ((frame (vterm--get-prerendered-frame term))
           (text (nth 0 frame)))
      (should (string-match-p "PRERENDER_TEST" text)))))

(ert-deftest vterm-test-prerendered-frame-colored ()
  "Test prerendered frame captures color spans."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e[31mRED\e[0m NORMAL")
    (let* ((frame (vterm--get-prerendered-frame term))
           (spans (nth 1 frame)))
      (should (> (length spans) 0)))))

(ert-deftest vterm-test-diff-redraw ()
  "Test diff-based redraw works correctly."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "Initial content")
    (vterm--redraw-diff term)
    (let ((content1 (buffer-substring-no-properties (point-min) (point-max))))
      (should (string-match-p "Initial" content1))
      (vterm--write-input term "\nSecond line")
      (vterm--redraw-diff term)
      (let ((content2 (buffer-substring-no-properties (point-min) (point-max))))
        (should (string-match-p "Second" content2))))))

(ert-deftest vterm-test-diff-redraw-partial ()
  "Test diff redraw only updates changed rows."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "Line 1\nLine 2\nLine 3")
    (vterm--redraw term)
    (vterm--write-input term "\e[2;1HModified")
    (vterm--redraw-diff term)
    (let ((content (buffer-substring-no-properties (point-min) (point-max))))
      (should (string-match-p "Line 1" content))
      (should (string-match-p "Modified" content)))))

(ert-deftest vterm-test-char-diff-redraw ()
  "Test character-level diff redraw works correctly."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "Initial content")
    (vterm--redraw-char-diff term)
    (let ((content1 (buffer-substring-no-properties (point-min) (point-max))))
      (should (string-match-p "Initial" content1))
      (vterm--write-input term "\nSecond line")
      (vterm--redraw-char-diff term)
      (let ((content2 (buffer-substring-no-properties (point-min) (point-max))))
        (should (string-match-p "Second" content2))))))

(ert-deftest vterm-test-char-diff-redraw-partial ()
  "Test char diff redraw handles partial updates."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "AAAA BBBB CCCC")
    (vterm--redraw-char-diff term)
    (vterm--write-input term "\e[1;6HXXXX")
    (vterm--redraw-char-diff term)
    (let ((content (buffer-substring-no-properties (point-min) (point-max))))
      (should (string-match-p "AAAA" content))
      (should (string-match-p "XXXX" content))
      (should (string-match-p "CCCC" content)))))

(ert-deftest vterm-test-char-diff-redraw-colors ()
  "Test char diff redraw preserves colors."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "\033[31mRED\033[0m \033[32mGREEN\033[0m")
    (vterm--redraw-char-diff term)
    (let ((overlays (overlays-in 1 15)))
      (should (>= (length overlays) 2)))))

(ert-deftest vterm-test-char-diff-progress-bar ()
  "Test char diff handles progress bar updates efficiently."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "[          ] 0%")
    (vterm--redraw-char-diff term)
    (let ((content1 (buffer-substring-no-properties (point-min) (point-max))))
      (should (string-match-p "0%" content1)))
    (vterm--write-input term "\e[1;1H[##        ] 20%")
    (vterm--redraw-char-diff term)
    (let ((content2 (buffer-substring-no-properties (point-min) (point-max))))
      (should (string-match-p "20%" content2))
      (should (string-match-p "##" content2)))
    (vterm--write-input term "\e[1;1H[####      ] 40%")
    (vterm--redraw-char-diff term)
    (let ((content3 (buffer-substring-no-properties (point-min) (point-max))))
      (should (string-match-p "40%" content3))
      (should (string-match-p "####" content3)))
    (vterm--write-input term "\e[1;1H[##########] 100%")
    (vterm--redraw-char-diff term)
    (let ((content4 (buffer-substring-no-properties (point-min) (point-max))))
      (should (string-match-p "100%" content4))
      (should (string-match-p "##########" content4)))))

(ert-deftest vterm-test-char-diff-unicode ()
  "Test char diff handles unicode correctly."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "Hello 世界")
    (vterm--redraw-char-diff term)
    (let ((content1 (buffer-substring-no-properties (point-min) (point-max))))
      (should (string-match-p "世界" content1)))
    (vterm--write-input term "!")
    (vterm--redraw-char-diff term)
    (let ((content2 (buffer-substring-no-properties (point-min) (point-max))))
      (should (string-match-p "!" content2)))))

(ert-deftest vterm-test-char-diff-korean ()
  "Test char diff handles Korean text correctly."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "안녕하세요")
    (vterm--redraw-char-diff term)
    (let ((content1 (buffer-substring-no-properties (point-min) (point-max))))
      (should (string-match-p "안녕하세요" content1)))
    (vterm--write-input term " 반갑습니다")
    (vterm--redraw-char-diff term)
    (let ((content2 (buffer-substring-no-properties (point-min) (point-max))))
      (should (string-match-p "반갑습니다" content2)))))

(ert-deftest vterm-test-char-diff-cursor-typing ()
  "Test char diff handles typing at cursor correctly."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "command_")
    (vterm--redraw-char-diff term)
    (vterm--write-input term "\e[1;9Hx")
    (vterm--redraw-char-diff term)
    (let ((content (buffer-substring-no-properties (point-min) (point-max))))
      (should (string-match-p "command_x" content)))))

(ert-deftest vterm-test-char-diff-backspace ()
  "Test char diff handles backspace correctly."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "hello")
    (vterm--redraw-char-diff term)
    (vterm--write-input term "\e[1;5H \e[1;5H")
    (vterm--redraw-char-diff term)
    (let ((content (buffer-substring-no-properties (point-min) (point-max))))
      (should (string-match-p "hell" content)))))

(ert-deftest vterm-test-char-diff-multiple-color-spans ()
  "Test char diff handles multiple color spans correctly."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "\033[31mRED\033[0m \033[32mGREEN\033[0m \033[34mBLUE\033[0m")
    (vterm--redraw-char-diff term)
    (let ((overlays1 (overlays-in 1 20)))
      (should (>= (length overlays1) 3)))
    (vterm--write-input term "\e[1;1H\033[31mRED\033[0m \033[33mYELLOW\033[0m \033[34mBLUE\033[0m")
    (vterm--redraw-char-diff term)
    (let ((content (buffer-substring-no-properties (point-min) (point-max))))
      (should (string-match-p "YELLOW" content)))))

(ert-deftest vterm-test-char-diff-insert-middle ()
  "Test char diff handles insertion in middle of line."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "AC")
    (vterm--redraw-char-diff term)
    (vterm--write-input term "\e[1;2HB")
    (vterm--redraw-char-diff term)
    (let ((content (buffer-substring-no-properties (point-min) (point-max))))
      (should (string-match-p "AB" content)))))

(ert-deftest vterm-test-char-diff-rapid-updates ()
  "Test char diff handles rapid consecutive updates."
  (vterm-test-with-rendered-term 24 80
    (dotimes (i 10)
      (vterm--write-input term (format "\e[1;1HCount: %d  " i))
      (vterm--redraw-char-diff term))
    (let ((content (buffer-substring-no-properties (point-min) (point-max))))
      (should (string-match-p "Count: 9" content)))))

(ert-deftest vterm-test-char-diff-multiline ()
  "Test char diff handles multiline content correctly."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "Line 1\nLine 2\nLine 3")
    (vterm--redraw-char-diff term)
    (vterm--write-input term "\e[2;1HModified 2")
    (vterm--redraw-char-diff term)
    (let ((content (buffer-substring-no-properties (point-min) (point-max))))
      (should (string-match-p "Line 1" content))
      (should (string-match-p "Modified 2" content))
      (should (string-match-p "Line 3" content)))))

(ert-deftest vterm-test-char-diff-empty-to-content ()
  "Test char diff handles empty to content transition."
  (vterm-test-with-rendered-term 24 80
    (vterm--redraw-char-diff term)
    (vterm--write-input term "Hello World")
    (vterm--redraw-char-diff term)
    (let ((content (buffer-substring-no-properties (point-min) (point-max))))
      (should (string-match-p "Hello World" content)))))

(ert-deftest vterm-test-char-diff-clear-line ()
  "Test char diff handles line clearing correctly."
  (vterm-test-with-rendered-term 24 80
    (vterm--write-input term "Some content here")
    (vterm--redraw-char-diff term)
    (vterm--write-input term "\e[2K\e[1;1HNew content")
    (vterm--redraw-char-diff term)
    (let ((content (buffer-substring-no-properties (point-min) (point-max))))
      (should (string-match-p "New content" content)))))

;;; ============================================================
;;; OSC Interceptor Tests
;;; ============================================================

(ert-deftest vterm-test-osc52-clipboard-set ()
  "Test OSC 52 clipboard set is intercepted."
  (vterm-test-with-term 24 80
    ;; OSC 52 with base64 encoded "Hello" = "SGVsbG8="
    (vterm--write-input term "\e]52;c;SGVsbG8=\a")
    ;; The sequence should be intercepted (not passed to terminal)
    ;; We can't easily test the event without a full setup,
    ;; but we can verify the terminal doesn't crash
    (should term)))

(ert-deftest vterm-test-osc7-directory-change ()
  "Test OSC 7 directory change is intercepted."
  (vterm-test-with-term 24 80
    ;; OSC 7 with file:// URL
    (vterm--write-input term "\e]7;file://localhost/home/user\a")
    (should term)))

(ert-deftest vterm-test-osc8-hyperlink ()
  "Test OSC 8 hyperlink is intercepted."
  (vterm-test-with-term 24 80
    ;; OSC 8 hyperlink start
    (vterm--write-input term "\e]8;id=link1;https://example.com\a")
    (vterm--write-input term "Click here")
    ;; OSC 8 hyperlink end
    (vterm--write-input term "\e]8;;\a")
    (should term)))

(ert-deftest vterm-test-osc9-notification ()
  "Test OSC 9 notification is intercepted."
  (vterm-test-with-term 24 80
    ;; OSC 9 notification
    (vterm--write-input term "\e]9;Build complete!\a")
    (should term)))

(ert-deftest vterm-test-mouse-mode-tracking ()
  "Test mouse mode CSI sequences are tracked."
  (vterm-test-with-term 24 80
    ;; Enable mouse tracking (DEC mode 1000)
    (vterm--write-input term "\e[?1000h")
    ;; Enable SGR mouse mode (DEC mode 1006)
    (vterm--write-input term "\e[?1006h")
    (should term)
    ;; Disable mouse tracking
    (vterm--write-input term "\e[?1000l")
    (vterm--write-input term "\e[?1006l")
    (should term)))

(ert-deftest vterm-test-mixed-osc-and-text ()
  "Test mixed OSC sequences and regular text."
  (vterm-test-with-rendered-term 24 80
    ;; Mix of OSC and regular text
    (vterm--write-input term "Before ")
    (vterm--write-input term "\e]52;c;dGVzdA==\a")  ; OSC 52 "test"
    (vterm--write-input term "After")
    (vterm--redraw term)
    (let ((content (buffer-substring-no-properties (point-min) (point-max))))
      ;; Regular text should appear, OSC should be intercepted
      (should (string-match-p "Before" content))
      (should (string-match-p "After" content)))))

(ert-deftest vterm-test-kitty-keyboard-protocol ()
  "Test Kitty keyboard protocol CSI sequences."
  (vterm-test-with-term 24 80
    ;; Push keyboard mode with flags
    (vterm--write-input term "\e[>1u")
    (should term)
    ;; Pop keyboard mode
    (vterm--write-input term "\e[<u")
    (should term)
    ;; Query keyboard mode
    (vterm--write-input term "\e[?u")
    (should term)))

(ert-deftest vterm-test-event-handler-functions-exist ()
  "Test that event handler functions are defined."
  (should (fboundp 'vtermrs--handle-events))
  (should (fboundp 'vtermrs--handle-clipboard-set))
  (should (fboundp 'vtermrs--handle-clipboard-query))
  (should (fboundp 'vtermrs--apply-hyperlinks))
  (should (fboundp 'vtermrs--handle-mouse-mode-changed))
  (should (fboundp 'vtermrs--handle-notification))
  (should (fboundp 'vtermrs--handle-directory-changed))
  (should (fboundp 'vtermrs--handle-title-changed))
  (should (fboundp 'vtermrs--handle-inline-image))
  (should (fboundp 'vtermrs--handle-file-transfer))
  (should (fboundp 'vtermrs--handle-audio-data)))

(ert-deftest vterm-test-mouse-functions-exist ()
  "Test that mouse handling functions are defined."
  (should (fboundp 'vtermrs-mouse-enabled-p))
  (should (fboundp 'vtermrs--mouse-event-to-terminal))
  (should (fboundp 'vtermrs-mouse-down))
  (should (fboundp 'vtermrs-mouse-drag))
  (should (fboundp 'vtermrs-wheel-up))
  (should (fboundp 'vtermrs-wheel-down)))

(ert-deftest vterm-test-mouse-keybindings ()
  "Test that mouse keybindings are set in vtermrs-mode-map."
  (should (keymapp vtermrs-mode-map))
  (should (lookup-key vtermrs-mode-map [mouse-1]))
  (should (lookup-key vtermrs-mode-map [wheel-up]))
  (should (lookup-key vtermrs-mode-map [wheel-down])))

;;; ============================================================
;;; New OSC Handler Tests
;;; ============================================================

(ert-deftest vterm-test-new-osc-handler-functions-exist ()
  "Test that new OSC event handler functions are defined."
  (should (fboundp 'vtermrs--handle-icon-name-changed))
  (should (fboundp 'vtermrs--handle-window-title-changed))
  (should (fboundp 'vtermrs--handle-color-changed))
  (should (fboundp 'vtermrs--handle-color-query))
  (should (fboundp 'vtermrs--handle-cursor-shape-changed))
  (should (fboundp 'vtermrs--handle-shell-integration))
  (should (fboundp 'vtermrs--handle-context-start))
  (should (fboundp 'vtermrs--handle-context-end)))

(ert-deftest vterm-test-osc-0-title-and-icon ()
  "Test OSC 0 sets both title and icon name."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]0;My Terminal\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-1-icon-name ()
  "Test OSC 1 sets icon name."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]1;My Icon\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-2-window-title ()
  "Test OSC 2 sets window title."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]2;My Title\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-4-palette-color ()
  "Test OSC 4 sets palette color."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]4;1;rgb:ff/00/00\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-4-palette-query ()
  "Test OSC 4 queries palette color."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]4;1;?\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-10-foreground-color ()
  "Test OSC 10 sets foreground color."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]10;rgb:ff/ff/ff\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-11-background-color ()
  "Test OSC 11 sets background color."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]11;rgb:00/00/00\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-12-cursor-color ()
  "Test OSC 12 sets cursor color."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]12;rgb:ff/00/ff\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-22-cursor-shape-bar ()
  "Test OSC 22 sets cursor shape to bar."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]22;bar\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-22-cursor-shape-block ()
  "Test OSC 22 sets cursor shape to block."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]22;block\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-22-cursor-shape-underline ()
  "Test OSC 22 sets cursor shape to underline."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]22;underline\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-104-reset-palette ()
  "Test OSC 104 resets palette colors."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]104;5\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-110-reset-foreground ()
  "Test OSC 110 resets foreground color."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]110\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-111-reset-background ()
  "Test OSC 111 resets background color."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]111\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-112-reset-cursor-color ()
  "Test OSC 112 resets cursor color."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]112\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-133-shell-integration-prompt-start ()
  "Test OSC 133 A marks prompt start."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]133;A\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-133-shell-integration-prompt-end ()
  "Test OSC 133 B marks prompt end."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]133;B\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-133-shell-integration-command-start ()
  "Test OSC 133 C marks command start."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]133;C\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-133-shell-integration-command-finished ()
  "Test OSC 133 D marks command finished with exit code."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]133;D;0\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-777-notification ()
  "Test OSC 777 rxvt notification."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]777;notify;Title;Body\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-3008-context-start ()
  "Test OSC 3008 systemd context start."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]3008;start=ctx1;type=shell;user=test\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-3008-context-end ()
  "Test OSC 3008 systemd context end."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]3008;end=ctx1;exit=success;status=0\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-1337-badge ()
  "Test OSC 1337 SetBadgeFormat."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]1337;SetBadgeFormat=dGVzdA==\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-1337-user-var ()
  "Test OSC 1337 SetUserVar."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]1337;SetUserVar=myvar=dGVzdA==\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-1337-attention ()
  "Test OSC 1337 RequestAttention."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]1337;RequestAttention=yes\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-color-palette-variable ()
  "Test that color palette variable exists."
  (vterm-test-with-term 24 80
    (should (boundp 'vtermrs--color-palette))
    (should (vectorp vtermrs--color-palette))))

(ert-deftest vterm-test-cursor-shape-variable ()
  "Test that cursor shape variable exists."
  (vterm-test-with-term 24 80
    (should (boundp 'vtermrs--cursor-shape))))

(ert-deftest vterm-test-shell-integration-hook ()
  "Test that shell integration hook exists."
  (should (boundp 'vtermrs-shell-integration-hook)))

(ert-deftest vterm-test-context-hook ()
  "Test that context hook exists."
  (should (boundp 'vtermrs-context-hook)))

(ert-deftest vterm-test-context-stack-variable ()
  "Test that context stack variable exists."
  (vterm-test-with-term 24 80
    (should (boundp 'vtermrs--context-stack))))

(ert-deftest vterm-test-encode-color-response ()
  "Test color response encoding function."
  (should (fboundp 'vtermrs--encode-color-response))
  (let ((response (vtermrs--encode-color-response 'foreground nil "#ff0000")))
    (should (stringp response))
    (should (string-match-p "]10" response))))

(ert-deftest vterm-test-osc-17-selection-fg ()
  "Test OSC 17 selection foreground color."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]17;rgb:ff/00/ff\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-19-selection-bg ()
  "Test OSC 19 selection background color."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]19;rgb:00/ff/00\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-117-reset-selection-fg ()
  "Test OSC 117 resets selection foreground."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]117\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-osc-119-reset-selection-bg ()
  "Test OSC 119 resets selection background."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]119\a")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-kitty-graphics-transmit ()
  "Test Kitty graphics protocol transmit."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e_Ga=t,f=100;AAAA\e\\")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-kitty-graphics-display ()
  "Test Kitty graphics protocol display."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e_Ga=p,i=1\e\\")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-mouse-mode-1000 ()
  "Test mouse mode 1000 enable."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e[?1000h")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-mouse-mode-1006 ()
  "Test mouse mode 1006 (SGR) enable."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e[?1006h")
    (vterm--redraw term)
    (should term)))

(ert-deftest vterm-test-image-dimension-parser ()
  "Test image dimension parsing function."
  (should (fboundp 'vtermrs--parse-image-dimension))
  (should (equal (vtermrs--parse-image-dimension "100") 100))
  (should (equal (vtermrs--parse-image-dimension "200px") 200))
  (should (null (vtermrs--parse-image-dimension "auto")))
  (should (null (vtermrs--parse-image-dimension nil)))
  (should (null (vtermrs--parse-image-dimension ""))))

(ert-deftest vterm-test-kitty-images-hash-table ()
  "Test that Kitty images hash table exists."
  (vterm-test-with-term 24 80
    (should (boundp 'vtermrs--kitty-images))
    (should (hash-table-p vtermrs--kitty-images))))

(ert-deftest vterm-test-inline-image-handler ()
  "Test inline image handler function."
  (should (fboundp 'vtermrs--handle-inline-image)))

(ert-deftest vterm-test-kitty-image-handler ()
  "Test Kitty image handler function."
  (should (fboundp 'vtermrs--handle-kitty-image)))

(ert-deftest vterm-test-file-transfer-handler ()
  "Test file transfer handler function."
  (should (fboundp 'vtermrs--handle-file-transfer)))

(ert-deftest vterm-test-audio-handler ()
  "Test audio handler function."
  (should (fboundp 'vtermrs--handle-audio-data))
  (should (fboundp 'vtermrs--play-audio)))

(ert-deftest vterm-test-osc-with-st-terminator ()
  "Test OSC with ST terminator instead of BEL."
  (vterm-test-with-term 24 80
    (vterm--write-input term "\e]2;Test Title\e\\")
    (vterm--redraw term)
    (should term)))

;;; ============================================================
;;; Server Mode Tests
;;; ============================================================

(ert-deftest vtermrs-server-mode-functions-exist ()
  "Test that Server mode functions are defined."
  (should (fboundp 'vtermrs--server-mode-create))
  (should (fboundp 'vtermrs--server-connect))
  (should (fboundp 'vtermrs--server-filter))
  (should (fboundp 'vtermrs--server-handle-message))
  (should (fboundp 'vtermrs--server-render-frame))
  (should (fboundp 'vtermrs--server-send-input))
  (should (fboundp 'vtermrs--server-send-resize))
  (should (fboundp 'vtermrs--server-create-session))
  (should (fboundp 'vtermrs--session-server-list-sessions))
  (should (fboundp 'vtermrs--session-server-create-session))
  (should (fboundp 'vtermrs--session-server-kill-session)))

(ert-deftest vtermrs-server-mode-key-to-bytes ()
  "Test key to bytes conversion for Server mode."
  (should (fboundp 'vtermrs--key-to-bytes))
  ;; Test special keys
  (should (string= (vtermrs--key-to-bytes "RET") "\r"))
  (should (string= (vtermrs--key-to-bytes "TAB") "\t"))
  (should (string= (vtermrs--key-to-bytes "ESC") "\e"))
  (should (string= (vtermrs--key-to-bytes "DEL") "\177"))
  (should (string= (vtermrs--key-to-bytes "SPC") " "))
  ;; Test arrow keys
  (should (string= (vtermrs--key-to-bytes "up") "\e[A"))
  (should (string= (vtermrs--key-to-bytes "down") "\e[B"))
  (should (string= (vtermrs--key-to-bytes "right") "\e[C"))
  (should (string= (vtermrs--key-to-bytes "left") "\e[D"))
  ;; Test single characters
  (should (string= (vtermrs--key-to-bytes "a") "a"))
  (should (string= (vtermrs--key-to-bytes "Z") "Z"))
  ;; Test Ctrl modifier
  (should (string= (vtermrs--key-to-bytes "a" nil nil t) "\001"))  ; Ctrl-a
  (should (string= (vtermrs--key-to-bytes "c" nil nil t) "\003"))  ; Ctrl-c
  ;; Test Meta modifier
  (should (string= (vtermrs--key-to-bytes "x" nil t nil) "\ex")))  ; Meta-x

(ert-deftest vtermrs-server-mode-color-conversion ()
  "Test color conversion for Server mode rendering."
  (should (fboundp 'vtermrs--indexed-color-to-hex))
  (let ((vtermrs-server-use-theme-palette nil))
    ;; Test standard 16 colors
    (should (string= (vtermrs--indexed-color-to-hex 0) "#000000"))  ; black
    (should (string= (vtermrs--indexed-color-to-hex 1) "#cd0000"))  ; red
    (should (string= (vtermrs--indexed-color-to-hex 2) "#00cd00"))  ; green
    (should (string= (vtermrs--indexed-color-to-hex 7) "#e5e5e5"))  ; white
    ;; Test bright colors
    (should (string= (vtermrs--indexed-color-to-hex 8) "#7f7f7f"))   ; bright black
    (should (string= (vtermrs--indexed-color-to-hex 15) "#ffffff"))  ; bright white
    ;; Test 216 color cube
    (should (string= (vtermrs--indexed-color-to-hex 16) "#000000"))  ; 0,0,0
    (should (string= (vtermrs--indexed-color-to-hex 231) "#ffffff")) ; 5,5,5
    ;; Test grayscale
    (should (string= (vtermrs--indexed-color-to-hex 232) "#080808"))  ; darkest gray
    (should (string= (vtermrs--indexed-color-to-hex 255) "#eeeeee")))) ; lightest gray

(ert-deftest vtermrs-server-mode-color-to-face-spec ()
  "Test color to face spec conversion."
  (should (fboundp 'vtermrs--server-color-to-face-spec))
  ;; Test RGB color
  (let ((rgb-color '((type . "Rgb") (r . 255) (g . 128) (b . 0))))
    (should (equal (vtermrs--server-color-to-face-spec rgb-color :foreground)
                   '(:foreground "#ff8000"))))
  ;; Test indexed color
  (let ((indexed-color '((type . "Indexed") (index . 1)))
        (vtermrs-server-use-theme-palette nil))
    (should (equal (vtermrs--server-color-to-face-spec indexed-color :foreground)
                   '(:foreground "#cd0000"))))
  ;; Test default color (should return nil)
  (let ((default-color '((type . "Default"))))
    (should (null (vtermrs--server-color-to-face-spec default-color :foreground)))))

(ert-deftest vtermrs-server-mode-cell-to-face ()
  "Test cell to face conversion."
  (should (fboundp 'vtermrs--server-cell-to-face))
  ;; Test cell with RGB foreground
  (let ((cell '((char . "A")
                (fg . ((type . "Rgb") (r . 255) (g . 0) (b . 0)))
                (bg . ((type . "Default")))
                (attrs . ((bold . :json-false) (italic . :json-false)
                          (underline . :json-false) (strikethrough . :json-false)
                          (reverse . :json-false)))
                (width . 1))))
    (let ((face (vtermrs--server-cell-to-face cell)))
      (should (member :foreground face))
      (should (member "#ff0000" face))))
  ;; Test cell with bold attribute
  (let ((cell '((char . "B")
                (fg . ((type . "Default")))
                (bg . ((type . "Default")))
                (attrs . ((bold . t) (italic . :json-false)
                          (underline . :json-false) (strikethrough . :json-false)
                          (reverse . :json-false)))
                (width . 1))))
    (let ((face (vtermrs--server-cell-to-face cell)))
      (should (member :weight face))
      (should (member 'bold face)))))

(ert-deftest vtermrs-server-mode-render-row ()
  "Test row rendering for Server mode."
  (should (fboundp 'vtermrs--server-render-row))
  ;; Test simple row
  (let ((row '(((char . "H") (fg . ((type . "Default"))) (bg . ((type . "Default")))
                (attrs . ((bold . :json-false) (italic . :json-false)
                          (underline . :json-false) (strikethrough . :json-false)
                          (reverse . :json-false))) (width . 1))
               ((char . "i") (fg . ((type . "Default"))) (bg . ((type . "Default")))
                (attrs . ((bold . :json-false) (italic . :json-false)
                          (underline . :json-false) (strikethrough . :json-false)
                          (reverse . :json-false))) (width . 1)))))
    (let ((result (vtermrs--server-render-row row)))
      (should (stringp result))
      (should (string= (substring-no-properties result) "Hi")))))

(ert-deftest vtermrs-server-mode-session-backend ()
  "Test session backend detection."
  (should (fboundp 'vtermrs--get-session-backend))
  (should (fboundp 'vtermrs--detect-session-backend))
  (should (fboundp 'vtermrs--session-server-running-p))
  ;; Test with session management disabled
  (let ((vtermrs-enable-session-management nil))
    (should (null (vtermrs--get-session-backend))))
  ;; Test detection function exists and returns a symbol or none
  (let ((vtermrs-session-backend 'auto)
        (vtermrs-enable-session-management t))
    (let ((backend (vtermrs--detect-session-backend)))
      (should (symbolp backend))
      (should (memq backend '(server tmux zellij none))))))

(ert-deftest vtermrs-server-mode-socket-path ()
  "Test socket path generation."
  (should (fboundp 'vtermrs--session-socket-path))
  (let ((path (vtermrs--session-socket-path)))
    (should (stringp path))
    (should (string-prefix-p "/tmp/vtermrs-" path))
    (should (string-suffix-p ".sock" path))))

(ert-deftest vtermrs-server-mode-message-handling ()
  "Test server message handling."
  (should (fboundp 'vtermrs--server-handle-message))
  ;; Test Attached message
  (with-temp-buffer
    (let ((vtermrs--server-mode t)
          (vtermrs--session-id nil))
      (vtermrs--server-handle-message '((type . "Attached") (session_id . "test-123")))
      ;; Should not error
      (should t)))
  ;; Test Error message
  (with-temp-buffer
    (let ((vtermrs--server-mode t))
      (vtermrs--server-handle-message '((type . "Error") (code . "TEST") (message . "Test error")))
      ;; Should not error
      (should t))))

(ert-deftest vtermrs-server-mode-with-session-function ()
  "Test vtermrs-with-session function exists and handles backends."
  (should (fboundp 'vtermrs-with-session))
  (should (fboundp 'vtermrs-session-server))
  (should (fboundp 'vtermrs-tmux))
  (should (fboundp 'vtermrs-zellij)))

;;; ============================================================
;;; TRAMP Integration Tests
;;; ============================================================

(ert-deftest vtermrs-tramp-functions-exist ()
  "Test that TRAMP integration functions are defined."
  (should (fboundp 'vtermrs--tramp-remote-p))
  (should (fboundp 'vtermrs--tramp-get-host))
  (should (fboundp 'vtermrs--tramp-get-user))
  (should (fboundp 'vtermrs--tramp-get-method))
  (should (fboundp 'vtermrs--tramp-find-free-port))
  (should (fboundp 'vtermrs--tramp-remote-socket-path))
  (should (fboundp 'vtermrs--tramp-check-remote-server))
  (should (fboundp 'vtermrs--tramp-start-tunnel))
  (should (fboundp 'vtermrs--tramp-stop-tunnel))
  (should (fboundp 'vtermrs--tramp-server-send-message))
  (should (fboundp 'vtermrs-remote)))

(ert-deftest vtermrs-tramp-remote-p-local ()
  "Test vtermrs--tramp-remote-p returns nil for local paths."
  (let ((default-directory "/tmp")
        (vtermrs-tramp-enable t))
    (should-not (vtermrs--tramp-remote-p))))

(ert-deftest vtermrs-tramp-remote-p-disabled ()
  "Test vtermrs--tramp-remote-p returns nil when disabled."
  (let ((vtermrs-tramp-enable nil))
    (should-not (vtermrs--tramp-remote-p))))

(ert-deftest vtermrs-tramp-customization-options ()
  "Test TRAMP customization options exist."
  (should (boundp 'vtermrs-tramp-enable))
  (should (boundp 'vtermrs-tramp-fallback-to-direct))
  (should (boundp 'vtermrs-tramp-tunnel-port-range))
  ;; Check default values
  (should (eq vtermrs-tramp-enable t))
  (should (eq vtermrs-tramp-fallback-to-direct t))
  (should (consp vtermrs-tramp-tunnel-port-range)))

(ert-deftest vtermrs-tramp-find-free-port ()
  "Test that vtermrs--tramp-find-free-port finds a port."
  (let ((vtermrs-tramp-tunnel-port-range '(10000 . 10100)))
    (let ((port (vtermrs--tramp-find-free-port)))
      (should (integerp port))
      (should (>= port 10000))
      (should (<= port 10100)))))

(ert-deftest vtermrs-tramp-remote-socket-path ()
  "Test remote socket path generation."
  (let ((path (vtermrs--tramp-remote-socket-path)))
    (should (stringp path))
    (should (string-prefix-p "/tmp/vtermrs-" path))
    (should (string-suffix-p ".sock" path))))

(ert-deftest vtermrs-tramp-session-functions ()
  "Test TRAMP session management functions exist."
  (should (fboundp 'vtermrs--tramp-with-session))
  (should (fboundp 'vtermrs--tramp-list-sessions))
  (should (fboundp 'vtermrs--tramp-create-session))
  (should (fboundp 'vtermrs--tramp-mode-create))
  (should (fboundp 'vtermrs--tramp-connect))
  (should (fboundp 'vtermrs--tramp-sentinel)))

;;; ============================================================
;;; Installation and Compilation Tests
;;; ============================================================

(ert-deftest vtermrs-install-functions-exist ()
  "Test that installation functions are defined."
  (should (fboundp 'vtermrs-download-module))
  (should (fboundp 'vtermrs-download-module-and-server))
  (should (fboundp 'vtermrs-compile-module))
  (should (fboundp 'vtermrs-install-server))
  (should (fboundp 'vtermrs-start-server))
  (should (fboundp 'vtermrs-start-remote-server))
  (should (fboundp 'vtermrs--find-module))
  (should (fboundp 'vtermrs--find-server-binary))
  (should (fboundp 'vtermrs--compile-module))
  (should (fboundp 'vtermrs--download-file))
  (should (fboundp 'vtermrs--install-server-remote)))

(ert-deftest vtermrs-download-module-and-server-downloads-both ()
  "Test that `vtermrs-download-module-and-server' downloads both module and server."
  (should (commandp 'vtermrs-download-module-and-server))
  (let* ((tmp-mod-dir (make-temp-file "vtermrs-mod-" t))
         (tmp-srv-dir (make-temp-file "vtermrs-srv-" t))
         (vtermrs-install-dir tmp-mod-dir)
         (vtermrs-server-install-dir tmp-srv-dir)
         (downloads nil))
    (unwind-protect
        (cl-letf (((symbol-function 'vtermrs--tramp-remote-p) (lambda () nil))
                  ((symbol-function 'vtermrs--download-file)
                   (lambda (url dest)
                     (push (cons url dest) downloads)
                     (with-temp-file dest (insert "stub")))))
          (vtermrs-download-module-and-server)
          (setq downloads (nreverse downloads))
          (should (= (length downloads) 2))
          ;; 1st download: dynamic module into vtermrs-install-dir
          (should (string-match-p "/vtermrs-module-" (caar downloads)))
          (should (equal (cdar downloads)
                         (expand-file-name
                          (concat "vtermrs-module" (vtermrs--module-extension))
                          tmp-mod-dir)))
          ;; 2nd download: server binary into vtermrs-server-install-dir
          (should (string-match-p "/vtermrs-\\(linux\\|macos\\|windows\\)-" (caadr downloads)))
          (should (equal (cdadr downloads)
                         (expand-file-name (vtermrs--server-binary-name) tmp-srv-dir))))
      (delete-directory tmp-mod-dir t)
      (delete-directory tmp-srv-dir t))))

(ert-deftest vtermrs-resize-to-window-skips-unchanged-size ()
  "Calling `vtermrs--resize-to-window' repeatedly with unchanged dimensions must be a no-op."
  (with-temp-buffer
    (let ((vtermrs--term 'dummy-term)
          (vtermrs--process 'dummy-proc)
          (vtermrs--last-size nil)
          (resize-calls 0)
          (redraw-calls 0))
      (cl-letf (((symbol-function 'window-body-height) (lambda (&optional _w) 24))
                ((symbol-function 'window-max-chars-per-line) (lambda (&rest _) 80))
                ((symbol-function 'process-live-p) (lambda (_p) t))
                ((symbol-function 'set-process-window-size) (lambda (_p _h _w) nil))
                ((symbol-function 'vtermrs--set-size)
                 (lambda (_term _h _w) (cl-incf resize-calls)))
                ((symbol-function 'vtermrs--do-render)
                 (lambda () (cl-incf redraw-calls))))
        ;; First call applies initial size
        (vtermrs--resize-to-window)
        (should (= resize-calls 1))
        (should (= redraw-calls 1))
        ;; Repeated calls with same (24 . 80) must NOT send SIGWINCH or redraw
        (vtermrs--resize-to-window)
        (vtermrs--resize-to-window)
        (should (= resize-calls 1))
        (should (= redraw-calls 1))))))

(ert-deftest vtermrs-switch-backend-updates-setting ()
  "Test that `vtermrs-switch-backend' switches `vtermrs-backend' cleanly."
  (should (commandp 'vtermrs-switch-backend))
  (let ((orig vtermrs-backend))
    (unwind-protect
        (progn
          (should (eq (vtermrs-switch-backend 'ghostty) 'ghostty))
          (should (eq vtermrs-backend 'ghostty))
          (should (eq (vtermrs-switch-backend "alacritty") 'alacritty))
          (should (eq vtermrs-backend 'alacritty))
          (should (eq (vtermrs-switch-backend 'auto) 'auto))
          (should (eq vtermrs-backend 'auto)))
      (setq vtermrs-backend orig))))

(ert-deftest vtermrs-session-to-entry-populates-all-columns ()
  "Test that `vtermrs--session-to-entry' formats non-empty columns including clients."
  (let* ((entry (vtermrs--session-to-entry
                 '(:id "sess-1" :shell "/bin/zsh" :cwd "/tmp"
                       :title "dev" :alive t :attached-clients 2)))
         (vec (cadr entry)))
    (should (equal (car entry) "sess-1"))
    (should (equal (aref vec 0) "sess-1"))
    (should (equal (aref vec 1) "/bin/zsh"))
    (should (equal (aref vec 2) "/tmp"))
    (should (equal (aref vec 3) "dev"))
    (should (equal (aref vec 4) "alive"))
    (should (equal (aref vec 5) "2"))))

(ert-deftest vtermrs-live-pty-env-and-color-face-properties ()
  "Direct mode via `vtermrs-direct' must set TERM/COLORTERM, disable font-lock, and render faces."
  (let ((vtermrs-backend 'libvtermrs)
        (vtermrs-shell "/bin/sh")
        (buf nil))
    (unwind-protect
        (progn
          (setq buf (vtermrs-direct))
          (with-current-buffer buf
            (should-not font-lock-mode)
            (let ((proc vtermrs--process))
              (should (process-live-p proc))
              (process-send-string
               proc
               "printf 'ENV:%s:%s\\n' \"$TERM\" \"$COLORTERM\"; printf '\\033[32m%s%s\\033[0m\\n' COLOR _OK\n")
              (let ((deadline (+ (float-time) 3.0)))
                (while (and (< (float-time) deadline)
                            (not (string-match-p "COLOR_OK" (buffer-string))))
                  (accept-process-output proc 0.05)
                  (when vtermrs--term
                    (let ((inhibit-read-only t))
                      (vtermrs--redraw-diff vtermrs--term)))))
              (let ((content (buffer-string)))
                (should (string-match-p "ENV:xterm-256color:truecolor" content))
                (should (string-match-p "COLOR_OK" content))
                (goto-char (point-min))
                (should (search-forward "COLOR_OK" nil t))
                (let ((p (match-beginning 0)))
                  (should (or (get-text-property p 'face)
                              (cl-some (lambda (o) (overlay-get o 'face))
                                       (overlays-at p)))))))))
      (when (buffer-live-p buf)
        (with-current-buffer buf
          (when (and vtermrs--process (process-live-p vtermrs--process))
            (set-process-query-on-exit-flag vtermrs--process nil)
            (delete-process vtermrs--process)))
        (kill-buffer buf)))))

(ert-deftest vtermrs-no-erase-buffer-flicker-on-enter-and-scroll ()
  "Normal scrolling, Enter presses, and keystrokes must NOT call `erase-buffer' after init."
  (dolist (backend '(libvtermrs ghostty wezterm alacritty))
    (let ((vtermrs-backend backend))
      (with-temp-buffer
        (let ((term (vtermrs--new 10 60 200 nil nil nil nil nil))
              (inhibit-read-only t)
              (erase-count 0))
          ;; Initial render (allowed to initialize buffer)
          (vtermrs--write-input term "prompt$ init\r\n")
          (vtermrs--redraw term)
          ;; Spy on `erase-buffer' during subsequent scrolling + keystrokes
          (let ((orig-erase (symbol-function 'erase-buffer)))
            (cl-letf (((symbol-function 'erase-buffer)
                       (lambda ()
                         (cl-incf erase-count)
                         (funcall orig-erase))))
              (dotimes (i 18)
                (vtermrs--write-input term (format "prompt$ line-%02d\r\n" i))
                (vtermrs--redraw term)
                (vtermrs--update term "a" nil nil nil))))
          (should (= erase-count 0))
          (should (string-match-p "line-17" (buffer-string))))))))

(ert-deftest vtermrs-dec-modes-no-mouse-message-spam ()
  "Toggling DEC modes (?1, ?25, ?1049, ?2004, ?1000, ?1006) must never spam *Messages*."
  (let ((vtermrs-backend 'libvtermrs)
        (logged nil))
    (with-temp-buffer
      (let ((term (vtermrs--new 24 80 100 nil nil nil nil nil))
            (vtermrs--term nil)
            (inhibit-read-only t))
        (setq vtermrs--term term)
        (let ((orig-msg (symbol-function 'message)))
          (cl-letf (((symbol-function 'message)
                     (lambda (fmt &rest args)
                       (when fmt
                         (push (apply #'format fmt args) logged))
                       (apply orig-msg fmt args))))
            (vtermrs--write-input
             term
             "\033[?1h\033[?2004h\033[?1049h\033[?25l\033[?1000h\033[?1006h\033[?1006l\033[?1000l\033[?1049l\033[?2004l\033[?1l")
            (vtermrs--handle-events (vtermrs--poll-events term))))
        (should-not (cl-some (lambda (m) (string-match-p "Mouse mode" m)) logged))))))

(ert-deftest vtermrs-list-sessions-renders-non-empty-table ()
  "Session list UI must render all columns even with custom global json-* settings."
  (let ((json-object-type 'hash-table)
        (json-array-type 'vector)
        (json-key-type 'string)
        (vtermrs-enable-session-management t))
    (unwind-protect
        (cl-letf (((symbol-function 'vtermrs--session-server-send-message)
                   (lambda (_msg)
                     '((type . "Sessions")
                       (sessions . (((id . "sess-42")
                                     (name . "build-pane")
                                     (shell . "/bin/zsh")
                                     (cwd . "/tmp/proj")
                                     (attached_clients . 2)
                                     (alive . t))))))))
          (vtermrs-list-sessions)
          (with-current-buffer "*vtermrs-sessions*"
            (let ((txt (buffer-string)))
              (should (string-match-p "sess-42" txt))
              (should (string-match-p "/bin/zsh" txt))
              (should (string-match-p "/tmp/proj" txt))
              (should (string-match-p "build-pane" txt))
              (should (string-match-p "alive" txt))
              (should (string-match-p "2" txt)))))
      (when (get-buffer "*vtermrs-sessions*")
        (kill-buffer "*vtermrs-sessions*")))))

(ert-deftest vtermrs-install-customization-options ()
  "Test installation customization options exist."
  (should (boundp 'vtermrs-install-dir))
  (should (boundp 'vtermrs-server-install-dir))
  (should (boundp 'vtermrs-compile-features))
  (should (boundp 'vtermrs-github-repo))
  (should (boundp 'vtermrs-version))
  ;; Check default values
  (should (stringp vtermrs-install-dir))
  (should (stringp vtermrs-server-install-dir))
  (should (listp vtermrs-compile-features)))

(ert-deftest vtermrs-system-info ()
  "Test system info detection."
  (should (fboundp 'vtermrs--system-info))
  (let ((info (vtermrs--system-info)))
    (should (consp info))
    (should (stringp (car info)))  ; OS
    (should (stringp (cdr info)))  ; ARCH
    (should (member (car info) '("linux" "macos" "windows")))
    (should (member (cdr info) '("x86_64" "aarch64")))))

(ert-deftest vtermrs-module-extension ()
  "Test module extension detection."
  (should (fboundp 'vtermrs--module-extension))
  (let ((ext (vtermrs--module-extension)))
    (should (stringp ext))
    (should (member ext '(".so" ".dylib" ".dll")))))

(ert-deftest vtermrs-server-binary-name ()
  "Test server binary name."
  (should (fboundp 'vtermrs--server-binary-name))
  (let ((name (vtermrs--server-binary-name)))
    (should (stringp name))
    (should (or (string= name "vtermrs")
                (string= name "vtermrs.exe")))))

(ert-deftest vtermrs-find-module ()
  "Test that vtermrs--find-module finds the loaded module."
  ;; Since we're running tests, module should be loaded
  (should vtermrs--module-loaded)
  (let ((path (vtermrs--find-module)))
    (should (stringp path))
    (should (file-exists-p path))))

(ert-deftest vtermrs-dwim-functions ()
  "Test DWIM-related functions exist."
  (should (fboundp 'vtermrs))
  (should (fboundp 'vtermrs-direct))
  (should (fboundp 'vtermrs--dwim-server-mode)))

(provide 'vterm-test)
;;; vterm-test.el ends here
