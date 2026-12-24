;;; vtermrs-evil.el --- Evil bindings for vtermrs -*- lexical-binding: t; no-byte-compile: t; -*-

;; Author: Tim Lee <hwiorn@gmail.com>
;; Version: 0.1.68
;; Keywords: terminals

;;; Commentary:

;; `vtermrs' loads this once evil is there, see `vtermrs-evil-bindings'.
;; evil-collection is not needed.  This is not compiled, as it needs the macros
;; of evil, which not everybody has.
;;
;; Insert state: keys go to the program, except ESC, which leaves the state, and
;; `vtermrs-keymap-exceptions'.  C-c C-z makes ESC go to the program too.
;; Normal state: commands that change text do so in the command line of the shell.
;; Copy mode is in normal state; RET copies, and q, i or a leave it.

;;; Code:

(require 'evil)
(require 'vtermrs)

(defvar vtermrs-detached-list-mode-map)
(defvar vtermrs-detached-log-mode-map)

;;; ESC

(defvar-local vtermrs-evil-send-escape nil
  "Non-nil means that ESC in insert state goes to the program.")

(defun vtermrs-evil-escape ()
  "Go to normal state, or send ESC to the program if that is chosen."
  (interactive)
  (if vtermrs-evil-send-escape
      (vtermrs-send-key "<escape>")
    (evil-normal-state)))

(defun vtermrs-evil-toggle-send-escape ()
  "Choose whether ESC goes to the program in this terminal, as vim in it needs."
  (interactive)
  (setq vtermrs-evil-send-escape (not vtermrs-evil-send-escape))
  (when (and vtermrs-evil-send-escape (not vtermrs-copy-mode))
    (evil-insert-state))
  (message "ESC goes to %s" (if vtermrs-evil-send-escape "the program" "evil")))

;;; Commands that start to insert

(defun vtermrs-evil--move-to (pos)
  "Move the cursor of the terminal to POS, or not at all if it cannot be there.
Rows can have spaces after the text, which are not there for the shell."
  (vtermrs-goto-cursor)
  (unless (vtermrs-goto-char (min pos (max (point) (vtermrs--line-end))))
    (vtermrs-goto-cursor)))

(defun vtermrs-evil--insert-at (pos)
  "Move the cursor of the terminal to POS, if it can be there, and insert."
  (vtermrs-evil--move-to pos)
  (evil-insert-state))

(defun vtermrs-evil-insert ()
  "Insert before point in the command line."
  (interactive)
  (vtermrs-evil--insert-at (point)))

(defun vtermrs-evil-append ()
  "Insert after point in the command line."
  (interactive)
  (vtermrs-evil--insert-at (1+ (point))))

(defun vtermrs-evil-insert-line ()
  "Insert at the start of the command line."
  (interactive)
  (vtermrs-goto-cursor)
  (vtermrs-evil--insert-at (vtermrs--command-start)))

(defun vtermrs-evil-append-line ()
  "Insert at the end of the command line."
  (interactive)
  (vtermrs-goto-cursor)
  (vtermrs-evil--insert-at (vtermrs--line-end)))

;;; Motions

(evil-define-motion vtermrs-evil-end-of-command ()
  "Move to the end of the line, with all rows that the terminal wrapped."
  :type exclusive
  (goto-char (vtermrs--line-end)))

(evil-define-motion vtermrs-evil-end-of-line (count)
  "Move to the last character of the row, or of the COUNT-1st one below.
Spaces after the text do not count, except before the cursor of the terminal."
  :type inclusive
  (evil-end-of-line count)
  (let ((start (line-beginning-position))
        (end (line-end-position))
        (cursor (vtermrs--terminal-cursor)))
    (goto-char end)
    (skip-chars-backward " " start)
    (let ((stop (vtermrs--line-end)))
      (when (or (and cursor (<= (point) cursor end)) (<= start stop (point)))
        (goto-char stop)))
    (unless (or (bolp) (evil-visual-state-p))
      (backward-char))))

(evil-define-motion vtermrs-evil-first-non-blank ()
  "Move to the start of the command, or to the first non-blank character."
  :type exclusive
  (if (vtermrs--in-command-p)
      (goto-char (vtermrs--command-start))
    (evil-first-non-blank)))

(evil-define-motion vtermrs-evil-goto-line (count)
  "Go to line COUNT, or to the cursor of the terminal."
  :jump t
  :type line
  (if count
      (evil-goto-line count)
    (vtermrs-goto-cursor)))

;;; Commands that change the command line

(defvar-local vtermrs-evil--undo-steps nil
  "How often the shell has to undo for each of the last deletions.
It undoes a single character at a time.")

(evil-define-operator vtermrs-evil-delete (beg end type register yank-handler)
  "Delete the text from BEG to END of TYPE in the command line.
Save it in REGISTER or the kill ring with YANK-HANDLER."
  (interactive "<R><x><y>")
  (pcase-let ((`(,start . ,stop)
               (save-excursion
                 (vtermrs-goto-cursor)
                 (cons (vtermrs--command-start) (vtermrs--line-end)))))
    (when (vtermrs--alt-screen-p)
      (user-error "A program shows its own screen"))
    ;; What is before the command, output or the prompt, stays.
    (when (or (<= end (if (= beg end) (1- start) start))
              (> beg stop))
      (user-error "This is not in the command line"))
    (if (eq type 'block)
        (progn
          (evil-yank beg end type register yank-handler)
          (let ((steps 0))
            (evil-apply-on-block (lambda (beg end)
                                   (setq steps (+ steps (vtermrs-delete-region beg end))))
                                 beg end nil)
            (push steps vtermrs-evil--undo-steps)))
      (vtermrs-goto-cursor)
      ;; A command has one line, whose rows evil takes for lines.
      (setq beg (if (eq type 'line) start (max beg start))
            end (if (eq type 'line) stop (min end stop)))
      ;; What the cursor cannot reach is not in the command, like a right prompt.
      (when (and (< beg end) (vtermrs-goto-char end))
        (setq end (min end (or (vtermrs--terminal-cursor) end))))
      (when (< beg end)
        (evil-yank beg end 'exclusive register yank-handler)
        (push (vtermrs-delete-region beg end) vtermrs-evil--undo-steps)))))

(evil-define-operator vtermrs-evil-delete-line (beg end type register yank-handler)
  "Delete to the end of the command."
  :motion vtermrs-evil-end-of-command
  (interactive "<R><x><y>")
  (vtermrs-evil-delete beg end type register yank-handler))

(evil-define-operator vtermrs-evil-delete-char (beg end type register)
  "Delete the character at point."
  :motion evil-forward-char
  (interactive "<R><x>")
  (vtermrs-evil-delete beg end type register))

(evil-define-operator vtermrs-evil-delete-backward-char (beg end type register)
  "Delete the character before point."
  :motion evil-backward-char
  (interactive "<R><x>")
  (vtermrs-evil-delete beg end type register))

(evil-define-operator vtermrs-evil-change (beg end type register yank-handler)
  "Delete the text from BEG to END and insert."
  (interactive "<R><x><y>")
  (vtermrs-evil-delete beg end type register yank-handler)
  (vtermrs-goto-cursor)
  (evil-insert-state))

(evil-define-operator vtermrs-evil-change-line (beg end type register yank-handler)
  "Delete to the end of the command and insert."
  :motion vtermrs-evil-end-of-command
  (interactive "<R><x><y>")
  (vtermrs-evil-change beg end type register yank-handler))

(evil-define-operator vtermrs-evil-substitute (beg end type register)
  "Delete the character at point and insert."
  :motion evil-forward-char
  (interactive "<R><x>")
  (vtermrs-evil-change beg end type register))

(evil-define-operator vtermrs-evil-change-whole-line (beg end type register)
  "Delete the command and insert."
  :motion evil-line
  :type line
  (interactive "<R><x>")
  (vtermrs-evil-change beg end type register))

(evil-define-operator vtermrs-evil-replace (beg end type char)
  "Replace each character from BEG to END with CHAR."
  :motion evil-forward-char
  (interactive "<R><C>")
  (when char
    (let ((count (vtermrs--terminal-characters beg end))
          (evil-was-yanked-without-register nil))
      (vtermrs-evil-delete beg end type ?_)
      (vtermrs-send-string (make-string count char))
      ;; To the last one of them.
      (vtermrs--send-keys-and-show "<left>" 1))))

;; So that cw does not delete the space after the word.
(add-to-list 'evil-change-commands #'vtermrs-evil-change)

(defun vtermrs-evil--paste (count register pos)
  "Paste the text of REGISTER, or the last kill, COUNT times at POS."
  (let ((text (if register (evil-get-register register) (current-kill 0))))
    (vtermrs-evil--move-to pos)
    (setq vtermrs-evil--undo-steps nil)
    (vtermrs-send-string (apply #'concat (make-list (or count 1) text)) t)))

(evil-define-command vtermrs-evil-paste-after (count &optional register)
  "Paste COUNT times after point in the command line, from REGISTER."
  :suppress-operator t
  (interactive "<c><x>")
  (vtermrs-evil--paste count register (1+ (point))))

(evil-define-command vtermrs-evil-paste-before (count &optional register)
  "Paste COUNT times before point in the command line, from REGISTER."
  :suppress-operator t
  (interactive "<c><x>")
  (vtermrs-evil--paste count register (point)))

(evil-define-command vtermrs-evil-paste-over (beg end type &optional register)
  "Replace the text from BEG to END of TYPE by that of REGISTER or the last kill."
  :suppress-operator t
  (interactive "<R><x>")
  (let ((text (if register (evil-get-register register) (current-kill 0))))
    (evil-exit-visual-state)
    (vtermrs-evil-delete beg end type ?_)
    (setq vtermrs-evil--undo-steps nil)
    (vtermrs-send-string text t)))

(defun vtermrs-evil-undo ()
  "Let the shell undo the last deletion, or what it takes for the last change."
  (interactive)
  (dotimes (_ (or (pop vtermrs-evil--undo-steps) 1))
    (vtermrs-send-key "_" nil nil t)))

;;; Copy mode

(defun vtermrs-evil-leave-copy-mode ()
  "Leave copy mode and insert."
  (interactive)
  (vtermrs-copy-mode -1))

(defun vtermrs-evil--copy-mode ()
  "Go to normal state in copy mode, and to insert state after it."
  (unless (evil-emacs-state-p)
    (if vtermrs-copy-mode
        (evil-normal-state)
      (evil-insert-state)))
  (evil-normalize-keymaps))

;;; Bindings

(defun vtermrs-evil--bind-insert-state (&rest _)
  "Send the keys to the program that evil has bindings for in insert state.
These are all that `vtermrs-mode-map' sends without evil."
  (dolist (key (append (mapcar #'string (remq ?\e (number-sequence 0 31)))
                       '([delete] [deletechar] [insert])))
    (let ((command (lookup-key vtermrs-mode-map key)))
      (evil-define-key* 'insert vtermrs-mode-map key
                        (cond ((keymapp command) nil)
                              ((commandp command) command)
                              ;; Not C-y of evil, but the one of Emacs.
                              ((equal key "\C-y") #'yank)))))
  (evil-define-key* 'insert vtermrs-mode-map
    [escape] #'vtermrs-evil-escape))

(defun vtermrs-evil--bind-other-states (&rest _)
  "Bind the commands of this file in normal and visual state."
  (evil-define-key* '(normal insert) vtermrs-mode-map
    (kbd "C-c C-z") #'vtermrs-evil-toggle-send-escape)
  (evil-define-key* 'normal vtermrs-mode-map
    "i" #'vtermrs-evil-insert
    "a" #'vtermrs-evil-append
    "I" #'vtermrs-evil-insert-line
    "A" #'vtermrs-evil-append-line
    "x" #'vtermrs-evil-delete-char
    "X" #'vtermrs-evil-delete-backward-char
    "d" #'vtermrs-evil-delete
    "D" #'vtermrs-evil-delete-line
    "c" #'vtermrs-evil-change
    "C" #'vtermrs-evil-change-line
    "s" #'vtermrs-evil-substitute
    "S" #'vtermrs-evil-change-whole-line
    "r" #'vtermrs-evil-replace
    "p" #'vtermrs-evil-paste-after
    "P" #'vtermrs-evil-paste-before
    "u" #'vtermrs-evil-undo
    "^" #'vtermrs-evil-first-non-blank
    "$" #'vtermrs-evil-end-of-line
    "G" #'vtermrs-evil-goto-line
    "[[" #'vtermrs-previous-prompt
    "]]" #'vtermrs-next-prompt
    "gk" #'vtermrs-previous-prompt
    "gj" #'vtermrs-next-prompt
    (kbd "RET") #'vtermrs-send-return
    [return] #'vtermrs-send-return)
  (evil-define-key* 'visual vtermrs-mode-map
    "d" #'vtermrs-evil-delete
    "x" #'vtermrs-evil-delete
    "$" #'vtermrs-evil-end-of-line
    "c" #'vtermrs-evil-change
    "s" #'vtermrs-evil-change
    "r" #'vtermrs-evil-replace
    "p" #'vtermrs-evil-paste-over
    "P" #'vtermrs-evil-paste-over)
  (evil-define-key* '(normal visual motion) vtermrs-copy-mode-map
    (kbd "RET") #'vtermrs-copy-mode-done
    [return] #'vtermrs-copy-mode-done
    "q" #'vtermrs-evil-leave-copy-mode)
  (evil-define-key* 'normal vtermrs-copy-mode-map
    "i" #'vtermrs-evil-leave-copy-mode
    "a" #'vtermrs-evil-leave-copy-mode
    "I" #'vtermrs-evil-leave-copy-mode
    "A" #'vtermrs-evil-leave-copy-mode
    "[[" #'vtermrs-previous-prompt
    "]]" #'vtermrs-next-prompt
    "gk" #'vtermrs-previous-prompt
    "gj" #'vtermrs-next-prompt))

(defun vtermrs-evil--bind-list (map)
  "Let the keys of MAP, of a list, count in normal state.
Those that evil needs to move get others: K for k, and gr for g."
  (evil-define-key* '(normal motion) map "q" #'quit-window)
  ;; Not the keys of its parents.
  (map-keymap-internal
   (lambda (event command)
     (when (and (characterp event) (commandp command))
       (evil-define-key* '(normal motion) map
         (pcase event
           (?k "K")
           (?g "gr")
           (_ (string event)))
         command)))
   map)
  (evil-define-key* '(normal motion) map "gg" #'evil-goto-first-line))

(defun vtermrs-evil--setup-session-list ()
  "Bind the keys of the list of sessions, which its mode defines."
  (vtermrs-evil--bind-list vtermrs-session-list-mode-map)
  (evil-normalize-keymaps))

(defun vtermrs-evil--start-to-insert ()
  "Forget what evil and this file note about the last change."
  (setq vtermrs-evil--undo-steps nil
        ;; Evil would delete the spaces of an empty row, which are not its own.
        evil-maybe-remove-spaces nil))

(defun vtermrs-evil--setup-buffer ()
  "Set what evil needs in a terminal."
  ;; The cursor of the terminal does not move with the state.
  (setq-local evil-move-cursor-back nil)
  ;; What is typed is another change.
  (add-hook 'evil-insert-state-entry-hook #'vtermrs-evil--start-to-insert nil t))

(vtermrs-evil--bind-insert-state)
(vtermrs-evil--bind-other-states)
(advice-add 'vtermrs--set-keymap-exceptions :after #'vtermrs-evil--bind-insert-state)
(add-hook 'vtermrs-mode-hook #'vtermrs-evil--setup-buffer)
(add-hook 'vtermrs-copy-mode-hook #'vtermrs-evil--copy-mode)
(add-hook 'vtermrs-session-list-mode-hook #'vtermrs-evil--setup-session-list)
(with-eval-after-load 'vtermrs-detached
  (vtermrs-evil--bind-list vtermrs-detached-list-mode-map)
  (vtermrs-evil--bind-list vtermrs-detached-log-mode-map))
;; With the compatibility layer, evil-collection binds in the same keymap.  Its
;; commands take a row of the screen for the line.
(with-eval-after-load 'evil-collection-vterm
  (advice-add 'evil-collection-vterm-setup :after #'vtermrs-evil--bind-other-states))

(provide 'vtermrs-evil)
;;; vtermrs-evil.el ends here
