;;; vtermrs-compat.el --- vterm.el compatibility layer -*- lexical-binding: t; -*-

;; Author: Tim Lee <hwiorn@gmail.com>
;; Version: 0.1.62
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

;;;###autoload
(defun vterm (&optional arg)
  "Create a new terminal using vtermrs backend.
If ARG is a string, switch to or create a vtermrs buffer with that name
(matching `emacs-libvterm' semantics).  With prefix ARG, prompt for shell."
  (interactive "P")
  (if (stringp arg)
      (let ((existing (get-buffer arg)))
        (if (and existing (with-current-buffer existing (derived-mode-p 'vtermrs-mode)))
            (progn (switch-to-buffer existing) existing)
          (let ((buf (vtermrs)))
            (when (buffer-live-p buf)
              (with-current-buffer buf
                (rename-buffer arg t)
                (setq-local vtermrs--keep-buffer-name t)))
            buf)))
    (vtermrs arg)))

;;;###autoload
(defun vterm-other-window (&optional arg)
  "Create or switch to a vtermrs terminal in another window.
If ARG is a string, use it as the buffer name."
  (interactive "P")
  (if (stringp arg)
      (let ((existing (get-buffer arg)))
        (if (and existing (with-current-buffer existing (derived-mode-p 'vtermrs-mode)))
            (progn (switch-to-buffer-other-window existing) existing)
          (let ((buf (vtermrs-other-window)))
            (when (buffer-live-p buf)
              (with-current-buffer buf
                (rename-buffer arg t)
                (setq-local vtermrs--keep-buffer-name t)))
            buf)))
    (vtermrs-other-window arg)))

(defalias 'vterm-mode 'vtermrs-mode)
(defalias 'vterm-send-key 'vtermrs-send-key)
(defalias 'vterm-send-string 'vtermrs-send-string)
(defalias 'vterm-send-return 'vtermrs-send-return)
(defalias 'vterm-copy-mode 'vtermrs-copy-mode)
(defalias 'vterm-yank-pop 'vtermrs-yank-pop)
(defalias 'vterm-copy-mode-done 'vtermrs-copy-mode-done)

;; Variable compatibility aliases for `vterm.el' users and third-party packages
(defun vtermrs-compat--alias-variable (old new)
  "Make OLD an alias of NEW, taking over a value that OLD already has."
  (when (boundp old)
    (let ((value (symbol-value old)))
      (if (memq old '(vterm-mode-hook vterm-exit-functions))
          (dolist (function (if (functionp value) (list value) value))
            (add-hook new function))
        (funcall (or (get new 'custom-set) #'set) new value)))
    (makunbound old))
  (defvaralias old new))

(unless (featurep 'vterm)
  (vtermrs-compat--alias-variable 'vterm-mode-map 'vtermrs-mode-map)
  (vtermrs-compat--alias-variable 'vterm-copy-mode-map 'vtermrs-copy-mode-map)
  (vtermrs-compat--alias-variable 'vterm-mode-hook 'vtermrs-mode-hook)
  (vtermrs-compat--alias-variable 'vterm-exit-functions 'vtermrs-exit-functions)
  (vtermrs-compat--alias-variable 'vterm-shell 'vtermrs-shell)
  (vtermrs-compat--alias-variable 'vterm-max-scrollback 'vtermrs-max-scrollback)
  (vtermrs-compat--alias-variable 'vterm-buffer-name 'vtermrs-buffer-name-format)
  (vtermrs-compat--alias-variable 'vterm-kill-buffer-on-exit 'vtermrs-kill-buffer-on-exit)
  (vtermrs-compat--alias-variable 'vterm-environment 'vtermrs-environment)
  (vtermrs-compat--alias-variable 'vterm-eval-cmds 'vtermrs-eval-cmds)
  (vtermrs-compat--alias-variable 'vterm-keymap-exceptions 'vtermrs-keymap-exceptions)
  ;; Since Emacs 30, for (derived-mode-p 'vterm-mode).
  (when (fboundp 'derived-mode-add-parents)
    (derived-mode-add-parents 'vtermrs-mode '(vterm-mode))))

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
  (defalias 'vterm-clear 'vtermrs-clear))
(unless (fboundp 'vterm-clear-scrollback)
  (defalias 'vterm-clear-scrollback 'vtermrs-clear-scrollback))
(unless (fboundp 'vterm-copy-mode-done)
  (defalias 'vterm-copy-mode-done 'vtermrs-copy-mode-done))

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
 (vterm-send-backspace "<backspace>") (vterm-send-delete "<delete>")
 (vterm-send-up "<up>") (vterm-send-down "<down>")
 (vterm-send-left "<left>") (vterm-send-right "<right>")
 (vterm-send-prior "<prior>") (vterm-send-next "<next>")
 (vterm-send-C-c "c" nil nil t) (vterm-send-C-d "d" nil nil t)
 (vterm-send-C-g "g" nil nil t) (vterm-send-C-l "l" nil nil t)
 (vterm-undo "_" nil nil t) (vterm-send-start "q" nil nil t) (vterm-send-stop "s" nil nil t))

(unless (fboundp 'vterm-next-prompt)
  (defalias 'vterm-next-prompt 'vtermrs-next-prompt)
  (defalias 'vterm-previous-prompt 'vtermrs-previous-prompt))

(unless (fboundp 'vterm-send-next-key)
  (defun vterm-send-next-key ()
    "Read a key and send it to the terminal, whatever it is bound to."
    (interactive)
    (dolist (key (vtermrs--translate-event-to-args (read-event)))
      (apply #'vtermrs-send-key key))))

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
