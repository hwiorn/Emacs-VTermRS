;;; vtermrs-compat.el --- vterm.el compatibility layer -*- lexical-binding: t; -*-

;; Author: Tim Lee <hwiorn@gmail.com>
;; Version: 0.1.64
;; Package-Requires: ((emacs "27.1") (vtermrs "0.1.0"))
;; Keywords: terminals
;; URL: https://github.com/user/emacs-vtermrs

;;; Commentary:

;; Provides `vterm' command using the vtermrs Rust backend.
;; Can coexist with C vterm-module - this just overrides the `vterm' command.
;; Adds minimal compatibility bindings for vterm--* helpers used by benchmarks.
;;
;; Usage:
;;   (require 'vtermrs-compat)
;;   (vterm)  ; runs vtermrs

;;; Code:

(require 'vtermrs)

;; The names of vterm.el for what vtermrs has no option of its own.
(defgroup vterm nil
  "Settings of vterm.el that work with vtermrs."
  :group 'vtermrs)

(defcustom vterm-buffer-name "*vterm*"
  "Name of the terminal that `vterm' opens and returns to.
With a number, the terminal has this name followed by the number."
  :type 'string
  :group 'vterm)

(defcustom vterm-buffer-name-string nil
  "Format for the names of terminals that follow the title, or nil.
It has one `%s', for the title that the shell or a program sets."
  :type '(choice (const :tag "Keep the name" nil) string)
  :group 'vterm)

(defcustom vterm-copy-exclude-prompt t
  "Non-nil means that `vterm-copy-mode-done' copies a line without its prompt."
  :type 'boolean
  :group 'vterm)

(defcustom vterm-clear-scrollback-when-clearing nil
  "Non-nil means that `vterm-clear' clears the scrollback too."
  :type 'boolean
  :group 'vterm)

(defun vtermrs-compat--name-buffer (name)
  "Give this terminal NAME, which titles change only with `vterm-buffer-name-string'."
  (rename-buffer name t)
  (if (not vterm-buffer-name-string)
      (setq-local vtermrs--keep-buffer-name t)
    (setq-local vtermrs-buffer-name-function
                (lambda (info)
                  (let ((title (plist-get info :title)))
                    (if (member title '(nil ""))
                        (buffer-name)
                      (format vterm-buffer-name-string title)))))))

(defvar-local vtermrs-compat--name nil
  "The name that was asked for this terminal, and the one that it got.
These differ if another buffer had the former.")

(defun vtermrs-compat--find (name)
  "Return the terminal for NAME, or nil."
  (let ((buffer (get-buffer name)))
    (if (and buffer (with-current-buffer buffer (derived-mode-p 'vtermrs-mode)))
        buffer
      (and buffer
           (cl-find-if (lambda (other)
                         (equal (buffer-local-value 'vtermrs-compat--name other)
                                (cons name (buffer-name other))))
                       (buffer-list))))))

(defun vterm--internal (pop-to-buffer-function &optional arg)
  "Go to the terminal for ARG, or create it, as `vterm' describes.
POP-TO-BUFFER-FUNCTION shows its buffer, which this returns."
  (let* ((new (and arg (not (stringp arg)) (not (numberp arg))))
         (name (cond ((stringp arg) arg)
                     ((numberp arg) (format "%s<%d>" vterm-buffer-name arg))
                     (t vterm-buffer-name)))
         (buffer (and (not new) (vtermrs-compat--find name))))
    (when (and buffer
               (with-current-buffer buffer
                 (if vtermrs--server-mode
                     (equal vtermrs--server-ended "exited")
                   (not (vtermrs--process-live-p)))))
      ;; It has ended.  Its output stays, but the name goes to the new terminal.
      (with-current-buffer buffer
        (setq vtermrs-compat--name nil)
        (when (equal (buffer-name) name)
          (rename-buffer (generate-new-buffer-name name))))
      (setq buffer nil))
    (unless buffer
      ;; Only the plain command may go back to a session of the server: others
      ;; ask for a terminal of their own.
      (let ((vtermrs-auto-reattach (and (null arg) vtermrs-auto-reattach)))
        ;; `display-buffer-alist' may tell where to show it, by its name.
        (setq buffer (save-window-excursion (vtermrs))))
      (when (buffer-live-p buffer)
        (with-current-buffer buffer
          (vtermrs-compat--name-buffer name)
          (unless new
            (setq vtermrs-compat--name (cons name (buffer-name)))))))
    (when (buffer-live-p buffer)
      (funcall pop-to-buffer-function buffer))
    buffer))

;;;###autoload
(defun vterm (&optional arg)
  "Go to the terminal named `vterm-buffer-name', or create it.
A number ARG means the terminal with that number, and a string the one with
that name.  Any other prefix ARG creates a new terminal."
  (interactive "P")
  (vterm--internal #'pop-to-buffer-same-window arg))

;;;###autoload
(defun vterm-other-window (&optional arg)
  "Go to a terminal, or create it, in another window.  ARG is as for `vterm'."
  (interactive "P")
  (vterm--internal #'pop-to-buffer arg))

(defun vterm-mode ()
  "Make the current buffer a terminal and start `vtermrs-shell' in it.
Packages like multi-vterm create their terminals with this."
  (interactive)
  (unless (and (derived-mode-p 'vtermrs-mode) (vtermrs--process-running-p))
    (vtermrs-mode)
    (setq-local vtermrs--keep-buffer-name t)
    (vtermrs--start-shell vtermrs-shell)))

(defalias 'vterm-send-key 'vtermrs-send-key)
(defalias 'vterm-send-string 'vtermrs-send-string)
(defalias 'vterm-send-return 'vtermrs-send-return)
(defalias 'vterm-copy-mode 'vtermrs-copy-mode)
(defalias 'vterm-yank-pop 'vtermrs-yank-pop)

(defun vterm-copy-mode-done (arg)
  "Copy the region, or the line of point without one, and leave `vterm-copy-mode'.
Of a line, `vterm-copy-exclude-prompt' says whether the prompt is copied;
prefix ARG reverses that."
  (interactive "P")
  (unless vtermrs-copy-mode
    (user-error "This works only in vterm-copy-mode"))
  (unless (use-region-p)
    (let* ((start (vterm--get-beginning-of-line))
           (end (vterm--get-end-of-line))
           (cursor (vtermrs-compat--cursor))
           (prompt (and (if vterm-copy-exclude-prompt (not arg) arg)
                        (if-let* ((marked (vtermrs--prompt-positions)))
                            (cl-find-if (lambda (pos) (<= start pos end)) marked)
                          ;; Without marks, a prompt can only be told from
                          ;; output where the command is being edited.
                          (and cursor (<= start cursor end)
                               (save-excursion (goto-char end) (vterm-get-prompt-point)))))))
      (kill-ring-save (or prompt start) end)))
  (vtermrs-copy-mode-done nil))

;; Variable compatibility aliases for `vterm.el' users and third-party packages
(defun vtermrs-compat--alias-variable (old new)
  "Make OLD an alias of NEW, taking over a value that OLD already has."
  (when (boundp old)
    (let ((value (symbol-value old)))
      (if (memq old '(vterm-mode-hook vterm-copy-mode-hook vterm-exit-functions))
          (dolist (function (if (functionp value) (list value) value))
            (add-hook new function))
        (funcall (or (get new 'custom-set) #'set) new value)))
    (makunbound old))
  (defvaralias old new))

(unless (featurep 'vterm)
  (vtermrs-compat--alias-variable 'vterm-mode-map 'vtermrs-mode-map)
  (vtermrs-compat--alias-variable 'vterm-copy-mode-map 'vtermrs-copy-mode-map)
  (vtermrs-compat--alias-variable 'vterm-mode-hook 'vtermrs-mode-hook)
  (vtermrs-compat--alias-variable 'vterm-copy-mode 'vtermrs-copy-mode)
  (vtermrs-compat--alias-variable 'vterm-copy-mode-hook 'vtermrs-copy-mode-hook)
  (vtermrs-compat--alias-variable 'vterm-exit-functions 'vtermrs-exit-functions)
  (vtermrs-compat--alias-variable 'vterm-shell 'vtermrs-shell)
  (vtermrs-compat--alias-variable 'vterm-max-scrollback 'vtermrs-max-scrollback)
  (vtermrs-compat--alias-variable 'vterm-tramp-shells 'vtermrs-tramp-shells)
  (vtermrs-compat--alias-variable 'vterm-term-environment-variable
                                  'vtermrs-term-environment-variable)
  (vtermrs-compat--alias-variable 'vterm-kill-buffer-on-exit 'vtermrs-kill-buffer-on-exit)
  (vtermrs-compat--alias-variable 'vterm-environment 'vtermrs-environment)
  (vtermrs-compat--alias-variable 'vterm-eval-cmds 'vtermrs-eval-cmds)
  (vtermrs-compat--alias-variable 'vterm-keymap-exceptions 'vtermrs-keymap-exceptions)
  ;; For (derived-mode-p 'vterm-mode).
  (if (fboundp 'derived-mode-add-parents)
      (derived-mode-add-parents 'vtermrs-mode '(vterm-mode))
    (put 'vtermrs-mode 'derived-mode-parent 'vterm-mode)))

(defun vtermrs-compat--as-vterm-mode (function &rest args)
  "Call FUNCTION with ARGS so that it takes this terminal for one of vterm."
  (if (derived-mode-p 'vtermrs-mode)
      (let ((major-mode 'vterm-mode))
        (apply function args))
    (apply function args)))

;; multi-vterm forgets a killed terminal only if `major-mode' is `vterm-mode',
;; and otherwise fails to switch to it later.
(with-eval-after-load 'multi-vterm
  (advice-add 'multi-vterm-kill-buffer-hook :around #'vtermrs-compat--as-vterm-mode))

;; Compatibility bindings for vterm--* helpers (used in benchmarks/tests)
(unless (fboundp 'vterm--new)
  (defalias 'vterm--new 'vtermrs--new))

(unless (fboundp 'vterm--write-input)
  (defalias 'vterm--write-input 'vtermrs--write-input))

(unless (fboundp 'vterm--update)
  (defalias 'vterm--update 'vtermrs--update))
(unless (fboundp 'vterm--redraw)
  (defalias 'vterm--redraw 'vtermrs--redraw))
(unless (fboundp 'vterm--redraw-diff)
  (defalias 'vterm--redraw-diff 'vtermrs--redraw-diff))
(unless (fboundp 'vterm--redraw-char-diff)
  (defalias 'vterm--redraw-char-diff 'vtermrs--redraw-char-diff))
(unless (fboundp 'vterm--redraw-force)
  (defalias 'vterm--redraw-force 'vtermrs--redraw-force))
(unless (fboundp 'vterm--set-size)
  (defalias 'vterm--set-size 'vtermrs--set-size))
(unless (fboundp 'vterm--get-prerendered-frame)
  (defalias 'vterm--get-prerendered-frame 'vtermrs--get-prerendered-frame))
(unless (fboundp 'vterm--poll-events)
  (defalias 'vterm--poll-events 'vtermrs--poll-events))
(unless (fboundp 'vterm-yank)
  (defalias 'vterm-yank 'vtermrs-yank))
(unless (fboundp 'vterm-clear)
  (defun vterm-clear (&optional arg)
    "Clear the screen, and with `vterm-clear-scrollback-when-clearing' all.
Prefix ARG reverses that option."
    (interactive "P")
    (vtermrs-clear (if vterm-clear-scrollback-when-clearing (not arg) arg))))
(unless (fboundp 'vterm-clear-scrollback)
  (defalias 'vterm-clear-scrollback 'vtermrs-clear-scrollback))

;; Commands and functions of vterm.el that other packages call
(unless (fboundp 'vterm-insert)
  (defun vterm-insert (&rest contents)
    "Send CONTENTS, strings or characters, to the terminal as pasted text."
    (vtermrs-send-string (mapconcat (lambda (content)
                                      (if (characterp content) (string content) content))
                                    contents "")
                         t)))

(defmacro vtermrs-compat--define-key-commands (&rest commands)
  "Define COMMANDS, each (NAME . ARGUMENTS of `vtermrs-send-key')."
  `(progn
     ,@(mapcar (lambda (command)
                 `(unless (fboundp ',(car command))
                    (defun ,(car command) ()
                      ,(format "Send `%s' to the terminal." (cadr command))
                      (interactive)
                      (vtermrs-send-key ,@(cdr command)))))
               commands)))

(vtermrs-compat--define-key-commands
 (vterm-send-escape "<escape>") (vterm-send-tab "<tab>") (vterm-send-space " ")
 (vterm-send-backspace "<backspace>") (vterm-send-meta-backspace "<backspace>" nil t) (vterm-send-delete "<delete>")
 (vterm-send-ctrl-delete "<delete>" nil nil t)
 (vterm-send-meta-dot "." nil t) (vterm-send-meta-comma "," nil t)
 (vterm-send-up "<up>") (vterm-send-down "<down>")
 (vterm-send-left "<left>") (vterm-send-right "<right>")
 (vterm-send-prior "<prior>") (vterm-send-next "<next>")
 (vterm-send-C-c "c" nil nil t) (vterm-send-C-d "d" nil nil t)
 (vterm-send-C-g "g" nil nil t) (vterm-send-C-l "l" nil nil t)
 (vterm-undo "_" nil nil t) (vterm-send-start "q" nil nil t) (vterm-send-stop "s" nil nil t))

(unless (fboundp 'vterm-next-prompt)
  (defalias 'vterm-next-prompt 'vtermrs-next-prompt)
  (defalias 'vterm-previous-prompt 'vtermrs-previous-prompt))

(unless (fboundp 'vterm-send)
  (defun vterm-send (key)
    "Send KEY, anything that `kbd' understands, to the terminal."
    (dolist (event (listify-key-sequence (kbd key)))
      (dolist (args (vtermrs--translate-event-to-args event))
        (apply #'vtermrs-send-key args)))))

(defalias 'vterm--translate-event-to-args 'vtermrs--translate-event-to-args)
(defalias 'vterm--bookmark-handler 'vtermrs-bookmark-handler)

(unless (fboundp 'vterm-send-next-key)
  (defun vterm-send-next-key ()
    "Read a key and send it to the terminal, whatever it is bound to."
    (interactive)
    (dolist (key (vtermrs--translate-event-to-args (read-event)))
      (apply #'vtermrs-send-key key))))

;; What evil-collection and similar packages use to edit the command line.
(unless (fboundp 'vterm--self-insert)
  (defalias 'vterm--self-insert 'vtermrs--self-insert))

(defun vtermrs-compat--cursor ()
  "Return the position of the cursor of the terminal, or nil."
  (let ((cursor (or (and vtermrs--server-mode vtermrs--server-cursor-point)
                    (and vtermrs--term
                         (save-excursion
                           (save-restriction
                             (widen)
                             (with-silent-modifications
                               ;; An older module does nothing here.
                               (and (vtermrs--reset-point vtermrs--term) (point))))))
                    vtermrs--last-cursor-point)))
    (and cursor (<= (point-min) cursor (point-max)) cursor)))

(defun vterm-reset-cursor-point ()
  "Move point to the cursor of the terminal."
  (interactive)
  (let ((cursor (vtermrs-compat--cursor)))
    (when cursor
      (goto-char cursor))))

(unless (featurep 'vterm)
  (defvaralias 'vterm--process 'vtermrs--process)
  (defvaralias 'vterm--term 'vtermrs--term))

(defun vtermrs-compat--wrapped-p ()
  "Return non-nil if the terminal wrapped the row of point into the next one."
  (let ((line (line-number-at-pos nil t)))
    (assq line
          (cond (vtermrs--server-mode
                 (vtermrs--server-wrapped-lines (line-beginning-position)
                                                (min (point-max) (1+ (line-end-position)))))
                ((and (user-ptrp vtermrs--term) (fboundp 'vtermrs--wrapped-lines))
                 (vtermrs--wrapped-lines vtermrs--term line (1+ line)))))))

(defun vterm-get-prompt-point ()
  "Return the end of the last prompt before point.
If the shell marks no prompts, look for what is like one in the line of point,
or return its start."
  (or (car (last (cl-remove-if (lambda (pos) (> pos (point))) (vtermrs--prompt-positions))))
      (save-excursion
        (goto-char (vterm--get-beginning-of-line))
        (if (looking-at "\\(?:([[:alnum:]-]+)\\|[^#$%>❯➜λ\n]*[#$%>❯➜λ]+\\) ")
            (match-end 0)
          (point)))))

(defalias 'vterm--get-prompt-point 'vterm-get-prompt-point)

(defun vterm--get-beginning-of-line (&optional pos)
  "Return the start of the line of POS, or of point.
All rows of a line that the terminal wrapped belong to it."
  (save-excursion
    (when pos (goto-char pos))
    (forward-line 0)
    (while (and (not (bobp))
                (save-excursion (forward-line -1) (vtermrs-compat--wrapped-p)))
      (forward-line -1))
    (point)))

(defun vterm--get-end-of-line (&optional pos)
  "Return the end of the text in the line of POS, or of point.
All rows of a line that the terminal wrapped belong to it.  Spaces count only up
to the cursor of the terminal."
  (save-excursion
    (when pos (goto-char pos))
    (while (and (vtermrs-compat--wrapped-p) (zerop (forward-line 1))))
    (let ((beg (line-beginning-position))
          (end (line-end-position))
          (cursor (vtermrs-compat--cursor)))
      (goto-char end)
      (skip-chars-backward " " beg)
      (if (and cursor (<= (point) cursor end))
          cursor
        (point)))))

(defun vterm-check-proc (&optional buffer)
  "Return non-nil if the shell of BUFFER, or of the current buffer, runs."
  (process-live-p (buffer-local-value 'vtermrs--process (or buffer (current-buffer)))))

(defun vterm-yank-primary ()
  "Send the primary selection to the terminal, at point if that is possible."
  (interactive)
  (let ((text (gui-get-primary-selection)))
    (when (and text (not (string-empty-p text)))
      (vterm-goto-char (point))
      (let ((kill-ring (list text)) (kill-ring-yank-pointer nil)
            (interprogram-paste-function nil))
        (vtermrs-yank)))))

(defalias 'vterm-xterm-paste 'vtermrs-xterm-paste)
(defalias 'vterm-send-ctrl-slash 'vtermrs-send-ctrl-slash)

(defun vterm-beginning-of-line ()
  "Move point to the start of the command, or of the line."
  (interactive "^")
  (let ((prompt (vterm-get-prompt-point)))
    (goto-char (if (> (point) prompt)
                   prompt
                 (vterm--get-beginning-of-line)))))

(defun vterm-end-of-line ()
  "Move point to the end of the line."
  (interactive "^")
  (goto-char (vterm--get-end-of-line)))

(defun vterm-cursor-in-command-buffer-p (&optional pos)
  "Return non-nil if POS, or point, is in the command that is being edited."
  (save-excursion
    (let ((pos (or pos (point))))
      (vterm-reset-cursor-point)
      (<= (vterm-get-prompt-point) pos))))

(defun vtermrs-compat--characters (start end)
  "Return how many characters the terminal has between START and END.
The ends of rows do not count, but the spaces that a wrapped row ends with do."
  (let ((text (filter-buffer-substring start end)))
    (- (length text) (cl-count ?\n text))))

(defun vtermrs-compat--send-keys (key count)
  "Send KEY to the terminal COUNT times and show what that does."
  (dotimes (_ count)
    (vtermrs-send-key key))
  (when (and (> count 0) vtermrs--process (process-live-p vtermrs--process))
    (accept-process-output vtermrs--process 0.1)
    (setq vtermrs--render-pending t)
    (vtermrs--do-render)))

(defun vterm--get-cursor-point ()
  "Return the position of the cursor of the terminal."
  (vtermrs-compat--cursor))

(defun vtermrs-compat--move-cursor (key)
  "Send KEY, and return non-nil if that moved the cursor.  Point goes there."
  (let ((before (vtermrs-compat--cursor)))
    (vtermrs-compat--send-keys key 1)
    (vterm-reset-cursor-point)
    (not (eql before (vtermrs-compat--cursor)))))

(defun vterm--forward-char ()
  "Move the cursor of the terminal right, and return non-nil if it moved."
  (vtermrs-compat--move-cursor "<right>"))

(defun vterm--backward-char ()
  "Move the cursor of the terminal left, and return non-nil if it moved."
  (vtermrs-compat--move-cursor "<left>"))

(defun vterm-goto-char (pos)
  "Move the cursor of the terminal to POS in the command that is being edited.
Return non-nil if that is possible."
  (when (vterm-cursor-in-command-buffer-p pos)
    (vterm-reset-cursor-point)
    (let ((cursor (point)))
      (if (< pos cursor)
          (vtermrs-compat--send-keys "<left>" (vtermrs-compat--characters pos cursor))
        (vtermrs-compat--send-keys "<right>" (vtermrs-compat--characters cursor pos))))
    t))

(defun vterm-delete-region (start end)
  "Delete the text from START to END in the command that is being edited."
  (let ((count (vtermrs-compat--characters start end)))
    (when (vterm-goto-char start)
      (vtermrs-compat--send-keys "<delete>" count))))

;; Packages advise these two, to see or delay the output and to keep the size.
;; So terminals have to call them by these names.
(unless (featurep 'vterm)
  (defun vterm--filter (process input)
    "Handle the output INPUT of PROCESS."
    (vtermrs--filter process input))

  (defun vterm--window-adjust-process-window-size (_process windows)
    "Return the size (WIDTH . HEIGHT) for a terminal shown in WINDOWS."
    (let ((size (vtermrs--size-for-windows windows 500 1000)))
      (cons (cdr size) (car size))))

  (setq vtermrs--process-filter #'vterm--filter
        vtermrs--adjust-size-function #'vterm--window-adjust-process-window-size))

;; Packages that require vterm get this layer instead.
(unless (featurep 'vterm)
  (provide 'vterm))

;; Minimal buffer helpers for benchmarks (match C vterm signatures loosely)
(unless (fboundp 'vterm--goto-line)
  (defun vterm--goto-line (&rest args)
    (let* ((raw (car args))
           (line (max 1 (if (integerp raw) raw 1))))
      (goto-char (point-min))
      (forward-line (1- line)))))

(unless (fboundp 'vterm--delete-lines)
  (defun vterm--delete-lines (&rest args)
    (let* ((raw-line (nth 0 args))
           (raw-count (nth 1 args))
           (line (max 1 (if (integerp raw-line) raw-line 1)))
           (count (max 0 (if (integerp raw-count) raw-count 1))))
      (save-excursion
        (goto-char (point-min))
        (when (and (> count 0)
                   (zerop (forward-line (1- line)))
                   (not (eobp)))
          (let* ((inhibit-read-only t)
                 (start (line-beginning-position))
                 (rem (forward-line count))
                 (end (if (> rem 0) (point-max) (point))))
            (delete-region start end)))))))

(unless (fboundp 'vterm--insert)
  (defun vterm--insert (&rest args)
    ;; Insert all string args; ignore non-strings.
    (let ((inhibit-read-only t))
      (dolist (a args)
        (when (stringp a)
          (insert a))))))

(provide 'vtermrs-compat)

;;; vtermrs-compat.el ends here
