;;; vtermrs-gui-test.el --- Tests on a graphical frame and over ssh -*- lexical-binding: t; -*-

;;; Commentary:

;; These tests need a graphical frame, so they do not run in batch mode:
;;
;;   xvfb-run emacs -Q -L . -L test -l vtermrs-gui-test.el -f vtermrs-gui-run
;;
;; VTERMRS_TEST_MODULE is the module, VTERMRS_GUI_OUT a directory for the log and
;; for pictures of the frame.  With VTERMRS_TEST_SERVER, the program of the session
;; server, most tests run again in its sessions.  VTERMRS_GUI_SCREENCAPTURE makes
;; pictures of the whole screen on macOS, where Emacs cannot export its frames.  With VTERMRS_SSH_TEST set, `ssh localhost' has to
;; work without a password, and ~/.local/bin/vtermrs has to be the server.

;;; Code:

(require 'ert)
(require 'cl-lib)

(defvar vtermrs-gui-out (or (getenv "VTERMRS_GUI_OUT") temporary-file-directory))

(module-load (expand-file-name (getenv "VTERMRS_TEST_MODULE")))
(defvar vtermrs--module-loaded t)
(require 'vtermrs)

(defvar vtermrs-gui--in-server nil
  "Non-nil while the terminals of the tests are sessions of the server.")

(defun vtermrs-gui--start-server (program)
  "Start PROGRAM as a session server for the tests."
  (let* ((dir (make-temp-file "/tmp/vtg" t))
         (socket (expand-file-name "s.sock" dir)))
    ;; Emacs looks there for the server, too.
    (setenv "VTERMRS_SOCKET" socket)
    (setenv "VTERMRS_SOCKET_DIR" dir)
    (set-process-query-on-exit-flag
     (start-process "vtermrs-gui-server" "*vtermrs-gui-server*" (expand-file-name program) "server")
     nil)
    (should (vtermrs-gui--wait #'vtermrs--session-server-running-p))))

(defun vtermrs-gui--picture (name)
  "Save a picture of the frame as NAME, if this Emacs can."
  (when vtermrs-gui--in-server
    (setq name (concat "server-" name)))
  (when (getenv "VTERMRS_GUI_SCREENCAPTURE")
    (redisplay t)
    (call-process "screencapture" nil nil nil "-x"
                  (expand-file-name (concat name ".png") vtermrs-gui-out)))
  (when (fboundp 'x-export-frames)
    (redisplay t)
    (let ((data (ignore-errors (x-export-frames nil 'png)))
          (coding-system-for-write 'binary))
      (when data
        (write-region data nil (expand-file-name (concat name ".png") vtermrs-gui-out) nil 'quiet)))))

(defun vtermrs-gui--wait (predicate &optional seconds)
  "Wait until PREDICATE returns non-nil, for SECONDS at most, and return that."
  (let ((deadline (+ (float-time) (or seconds 15))) value)
    (while (not (or (setq value (funcall predicate)) (> (float-time) deadline)))
      (accept-process-output nil 0.05)
      (redisplay))
    value))

(defun vtermrs-gui--tell (format &rest args)
  "Write FORMAT with ARGS to the log and return nil, for a check that failed."
  (apply #'message format args)
  nil)

(defun vtermrs-gui--shows (regexp &optional seconds)
  "Wait until the buffer has text that matches REGEXP, for SECONDS at most."
  (or (vtermrs-gui--wait (lambda () (string-match-p regexp (buffer-string))) seconds)
      (progn (message "No %S in:\n%s" regexp (buffer-string)) nil)))

(defun vtermrs-gui--kill (buf)
  "Kill the terminal BUF without a question."
  (when (buffer-live-p buf)
    (with-current-buffer buf
      (setq-local kill-buffer-query-functions nil))
    (kill-buffer buf)))

(defmacro vtermrs-gui--with-terminal (&rest body)
  "Run BODY in a terminal that fills the frame."
  (declare (indent 0))
  `(let ((vtermrs-shell "/bin/sh") (vtermrs-confirm-kill-processes nil)
         (kill-buffer-query-functions nil))
     (delete-other-windows)
     (let ((buf (if vtermrs-gui--in-server
                    (vtermrs--server-mode-create (vtermrs--server-create-session))
                  (vtermrs-direct))))
       (unwind-protect
           (with-current-buffer buf
             (should (eq (and vtermrs--server-mode t) (and vtermrs-gui--in-server t)))
             (vtermrs-send-string "PS1='> '; stty -echo; clear; echo ready\n")
             (should (vtermrs-gui--shows "^ready"))
             ,@body)
         (vtermrs-gui--kill buf)))))

