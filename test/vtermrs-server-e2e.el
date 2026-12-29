;;; vtermrs-server-e2e.el --- Live E2E test for vtermrs daemon & Emacs server mode -*- lexical-binding: t; -*-

(require 'vtermrs)

(defun vtermrs-server-e2e--rpc (sock payload)
  "Send JSON PAYLOAD to Unix socket SOCK and return parsed JSON response."
  (let* ((resp-str "")
         (done nil)
         (proc (make-network-process
                :name "vtermrs-e2e-rpc"
                :family 'local
                :service sock
                :coding 'utf-8-unix
                :filter (lambda (_p out)
                          (setq resp-str (concat resp-str out))
                          (when (string-match-p "\n" resp-str)
                            (setq done t))))))
    (unwind-protect
        (progn
          (process-send-string proc (concat (json-encode payload) "\n"))
          (let ((deadline (+ (float-time) 3.0)))
            (while (and (not done) (< (float-time) deadline))
              (accept-process-output proc 0.05)))
          (unless done
            (error "RPC timeout for %S" payload))
          (json-read-from-string (car (split-string resp-str "\n" t))))
      (when (process-live-p proc)
        (delete-process proc)))))

(defun vtermrs-server-e2e-run (sock)
  "Run live E2E verification against a running vtermrs server at SOCK."
  (setq vtermrs-shell "/bin/sh")
  ;; 1. Two concurrent session creations must receive distinct session IDs (no collision on "0")
  (let* ((resp1 (vtermrs-server-e2e--rpc sock '((type . "Create") (rows . 24) (cols . 80) (shell . "/bin/sh") (cwd . "/tmp"))))
         (resp2 (vtermrs-server-e2e--rpc sock '((type . "Create") (rows . 24) (cols . 80) (shell . "/bin/sh") (cwd . "/tmp"))))
         (id1 (cdr (assoc 'session_id resp1)))
         (id2 (cdr (assoc 'session_id resp2))))
    (unless (and id1 id2 (not (string= id1 id2)))
      (error "Session ID collision! resp1=%S resp2=%S" resp1 resp2))
    (message "[PASS] 1. Concurrent session IDs unique: id1=%S id2=%S" id1 id2)

    ;; Kill second session, attach Frame mode to first session
    (vtermrs-server-e2e--rpc sock `((type . "Kill") (session_id . ,id2)))

    ;; 2. Attach in Frame mode from Emacs and verify input, Korean, backspace, resize
    (let ((buf (generate-new-buffer "*vtermrs-server-e2e*")))
      (with-current-buffer buf
        (vtermrs-mode)
        (setq vtermrs--server-mode t
              vtermrs--session-id id1
              vtermrs--server-pending-output "")
        (let ((proc (make-network-process
                     :name "vtermrs-server-e2e"
                     :buffer buf
                     :family 'local
                     :service sock
                     :coding 'utf-8-unix
                     :filter #'vtermrs--server-filter
                     :sentinel #'vtermrs--server-sentinel)))
          (setq vtermrs--server-process proc)
          (process-send-string proc
                               (concat (json-encode `((type . "Attach")
                                                      (session_id . ,id1)
                                                      (mode . "Frame")
                                                      (force . :json-false)))
                                       "\n"))
          (accept-process-output proc 0.3)

          ;; 2a. Echo + Korean UTF-8
          (vtermrs-send-string "echo SERVER_E2E_OK 한글서버OK\n")
          (let ((deadline (+ (float-time) 3.0)) (found nil))
            (while (and (not found) (< (float-time) deadline))
              (accept-process-output proc 0.05)
              (when (string-match-p "SERVER_E2E_OK 한글서버OK"
                                    (buffer-substring-no-properties (point-min) (point-max)))
                (setq found t)))
            (unless found
              (error "Server Frame mode did not receive echo! Buffer:\n%s" (buffer-string))))
          (message "[PASS] 2. Server Frame mode input->output + Korean rendered")

          ;; 2b. <backspace> and <return> key translation in server mode
          (vtermrs-send-string "echo xy")
          (vtermrs-send-key "<backspace>" nil nil nil)
          (vtermrs-send-string "z_BS_SERVER")
          (vtermrs-send-key "<return>" nil nil nil)
          (let ((deadline (+ (float-time) 3.0)) (found nil))
            (while (and (not found) (< (float-time) deadline))
              (accept-process-output proc 0.05)
              (when (string-match-p "xz_BS_SERVER"
                                    (buffer-substring-no-properties (point-min) (point-max)))
                (setq found t)))
            (unless found
              (error "Server mode <backspace>/<return> failed! Buffer:\n%s" (buffer-string))))
          (message "[PASS] 3. Server mode <backspace>/<return> key translation works")

          ;; 2c. Resize 30x100 -> stty size inside server PTY
          (vtermrs--server-send-resize 30 100)
          (accept-process-output proc 0.1)
          (vtermrs-send-string "stty size\n")
          (let ((deadline (+ (float-time) 3.0)) (found nil))
            (while (and (not found) (< (float-time) deadline))
              (accept-process-output proc 0.05)
              (when (string-match-p "30 100"
                                    (buffer-substring-no-properties (point-min) (point-max)))
                (setq found t)))
            (unless found
              (error "Server mode resize 30x100 failed! Buffer:\n%s" (buffer-string))))
          (message "[PASS] 4. Server mode resize (30x100) reflected in PTY stty size")

          ;; 2d. Links and images, also after scrolling and behind the alternate screen
          (cl-letf (((symbol-function 'display-graphic-p) (lambda (&rest _) t))
                    ((symbol-function 'xw-color-values) (lambda (&rest _) '(0 0 0)))
                    ((symbol-function 'create-image)
                     (lambda (&rest _) (list 'image :type 'pbm :data "x"))))
            (cl-labels ((line-of (ov)
                          (save-excursion
                            (goto-char (overlay-start ov))
                            (string-trim (buffer-substring-no-properties
                                          (line-beginning-position) (line-end-position)))))
                        (images ()
                          (mapcar #'line-of
                                  (cl-remove-if-not (lambda (ov) (overlay-get ov 'vtermrs-image))
                                                    (overlays-in (point-min) (point-max)))))
                        (link ()
                          (when-let* ((pos (text-property-not-all (point-min) (point-max)
                                                                  'vtermrs-hyperlink nil)))
                            (concat (get-text-property pos 'vtermrs-hyperlink) " "
                                    (buffer-substring-no-properties
                                     pos (next-single-property-change
                                          pos 'vtermrs-hyperlink nil (point-max))))))
                        (expect (step command want)
                          (vtermrs-send-string (concat command "\n"))
                          (let ((deadline (+ (float-time) 3.0)))
                            (while (and (not (equal (list (link) (images)) want))
                                        (< (float-time) deadline))
                              (accept-process-output proc 0.05))
                            (unless (equal (list (link) (images)) want)
                              (error "%s: want %S, got %S! Buffer:\n%s"
                                     step want (list (link) (images)) (buffer-string))))))
              (let ((shown '("http://e2e open" ("picture"))))
                (expect "Link and image"
                        (concat "clear; printf '\\033]8;;http://e2e\\033\\\\open\\033]8;;\\033\\\\\\n"
                                "picture\\033Pq#0;2;0;0;0#0~\\033\\\\\\n'")
                        shown)
                (expect "Alternate screen" "printf '\\033[?1049h'" '(nil nil))
                (expect "Main screen" "printf '\\033[?1049l'" shown)
                (expect "In the scrollback" "echo done"
                        (progn (vtermrs-send-string "seq 40\n")
                               (let ((deadline (+ (float-time) 3.0)))
                                 (while (and (zerop (vtermrs--server-history-length))
                                             (< (float-time) deadline))
                                   (accept-process-output proc 0.05)))
                               shown)))))
          (message "[PASS] 5. Server mode shows links and images")

          ;; 5c. The links stay on their text when the session gets another size
          (vtermrs-send-string
           (concat "clear; printf '\\033]8;;http://e2e\\033\\\\abcdefghijklmnop\\033]8;;\\033\\\\\\n'\n"))
          (let ((deadline (+ (float-time) 5.0)) (found nil))
            (while (and (not found) (< (float-time) deadline))
              (accept-process-output proc 0.05)
              (save-excursion
                (goto-char (vtermrs--server-screen-top))
                (when (search-forward "abcdefghij" nil t)
                  (setq found (equal (get-text-property (match-beginning 0) 'vtermrs-hyperlink)
                                     "http://e2e")))))
            (unless found
              (error "Link: want it on its text! Buffer:\n%s" (buffer-string))))
          ;; A narrower session wraps the text; the link follows it.
          (vtermrs--server-send-resize 30 12)
          (let ((deadline (+ (float-time) 5.0)) (found nil))
            (while (and (not found) (< (float-time) deadline))
              (accept-process-output proc 0.05)
              (save-excursion
                (goto-char (vtermrs--server-screen-top))
                (when (search-forward "abcdefghij" nil t)
                  (setq found (equal (get-text-property (match-beginning 0) 'vtermrs-hyperlink)
                                     "http://e2e")))))
            (unless found
              (error "Link after a resize: want it on its text! Buffer:\n%s" (buffer-string))))
          (vtermrs--server-send-resize 30 100)
          (accept-process-output proc 0.2)
          ;; Links after wide characters and links split at spaces also survive
          ;; resizes in server mode.
          (vtermrs-send-string
           (concat "PS1='$ '; clear; printf '1234567가\\033]8;;http://wide\\033\\\\WLINK\\033]8;;\\033\\\\\\n"
                   "\\033]8;;http://sp\\033\\\\hello world\\033]8;;\\033\\\\\\n\\n'\n"))
          (let ((deadline (+ (float-time) 5.0)) (found nil))
            (while (and (not found) (< (float-time) deadline))
              (accept-process-output proc 0.05)
              (save-excursion
                (goto-char (vtermrs--server-screen-top))
                (when (and (search-forward "WLINK" nil t)
                           (equal (get-text-property (match-beginning 0) 'vtermrs-hyperlink)
                                  "http://wide"))
                  (setq found t))))
            (unless found
              (error "Wide link before resize not found! Buffer:\n%s" (buffer-string))))
          (vtermrs--server-send-resize 30 8)
          (let ((deadline (+ (float-time) 5.0)) (found nil))
            (while (and (not found) (< (float-time) deadline))
              (accept-process-output proc 0.05)
              (save-excursion
                (goto-char (point-min))
                (when (and (search-forward "WLINK" nil t)
                           (equal (get-text-property (match-beginning 0) 'vtermrs-hyperlink)
                                  "http://wide"))
                  (setq found t))))
            (unless found
              (error "Wide link after resize to 8 not found! Buffer:\n%s" (buffer-string))))
          (vtermrs--server-send-resize 30 6)
          (let ((deadline (+ (float-time) 5.0)) (found nil))
            (while (and (not found) (< (float-time) deadline))
              (accept-process-output proc 0.05)
              (save-excursion
                (goto-char (point-min))
                (let ((h nil) (w nil))
                  (when (search-forward "hello" nil t)
                    (setq h (equal (get-text-property (match-beginning 0) 'vtermrs-hyperlink)
                                   "http://sp")))
                  (goto-char (point-min))
                  (when (search-forward "world" nil t)
                    (setq w (equal (get-text-property (match-beginning 0) 'vtermrs-hyperlink)
                                   "http://sp")))
                  (when (and h w) (setq found t)))))
            (unless found
              (error "Spaced link after resize to 6 not found! Buffer:\n%s" (buffer-string))))
          (vtermrs--server-send-resize 30 100)
          (let ((deadline (+ (float-time) 5.0)) (found nil))
            (while (and (not found) (< (float-time) deadline))
              (accept-process-output proc 0.05)
              (save-excursion
                (goto-char (point-min))
                (when (search-forward "hello world" nil t)
                  (let ((beg (match-beginning 0)))
                    (when (and (equal (get-text-property beg 'vtermrs-hyperlink) "http://sp")
                               (equal (get-text-property (+ beg 5) 'vtermrs-hyperlink) "http://sp")
                               (equal (get-text-property (+ beg 6) 'vtermrs-hyperlink) "http://sp"))
                      (setq found t))))))
            (unless found
              (error "Spaced link did not rejoin intact after resize to 100! Buffer:\n%s" (buffer-string))))
          (message "[PASS] 5c. Server mode keeps the links on their text after a resize")


          ;; Programs that ask for a color get that of the theme, also of a new one
          (cl-letf (((symbol-function 'vtermrs--server-theme-color-alist)
                     (lambda ()
                       `((bg_color . [1 2 3])
                         (ansi_colors . ,(make-vector 16 [239 41 42]))))))
            (vtermrs--on-theme-change)
            (vtermrs-send-string
             (concat "clear; stty -echo -icanon min 0 time 20; "
                     "printf '\\033]4;1;?\\007\\033]11;?\\007'; "
                     "dd bs=1 count=51 2>/dev/null | cat -v; stty sane\n"))
            (let ((deadline (+ (float-time) 8.0))
                  (want "4;1;rgb:efef/2929/2a2a.*11;rgb:0101/0202/0303"))
              (while (and (not (string-match-p want (buffer-string)))
                          (< (float-time) deadline))
                (accept-process-output nil 0.05))
              (unless (string-match-p want (buffer-string))
                (error "Colors: want %S! Buffer:\n%s" want (buffer-string)))))
          (message "[PASS] 5b. Programs get the colors of a new theme")

          ;; 2e. The scrollback, also after a resize, for a new client, and cleared
          (cl-labels ((numbers ()
                        (save-excursion
                          (goto-char (point-min))
                          (cl-loop while (re-search-forward "^\\([0-9]+\\) *$" nil t)
                                   collect (string-to-number (match-string 1)))))
                      (expect-numbers (step want)
                        (let ((deadline (+ (float-time) 5.0)))
                          (while (and (not (equal (numbers) want)) (< (float-time) deadline))
                            (accept-process-output nil 0.05))
                          (unless (equal (numbers) want)
                            (error "%s: want %S, got %S! Buffer:\n%s"
                                   step want (numbers) (buffer-string))))))
            (vtermrs-send-string "PS1='$ '; clear\n")
            ;; What is typed before the screen is clear can end up beside the output.
            (let ((deadline (+ (float-time) 5.0)))
              (while (and (not (string-match-p "\\`[ \n]*\\$[ \n]*\\'" (buffer-string)))
                          (< (float-time) deadline))
                (accept-process-output nil 0.05)))
            (vtermrs-clear-scrollback)
            (vtermrs-send-string "seq 1 300\n")
            (expect-numbers "History" (number-sequence 1 300))
            (vtermrs--server-send-resize 12 40)
            (vtermrs-send-string "seq 301 310\n")
            (expect-numbers "Lower screen" (number-sequence 1 310))
            (vtermrs--server-send-resize 35 100)
            (vtermrs-send-string "seq 311 320\n")
            (expect-numbers "Higher screen" (number-sequence 1 320))
            (delete-process proc)
            (let ((inhibit-read-only t)) (erase-buffer))
            (vtermrs-mode)
            (setq vtermrs--server-mode t
                  vtermrs--session-id id1
                  proc (make-network-process
                        :name "vtermrs-server-e2e" :buffer buf :family 'local :service sock
                        :coding 'utf-8-unix :filter #'vtermrs--server-filter
                        :sentinel #'vtermrs--server-sentinel)
                  vtermrs--server-process proc)
            (process-send-string
             proc (concat (json-encode `((type . "Attach") (session_id . ,id1)
                                         (mode . "Frame") (force . :json-false)))
                          "\n"))
            (expect-numbers "New client" (number-sequence 1 320))
            (vtermrs-clear-scrollback)
            (vtermrs-send-string "clear; seq 321 325\n")
            (expect-numbers "Cleared" (number-sequence 321 325))
            ;; Lines that the terminal wrapped are copied whole
            (vtermrs--server-send-resize 6 30)
            (vtermrs-send-string "clear; echo $(seq -s+ 100 130); seq 7; echo $(seq -s- 200 215)\n")
            (let ((want (list (mapconcat #'number-to-string (number-sequence 100 130) "+")
                              (mapconcat #'number-to-string (number-sequence 200 215) "-")))
                  (deadline (+ (float-time) 5.0)) copied)
              (while (and (progn (setq copied (split-string (filter-buffer-substring
                                                             (point-min) (point-max))))
                                 (cl-set-difference want copied :test #'string-prefix-p))
                          (< (float-time) deadline))
                (accept-process-output nil 0.05))
              (when (cl-set-difference want copied :test #'string-prefix-p)
                (error "Copy: want %S, got %S" want copied))))
          (message "[PASS] 6. Server mode shows the scrollback")

          ;; 5d. The colours of the text are the same as in the direct mode
          (let* ((command (concat "printf '\\033[31;44mINDEXED\\033[0m\\033[38;2;10;200;30mRGB\\033[0m\\n'\n"))
                 (colours (lambda (buffer word)
                            (with-current-buffer buffer
                              (save-excursion
                                (goto-char (point-min))
                                (let (result)
                                  (while (and (null result) (search-forward word nil t))
                                    (let ((face (get-text-property (match-beginning 0) 'face)))
                                      (when (and (consp face)
                                                 (or (plist-get face :foreground)
                                                     (plist-get face :background)))
                                        (setq result (list (let ((c (plist-get face :foreground)))
                                                             (and c (upcase c)))
                                                           (let ((c (plist-get face :background)))
                                                             (and c (upcase c))))))))
                                  result)))))
                 (direct-colours nil)
                 (server-colours nil)
                 (direct nil))
            (unwind-protect
                (progn
                  ;; The server mode, while its buffer is shown.
                  (vtermrs-send-string command)
                  (let ((deadline (+ (float-time) 8.0)))
                    (while (and (or (null server-colours)
                                    (not (car server-colours))
                                    (not (cadr server-colours)))
                                (< (float-time) deadline))
                      (accept-process-output proc 0.05)
                      (setq server-colours (list (funcall colours buf "INDEXED")
                                                 (funcall colours buf "RGB")))))
                  ;; The direct mode.
                  (setq direct (vtermrs-direct))
                  (with-current-buffer direct
                    (vtermrs-send-string command)
                    (let ((deadline (+ (float-time) 8.0)))
                      (while (and (or (null direct-colours)
                                      (not (car direct-colours))
                                      (not (cadr direct-colours)))
                                  (< (float-time) deadline))
                        (accept-process-output nil 0.05)
                        (setq direct-colours (list (funcall colours direct "INDEXED")
                                                   (funcall colours direct "RGB"))))))
                  (unless (and (equal direct-colours server-colours)
                               (car server-colours) (cadr server-colours))
                    (error "Colours: want %S, got %S! Buffer:\n%s"
                           direct-colours server-colours (with-current-buffer buf (buffer-string))))
                  ;; The buffer of the server is shown again.
                  (switch-to-buffer buf))
              (when direct
                (with-current-buffer direct
                  (when (process-live-p vtermrs--process) (delete-process vtermrs--process))
                  (kill-buffer direct)))))
          (message "[PASS] 5d. Server mode shows the colours like the direct mode")

          ;; 5e. The colours of the scrollback are the same as in the direct mode
          (let* ((direct (vtermrs-direct))
                 (command (concat "printf '\\033[31;44mHISTCOL\\033[0m\\n'; seq 1 30\n"))
                 (colours-of
                  (lambda (face)
                    ;; The colours of a face of the module (a string) and of the
                    ;; server mode (a plist).
                    (let (values)
                      (if (stringp face)
                          (with-temp-buffer
                            (insert face)
                            (goto-char (point-min))
                            (while (re-search-forward "#\\([0-9A-Fa-f]\\{6\\}\\)" nil t)
                              (push (upcase (match-string 1)) values)))
                        (let ((tail face))
                          (while tail
                            (let ((key (car tail))
                                  (value (cadr tail)))
                              (when (and (memq key '(:foreground :background))
                                         (stringp value))
                                (push (upcase value) values))
                              (setq tail (cddr tail))))))
                      (sort (delete-dups values) #'string<))))
                 (direct-colours nil)
                 (server-colours nil))
            (unwind-protect
                (progn
                  ;; The direct mode: the row is in the scrollback of the module.
                  (with-current-buffer direct
                    (vtermrs-send-string command)
                    (let ((deadline (+ (float-time) 8.0)))
                      (while (and (null direct-colours) (< (float-time) deadline))
                        (accept-process-output nil 0.05)
                        (dolist (entry (append (vtermrs--get-scrollback-slice vtermrs--term 0 40) nil))
                          (let ((text (aref entry 0))
                                (start (string-match "HISTCOL" (aref entry 0))))
                            (when start
                              (dolist (span (append (aref entry 1) nil))
                                (when (and (<= (aref span 0) start)
                                           (<= (+ start (length "HISTCOL")) (aref span 1)))
                                  (setq direct-colours (funcall colours-of (aref span 2)))))))))))
                  ;; The server mode: the row is in the history of the server.
                  (vtermrs-send-string command)
                  (let ((deadline (+ (float-time) 8.0)))
                    (while (and (null server-colours) (< (float-time) deadline))
                      (accept-process-output proc 0.05)
                      (save-excursion
                        (goto-char (point-min))
                        (let (face)
                          (while (and (null face) (search-forward "HISTCOL" nil t))
                            ;; The echo of the command can come first, without a face.
                            (let ((found (get-text-property (match-beginning 0) 'face)))
                              (when (and (consp found)
                                         (or (plist-get found :foreground)
                                             (plist-get found :background)))
                                (setq face found))))
                          (when face
                            (setq server-colours (funcall colours-of face)))))))
                  (unless (and (equal direct-colours server-colours)
                               direct-colours)
                    (error "Scrollback colours: want %S, got %S! Buffer:\n%s"
                           direct-colours server-colours
                           (with-current-buffer buf (buffer-string))))
                  ;; The buffer of the server is shown again.
                  (switch-to-buffer buf))
              (when direct
                (with-current-buffer direct
                  (when (process-live-p vtermrs--process) (delete-process vtermrs--process))
                  (kill-buffer direct)))))
          (message "[PASS] 5e. Server mode shows the colours of the scrollback like the direct mode")

          ;; 5f. The styles of the text are the same as in the direct mode
          (let* ((direct (vtermrs-direct))
                 (command (concat "printf '\\033[1;3;4:3;9;53;38;2;10;200;30mSTYLE\\033[0m\\n'\n"))
                 (parts-of
                  (lambda (face)
                    ;; The parts of a face: the keys with their values.
                    (let (parts)
                      (let ((tail face))
                        (while tail
                          (let ((key (car tail))
                                (value (cadr tail)))
                            (cond
                             ((and (memq key '(:foreground :background)) (stringp value))
                              (push (cons key (upcase value)) parts))
                             ((eq key :underline)
                              (if (and (consp value) (plist-get value :style))
                                  (push (cons :underline-style (plist-get value :style)) parts)
                                (push (cons :underline t) parts))
                              (when (and (consp value) (plist-get value :color))
                                (push (cons :underline-color (upcase (plist-get value :color)))
                                      parts)))
                             ((memq key '(:weight :slant :strike-through :overline))
                              (push (cons key value) parts)))
                            (setq tail (cddr tail)))))
                      (sort parts (lambda (a b) (string< (format "%S" a) (format "%S" b)))))))
                 (face-of
                  (lambda (buffer word)
                    (with-current-buffer buffer
                      (save-excursion
                        (goto-char (point-min))
                        (let (face)
                          (while (and (null face) (search-forward word nil t))
                            (let ((found (get-text-property (match-beginning 0) 'face)))
                              (when (and (consp found)
                                         (or (plist-get found :foreground)
                                             (plist-get found :background)))
                                (setq face found))))
                          face)))))
                 (direct-parts nil)
                 (server-parts nil))
            (unwind-protect
                (progn
                  ;; The server mode, while its buffer is shown.
                  (with-current-buffer buf
                    (vtermrs-send-string command)
                    (let ((deadline (+ (float-time) 8.0)))
                      (while (and (null server-parts) (< (float-time) deadline))
                        (accept-process-output proc 0.05)
                        (let ((face (funcall face-of buf "STYLE")))
                          (when face
                            (setq server-parts (funcall parts-of face)))))))
                  ;; The direct mode.
                  (setq direct (vtermrs-direct))
                  (with-current-buffer direct
                    (vtermrs-send-string command)
                    (let ((deadline (+ (float-time) 8.0)))
                      (while (and (null direct-parts) (< (float-time) deadline))
                        (accept-process-output nil 0.05)
                        (let ((face (funcall face-of direct "STYLE")))
                          (when face
                            (setq direct-parts (funcall parts-of face)))))))
                  (unless (and (equal direct-parts server-parts) direct-parts)
                    (error "Styles: want %S, got %S!" direct-parts server-parts))
                  ;; The buffer of the server is shown again.
                  (switch-to-buffer buf))
              (when direct
                (with-current-buffer direct
                  (when (process-live-p vtermrs--process) (delete-process vtermrs--process))
                  (kill-buffer direct)))))
          (message "[PASS] 5f. Server mode shows the styles like the direct mode")

          (delete-process proc)))
      (let ((kill-buffer-query-functions nil))
        (kill-buffer buf)))

    ;; 3. Kill session and verify List is empty
    (vtermrs-server-e2e--rpc sock `((type . "Kill") (session_id . ,id1)))
    (let* ((list-resp (vtermrs-server-e2e--rpc sock '((type . "List"))))
           (sessions (cdr (assoc 'sessions list-resp))))
      (unless (= (length sessions) 0)
        (error "Expected 0 sessions after Kill, got %S" sessions))
      (message "[PASS] 7. Session Kill + List verified (0 remaining)"))))

(provide 'vtermrs-server-e2e)
;;; vtermrs-server-e2e.el ends here