(defun vtermrs-gui--size-is-right (what)
  "Check that the program knows the size of the window after WHAT."
  (redisplay t)
  (vtermrs-gui--wait (lambda () nil) 0.5)
  (vtermrs-send-string (format "clear; echo %s $(stty size)\n" what))
  (should (vtermrs-gui--shows (format "^%s [0-9]+ [0-9]+" what)))
  (goto-char (point-min))
  (re-search-forward (format "^%s \\([0-9]+\\) \\([0-9]+\\)" what))
  (let* ((rows (string-to-number (match-string 1)))
         (cols (string-to-number (match-string 2)))
         (win (get-buffer-window))
         ;; What the display engine says about a row that is as wide as the terminal.
         (fits (progn
                 (vtermrs-send-string
                  (format "clear; i=1; while [ $i -lt %d ]; do printf '%%0%dd\\n' $i; i=$((i+1)); done; printf end\n"
                          rows cols))
                 (should (vtermrs-gui--shows "^end"))
                 (vtermrs-gui--wait (lambda () nil) 0.3)
                 (redisplay t)
                 (list (count-screen-lines (window-start win) (point-max) nil win)
                       (and (pos-visible-in-window-p (point-max) win) t)))))
    (should (equal (list what rows fits) (list what rows (list rows t))))
    ;; The size of a cell, which programs ask for, belongs to that too.
    (let ((cell (vtermrs--cell-pixels)))
      (dolist (axis (list (list 'height rows (car cell) (window-body-height win t))
                          (list 'width cols (cdr cell) (window-body-width win t))))
        (pcase-let ((`(,_ ,count ,size ,room) axis))
          (should (and axis (<= (* count size) room) (< room (* (+ count 2) size)))))))
    ;; Nor is there room for much more.
    (should (< (- (window-body-height win t)
                  (cdr (window-text-pixel-size win (window-start win) (point-max))))
               (* 2 (default-line-height))))
    (list rows cols)))

(ert-deftest vtermrs-gui-sizes ()
  "The terminal has the size of the window with any font and spacing."
  (vtermrs-gui--with-terminal
    (let ((plain (vtermrs-gui--size-is-right "plain")))
      (vtermrs-gui--picture "plain")
      (text-scale-set 3)
      (let ((large (vtermrs-gui--size-is-right "large")))
        (vtermrs-gui--picture "large")
        (should (and (< (car large) (car plain)) (< (cadr large) (cadr plain)))))
      (text-scale-set 0)
      (should (equal (vtermrs-gui--size-is-right "again") plain))
      (buffer-face-set '(:height 2.0))
      (should (< (car (vtermrs-gui--size-is-right "face")) (car plain)))
      (let ((face (vtermrs-gui--size-is-right "face")))
        (text-scale-set 3)
        (should (< (car (vtermrs-gui--size-is-right "both")) (car face)))
        (text-scale-set 0)
        (should (equal (vtermrs-gui--size-is-right "only") face)))
      (buffer-face-mode -1)
      (setq line-spacing 6)
      (should (< (car (vtermrs-gui--size-is-right "spacing")) (car plain)))
      (setq line-spacing nil)
      (split-window-right)
      (should (< (cadr (vtermrs-gui--size-is-right "split")) (cadr plain)))
      (delete-other-windows)
      (set-window-margins nil 4 4)
      (should (< (cadr (vtermrs-gui--size-is-right "margins")) (cadr plain)))
      (set-window-margins nil nil nil))))

(defconst vtermrs-gui--png
  (concat "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQ"
          "AAAABJRU5ErkJggg==")
  "A red PNG image of one pixel.")

(ert-deftest vtermrs-gui-images ()
  "Images of each protocol are shown where they belong, in the size they ask for."
  (vtermrs-gui--with-terminal
   (let (shown)
     (dolist (case `(("kitty" . ,(format "\\033_Ga=T,f=100,c=10,r=3;%s\\033\\\\" vtermrs-gui--png))
                     ("iterm" . ,(format "\\033]1337;File=inline=1;width=10;height=3;preserveAspectRatio=0:%s\\007"
                                         vtermrs-gui--png))
                     ("sixel" . "\\033Pq#0;2;100;0;0#0!90~-!90~-!90~-!90~\\033\\\\")))
       (vtermrs-send-string (format "clear; printf 'top\\n%s'; printf '\\n\\n\\n\\nbelow-%s\\n'\n"
                                    (cdr case) (car case)))
       (should (vtermrs-gui--shows (concat "^below-" (car case))))
       ;; Not the image of the case before.
       (should (vtermrs-gui--wait
                (lambda () (and vtermrs--images (not (eq (caar (last vtermrs--images)) shown)))) 5))
       (setq shown (caar (last vtermrs--images)))
       (redisplay t)
       (let* ((overlay (caar (last vtermrs--images)))
              (image (overlay-get overlay 'vtermrs-image-spec)))
         (should (equal (list (car case) (line-number-at-pos (overlay-start overlay)))
                        (list (car case) (1+ (progn (goto-char (point-min))
                                                    (re-search-forward "^top")
                                                    (line-number-at-pos))))))
         (should image)
         (should (> (car (image-size image t)) 1))
         ;; The image makes room between the rows, whose first one stays in sight.
         ;; There may be scrollback above it.
         (cl-flet ((place (regexp)
                     (goto-char (point-min))
                     (re-search-forward regexp)
                     (cons (line-number-at-pos) (cdr (posn-x-y (posn-at-point))))))
           (let ((height (cdr (image-size image t))) rows)
             (should
              (or (vtermrs-gui--wait
                   (lambda ()
                     (setq rows (ignore-errors
                                  (list (place "^top") (place (concat "^below-" (car case))))))
                     (pcase rows
                       ;; A row that is not displayed yet has no place.
                       (`((,line . ,(and (pred numberp) y)) (,below . ,(and (pred numberp) below-y)))
                        (>= (- below-y y (* (- below line) (default-line-height))) height))))
                   5)
                  (vtermrs-gui--tell "Rows %S, image %S at %S of %S, window from %S, images %S, screen %S"
                                     rows height (overlay-start overlay) (overlay-buffer overlay)
                                     (window-start) vtermrs--images vtermrs--image-screen)))))
         (unless (equal (car case) "sixel")
           (let ((size (image-size image t)))
             (should (< (abs (- (car size) (* 10 (frame-char-width)))) (frame-char-width)))
             (should (< (abs (- (cdr size) (* 3 (frame-char-height)))) (frame-char-height))))))
       (vtermrs-gui--picture (concat "image-" (car case)))))))

(ert-deftest vtermrs-gui-image-placements ()
  "A placement moves, and a part of an image has the size of its cells."
  (vtermrs-gui--with-terminal
   (vtermrs-send-string
    (concat "clear; printf '\\033_Ga=t,f=24,s=2,v=1,i=43,q=2;/wAAAP8A\\033\\\\'; " ; red and green
            "echo first; printf '\\033_Ga=p,i=43,p=1,c=8,r=4,q=2\\033\\\\'; echo; "
            "printf '\\033_Ga=p,i=43,p=1,x=1,w=1,c=4,r=2,q=2\\033\\\\'; echo; echo shown\n"))
   (should (vtermrs-gui--shows "^shown"))
   (should (vtermrs-gui--wait (lambda () vtermrs--images) 5))
   (redisplay t)
   (should (= 1 (length vtermrs--images)))
   (pcase (get-text-property 1 'display (overlay-get (caar vtermrs--images) 'after-string))
     (`((slice ,x ,y ,width ,height) ,image)
      (let ((size (image-size image t)))
        (should (equal (list y width height)
                       (list 0 (* 4 (default-font-width)) (* 2 (default-font-height)))))
        (should (> x 0))
        (should (<= (+ x width) (car size)))
        (should (= (cdr size) height))))
     (other (ert-fail (list "No part of the image" other))))
   (vtermrs-gui--picture "image-placements")))

(ert-deftest vtermrs-gui-placeholders ()
  "An image at placeholders fills its cells, and the rows keep their height."
  (vtermrs-gui--with-terminal
   (vtermrs-send-string
    (concat (format "clear; printf '\\033_Ga=T,f=100,U=1,i=42,c=6,r=3,q=2;%s\\033\\\\'; " vtermrs-gui--png)
            "echo top; "
            (mapconcat (lambda (row)
                         (format "printf '\\033[38;5;42m%s\\033[0m|%d\\n'; "
                                 (mapconcat (lambda (column) (string #x10EEEE row column))
                                            '(#x305 #x30D #x30E #x310 #x312 #x33D) "")
                                 row))
                       '(#x305 #x30D #x30E) "")
            "echo shown\n"))
   (should (vtermrs-gui--shows "^shown"))
   (should (vtermrs-gui--wait
            (lambda () (text-property-not-all (point-min) (point-max) 'vtermrs-placeholder nil)) 5))
   (redisplay t)
   (goto-char (point-min))
   (re-search-forward "^top")
   (dotimes (row 3)
     (forward-line 1)
     (pcase (get-text-property (point) 'display)
       (`((slice ,x ,y ,width ,height) ,image)
        (should (equal (list x y width height)
                       (list 0 (* row (default-font-height))
                             (* 6 (default-font-width)) (default-font-height))))
        (should (equal (image-size image t)
                       (cons (* 6 (default-font-width)) (* 3 (default-font-height))))))
       (other (ert-fail (list "No image in row" row other)))))
   (cl-flet ((y (regexp)
               (goto-char (point-min))
               (re-search-forward regexp)
               (cdr (posn-x-y (posn-at-point (match-beginning 0))))))
     (should (vtermrs-gui--wait
              (lambda ()
                (let ((top (y "^top")) (below (y "^shown")))
                  (and top below (or (= (- below top) (* 4 (default-line-height)))
                                     (vtermrs-gui--tell "Rows from %S to %S" top below)))))
              5)))
   (vtermrs-gui--picture "placeholders")))

(ert-deftest vtermrs-gui-mouse ()
  "Clicks reach the program with the cell that is under the mouse."
  (vtermrs-gui--with-terminal
    (vtermrs-send-string "clear; printf 'one\\ntwo 한글 three\\n'; printf '\\033[?1000h\\033[?1006h'; cat -v\n")
    (should (vtermrs-gui--shows "three"))
    (should (vtermrs-gui--wait (lambda () (vtermrs-mouse-enabled-p)) 5))
    (cl-flet ((click (text dx)
                ;; Click DX pixels right of the start of the last character of TEXT.
                (redisplay t)
                (goto-char (point-min))
                (search-forward text)
                (let* ((xy (posn-x-y (posn-at-point (1- (point))))))
                  (vtermrs--posn-terminal-cell (posn-at-x-y (+ dx (car xy)) (+ 2 (cdr xy)))))))
      (dolist (scale '(0 3))
        (text-scale-set scale)
        (vtermrs-gui--wait (lambda () nil) 0.5)
        (let* ((font (window-font-width)) (row (cdr (click "two" 1)))
               (hangul (progn (goto-char (point-min)) (search-forward "한")
                              (car (window-text-pixel-size nil (1- (point)) (point))))))
          (should (equal (list scale (click "two 한" 1)) (list scale (cons 4 row))))
          (should (equal (list scale (click "two 한" (- hangul 2))) (list scale (cons 5 row))))
          (should (equal (list scale (click "thr" 2)) (list scale (cons 11 row))))
          ;; Two columns after the end of the line.
          (should (equal (list scale (click "three" (+ font (* 2 font) 2)))
                         (list scale (cons 16 row))))))
      (text-scale-set 0)
      (vtermrs-gui--wait (lambda () nil) 0.5)
      (redisplay t))
    (goto-char (point-min))
    (search-forward "thr")
    (let* ((xy (posn-x-y (posn-at-point (1- (point)))))
           (posn (posn-at-x-y (+ 2 (car xy)) (+ 2 (cdr xy))))
           (row (1+ (cdr (vtermrs--posn-terminal-cell posn)))))
      (vtermrs-mouse-down (list 'down-mouse-1 posn 1))
      ;; Its line is only sent to cat with a line end.
      (vtermrs-send-string "\n")
      (should (vtermrs-gui--shows (format "\\[<0;%d;%dM" 12 row))))))

(ert-deftest vtermrs-gui-mouse-after-emoji ()
  "The cell of a click after emoji is the one that the terminal has there."
  (vtermrs-gui--with-terminal
    (dolist (text '("🙂" "👍🏽" "👩‍💻" "❤️" "🇰🇷" "é" "한글"))
      (vtermrs-send-string (format "clear; printf '%sX\\n'\n" text))
      ;; Not the text before.
      (should (vtermrs-gui--shows (concat "^" text "X")))
      (redisplay t)
      (goto-char (point-min))
      (search-forward "X")
      (let* ((cells (vtermrs--debug-row-cells
                     vtermrs--term (- (line-number-at-pos) (line-number-at-pos (window-start)))))
             (xy (posn-x-y (posn-at-point (1- (point)))))
             (cell (vtermrs--posn-terminal-cell (posn-at-x-y (+ 2 (car xy)) (+ 2 (cdr xy))))))
        (message "%s: %S in %s" text cell cells)
        (should (string-match "\\[\\([0-9]+\\):c=[^],]*X" cells))
        (should (equal (list text (car cell))
                       (list text (string-to-number (match-string 1 cells)))))))))

(ert-deftest vtermrs-gui-colors-and-characters ()
  "A screen with many kinds of text, for the picture."
  (vtermrs-gui--with-terminal
    (vtermrs-send-string
     (concat "clear; printf '\\033[1mbold\\033[0m \\033[3mitalic\\033[0m \\033[4munder\\033[0m "
             "\\033[4:3mcurly\\033[0m \\033[9mstrike\\033[0m \\033[53mover\\033[0m \\033[7mreverse\\033[0m\\n"
             "\\033[31mred \\033[42mon green\\033[0m \\033[38;2;255;128;0mrgb\\033[0m\\n"
             "|한글 가나다|\\n|abcdefghijk|\\n┌──────────┐\\n│ 표 table │\\n└──────────┘\\n"
             "\\033]8;;http://example.com\\033\\\\link\\033]8;;\\033\\\\ end\\n'\n"))
    (should (vtermrs-gui--shows "end"))
    (vtermrs-gui--picture "characters")
    ;; Rows of the same width end at the same place if the fonts fit.
    (cl-flet ((width (regexp)
                (goto-char (point-min))
                (re-search-forward regexp)
                (car (window-text-pixel-size nil (match-beginning 0) (match-end 0)))))
      (dolist (scale '(0 3))
        (text-scale-set scale)
        (vtermrs-gui--wait (lambda () nil) 0.5)
        (redisplay t)
        (message "Pixels of 13 cells: %d ASCII, %d Hangul"
                 (width "^|abcdefghijk|") (width "^|한글 가나다|"))
        (vtermrs-gui--picture (format "aligned-%d" scale))
        (when (>= emacs-major-version 30)
          (should (= (width "^|한글 가나다|") (width "^|abcdefghijk|")))
          (should (= (width "^│ 표 table │") (width "^┌──────────┐"))))))
    ;; What is only for the display is not copied.
    (should-not (text-property-not-all
                 0 6 'display nil
                 (progn (goto-char (point-min))
                        (re-search-forward "한글 가나다")
                        (filter-buffer-substring (match-beginning 0) (match-end 0)))))))

(ert-deftest vtermrs-gui-columns-after-changes-in-words ()
  "Columns stay in line when a program changes or deletes a part of a word."
  (skip-unless (>= emacs-major-version 30))
  (vtermrs-gui--with-terminal
    (cl-flet ((check (what)
                (vtermrs-gui--wait (lambda () nil) 0.3)
                (redisplay t)
                (let ((ends (mapcar (lambda (line)
                                      (goto-char (point-min))
                                      (forward-line line)
                                      (car (window-text-pixel-size
                                            nil (point) (progn (search-forward "|" nil t 2) (point)))))
                                    '(0 1))))
                  (should (equal (cons what ends) (list what (cadr ends) (cadr ends)))))))
      (vtermrs-send-string "clear; printf '|가나다라마|\\n|abcdefghij|\\n'\n")
      (should (vtermrs-gui--shows "^|abcdefghij|"))
      (check 'shown)
      (vtermrs-send-string "printf '\\033[1;4HXY\\033[5;1H'\n")
      (should (vtermrs-gui--shows "^|가XY다라마|"))
      (check 'changed)
      (vtermrs-send-string "printf '\\033[1;8H\\033[2P\\033[2;8H\\033[2P\\033[5;1H'\n")
      (should (vtermrs-gui--shows "^|가XY다마|"))
      (check 'deleted)
      (vtermrs-send-string "printf '\\033[1;8H\\033[2@사\\033[2;8H\\033[2@zz\\033[5;1H'\n")
      (should (vtermrs-gui--shows "^|가XY다사마|"))
      (check 'inserted))))

(ert-deftest vtermrs-gui-speed-of-hangul ()
  "A screen full of Hangul is displayed fast enough, also with aligned columns."
  (vtermrs-gui--with-terminal
    (vtermrs-send-string
     "clear; for i in $(seq 25); do for j in $(seq 5); do printf '가나다라마바사아자차'; done; echo; done; echo end\n")
    (should (vtermrs-gui--shows "^end"))
    (cl-flet ((ms ()
                (garbage-collect)
                (let ((start (float-time)))
                  (dotimes (_ 20)
                    (force-window-update (current-buffer))
                    (redisplay t))
                  (/ (- (float-time) start) 0.02)))
              (first-ms ()
                (with-silent-modifications
                  (remove-text-properties (point-min) (point-max) '(fontified nil display nil)))
                (let ((start (float-time)))
                  (redisplay t)
                  (* 1000 (- (float-time) start)))))
      (let ((first (first-ms)) (aligned (ms)) plain)
        (let ((fontification-functions nil))
          (with-silent-modifications
            (remove-text-properties (point-min) (point-max) '(display nil)))
          (setq plain (ms)))
        (message "Milliseconds of 1250 syllables: %.1f first, %.1f aligned, %.1f plain"
                 first aligned plain)
        (should (< aligned 50))))))

(defmacro vtermrs-gui--also-in-server (name)
  "Define a test that runs the test vtermrs-gui-NAME in sessions of the server."
  `(ert-deftest ,(intern (format "vtermrs-gui-server-%s" name)) ()
     (skip-unless (getenv "VTERMRS_TEST_SERVER"))
     (let ((vtermrs-gui--in-server t))
       (funcall (ert-test-body (ert-get-test ',(intern (format "vtermrs-gui-%s" name))))))))

(vtermrs-gui--also-in-server sizes)
(vtermrs-gui--also-in-server placeholders)
(vtermrs-gui--also-in-server images)
(vtermrs-gui--also-in-server image-placements)
(vtermrs-gui--also-in-server mouse)
(vtermrs-gui--also-in-server columns-after-changes-in-words)
(vtermrs-gui--also-in-server colors-and-characters)

(ert-deftest vtermrs-gui-ssh ()
  "Terminals on another host, with and without a session server there."
  (skip-unless (getenv "VTERMRS_SSH_TEST"))
  (require 'tramp)
  (with-temp-buffer
    (setq default-directory "/ssh:localhost:/tmp/")
    (vtermrs-gui--ssh (current-buffer))))

(ert-deftest vtermrs-gui-ssh-hop ()
  "The same through another host."
  (skip-unless (getenv "VTERMRS_SSH_TEST"))
  (require 'tramp)
  ;; Dired gets a name without the hop.
  (let ((dired (dired-noselect "/ssh:localhost|ssh:127.0.0.1:/tmp/")))
    (with-current-buffer dired
      (message "Hop: %s, ssh %S" default-directory (vtermrs--tramp-ssh-args))
      (should (equal (vtermrs--tramp-ssh-args) '("-J" "localhost" "127.0.0.1"))))
    (vtermrs-gui--ssh dired)))

(ert-deftest vtermrs-gui-container ()
  "A terminal in the container VTERMRS_DOCKER_TEST, which has only busybox."
  (skip-unless (and (getenv "VTERMRS_DOCKER_TEST") (>= emacs-major-version 29)))
  (require 'tramp)
  (let ((vtermrs-shell "/bin/sh") (kill-buffer-query-functions nil) buf)
    (with-temp-buffer
      (setq default-directory (format "/docker:%s:/tmp/" (getenv "VTERMRS_DOCKER_TEST")))
      (setq buf (vtermrs)))
    (unwind-protect
        (with-current-buffer buf
          (vtermrs-send-string "echo \"<$(cat /etc/alpine-release)> $(pwd) $(stty size) $TERM\"\n")
          (should (vtermrs-gui--shows "<3[.0-9]+> /tmp [1-9][0-9]+ [1-9][0-9]+ xterm-256color" 30))
          (vtermrs-send-string "echo 한글 | cat\n")
          (should (vtermrs-gui--shows "^한글" 10))
          (vtermrs-gui--picture "container"))
      (vtermrs-gui--kill buf))))

(defun vtermrs-gui--ssh (remote)
  "Test terminals that are started from the buffer REMOTE."
  (let ((vtermrs-confirm-kill-processes nil) (kill-buffer-query-functions nil))
    ;; Direct mode: the shell runs on the other host.
    (let* ((vtermrs-shell "/bin/sh") (buf (with-current-buffer remote (vtermrs-direct))))
      (unwind-protect
          (with-current-buffer buf
            (vtermrs-send-string "echo \"<$SSH_CONNECTION> $(pwd) $(stty size)\"\n")
            (should (vtermrs-gui--shows "<127\\.0\\.0\\.1 .*> /tmp [0-9]+ [0-9]+\\|<::1 .*> /tmp [0-9]+ [0-9]+" 30))
            (vtermrs-gui--picture "ssh-direct"))
        (vtermrs-gui--kill buf)))
    ;; Server mode, through the tunnel.
    (with-current-buffer remote
      (vtermrs-start-remote-server)
      (should (vtermrs-gui--wait #'vtermrs--tramp-check-remote-server 15)))
    (let ((buf (with-current-buffer remote (vtermrs-remote))))
      (setq buf (if (bufferp buf) buf (current-buffer)))
      (unwind-protect
          (with-current-buffer buf
            (should vtermrs--server-mode)
            (should (stringp vtermrs--tramp-tunnel-port))
            (should (= (logand (file-modes (file-name-directory vtermrs--tramp-tunnel-port)) #o077) 0))
            (vtermrs-send-string "echo over-$((40+2)) 한글\n")
            (should (vtermrs-gui--shows "over-42 한글" 30))
            (vtermrs-gui--picture "ssh-server")
            (let ((socket vtermrs--tramp-tunnel-port))
              (vtermrs-gui--kill buf)
              ;; Nothing is left of the tunnel.
              (should (vtermrs-gui--wait
                       (lambda () (not (file-exists-p (file-name-directory socket)))) 10))))
        (vtermrs-gui--kill buf)))))

(defun vtermrs-gui-run ()
  "Run the tests, write a log, and exit with their result."
  (let ((stats nil) (result 2) (log (expand-file-name "log.txt" vtermrs-gui-out)))
    ;; At once, so that it tells where a test hangs.
    (advice-add 'message :after
                (lambda (format &rest args)
                  (when format
                    (let ((inhibit-message t))
                      (write-region (concat (apply #'format-message format args) "\n") nil log t 'quiet)))))
    (add-hook 'minibuffer-setup-hook
              (lambda ()
                (write-region (format "Asked: %s\n" (minibuffer-prompt)) nil log t 'quiet)))
    (condition-case err
        (progn
          (unless (display-graphic-p)
            (error "This is no graphical frame"))
          (set-frame-size nil 100 35)
          (redisplay t)
          (when (getenv "VTERMRS_TEST_SERVER")
            (vtermrs-gui--start-server (getenv "VTERMRS_TEST_SERVER")))
          (message "Emacs %s on %s" emacs-version window-system)
          (setq stats (ert-run-tests-batch "vtermrs-gui")
                result (if (zerop (ert-stats-completed-unexpected stats)) 0 1)))
      ;; ERT needs to see the errors of tests first.
      ((debug error) (message "Failed: %s" (error-message-string err))))
    (let ((confirm-kill-processes nil) (kill-emacs-query-functions nil))
      (kill-emacs result))))

;;; vtermrs-gui-test.el ends here
