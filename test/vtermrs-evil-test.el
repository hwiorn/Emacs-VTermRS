;;; vtermrs-evil-test.el --- Evil in terminals -*- lexical-binding: t -*-

;;; Commentary:

;; Types keys of evil in a real shell.  Evil has to be in `load-path'.  With
;; VTERMRS_EVIL_SETUP=compat the layer for vterm is loaded too, and with
;; VTERMRS_EVIL_SETUP=collection evil-collection as well.  VTERMRS_TEST_BACKEND
;; is a backend, or "server" for a session of the running server.
;; See .github/workflows/test.yml.

;;; Code:

(require 'ert)
(require 'cl-lib)
(defvar evil-want-keybinding)
(defvar evil-want-integration)
(defconst vtermrs-evil-test--setup (or (getenv "VTERMRS_EVIL_SETUP") ""))
(setq evil-want-keybinding (not (equal vtermrs-evil-test--setup "collection"))
      evil-want-integration t)
(require 'evil)
(evil-mode 1)
(require 'vtermrs)
(unless (equal vtermrs-evil-test--setup "")
  (require 'vtermrs-compat))
(when (equal vtermrs-evil-test--setup "collection")
  (require 'evil-collection)
  (evil-collection-init '(vterm)))

(defun vtermrs-evil-test--line ()
  "Return the line of the cursor, with all its rows."
  (save-excursion
    (vtermrs-goto-cursor)
    (string-trim-right (filter-buffer-substring (vtermrs--line-start) (vtermrs--line-end)))))

(defun vtermrs-evil-test--wait (predicate)
  "Handle output until PREDICATE returns non-nil, for some seconds at most."
  (let ((end (+ (float-time) 5)))
    (while (progn
             (accept-process-output nil 0.02)
             (when vtermrs--term
               (setq vtermrs--render-pending t)
               (vtermrs--do-render))
             (and (not (funcall predicate)) (< (float-time) end))))))

(defun vtermrs-evil-test--check (keys line &optional state)
  "Type KEYS, and check that LINE is then in the terminal, and the STATE of evil."
  (execute-kbd-macro (kbd keys))
  (vtermrs-evil-test--wait (lambda () (equal (vtermrs-evil-test--line) line)))
  (should (equal (list keys (vtermrs-evil-test--line)) (list keys line)))
  (when state
    (should (equal (list keys evil-state) (list keys state)))))

(defun vtermrs-evil-test--fresh (command)
  "Replace the command line by COMMAND, with the cursor at its end in normal state."
  (evil-insert-state)
  (vtermrs-goto-cursor)
  (vtermrs-send-string "\C-e\C-u")
  (vtermrs-evil-test--wait (lambda () (equal (vtermrs-evil-test--line) "$")))
  (vtermrs-send-string command)
  (vtermrs-evil-test--wait
   (lambda () (equal (vtermrs-evil-test--line) (concat "$ " command))))
  (vtermrs-goto-cursor)
  (evil-normal-state))

(defmacro vtermrs-evil-test--with-shell (&rest body)
  "Run BODY in a terminal with bash, whose prompt is a dollar sign."
  (declare (indent 0))
  `(let* ((vtermrs-shell "/bin/bash --norc --noprofile")
          (vtermrs-confirm-kill-processes nil)
          (kill-ring nil) (interprogram-cut-function nil) (interprogram-paste-function nil)
          (backend (or (getenv "VTERMRS_TEST_BACKEND") "libvtermrs"))
          (vtermrs-backend (if (equal backend "server") 'libvtermrs (intern backend)))
          ;; In batch mode the window has a few columns in some versions of Emacs.
          (buffer (cl-letf (((symbol-function 'vtermrs--window-columns) (lambda (_) 79))
                            ((symbol-function 'vtermrs--window-lines) (lambda (_) 22)))
                    (if (equal backend "server")
                        (vtermrs--server-mode-create (vtermrs--server-create-session))
                      (vtermrs-direct)))))
     (unwind-protect
         (with-current-buffer buffer
           (switch-to-buffer buffer)
           (vtermrs-send-string "PS1='$ '; clear\n")
           (vtermrs-evil-test--wait (lambda () (equal (vtermrs-evil-test--line) "$")))
           ,@body)
       (kill-buffer buffer))))

(ert-deftest vtermrs-evil-right-prompt ()
  "What the shell shows at the right of the command is not in it."
  (skip-unless (executable-find "zsh"))
  (vtermrs-evil-test--with-shell
    (vtermrs-send-string "exec zsh -f\n")
    (vtermrs-evil-test--wait (lambda () (string-match-p "%" (vtermrs-evil-test--line))))
    (vtermrs-send-string "bindkey -e; PS1='$ '; RPROMPT='main 12:34'; clear\n")
    (let ((command (lambda () (car (split-string (vtermrs-evil-test--line) "  +")))))
      (pcase-dolist (`(,keys ,want)
                     '(("b D" "$ echo one") ("b d w" "$ echo one") ("0 w w d $" "$ echo")
                       ("0 w A X" "$ echo one twoX") ("$ x" "$ echo one tw")))
        (evil-insert-state)
        (vtermrs-send-string "\C-e\C-u")
        (vtermrs-evil-test--wait (lambda () (string-match-p "\\`\\$ *main" (vtermrs-evil-test--line))))
        (vtermrs-send-string "echo one two")
        (vtermrs-evil-test--wait (lambda () (equal (funcall command) "$ echo one two")))
        (vtermrs-goto-cursor)
        (evil-normal-state)
        (execute-kbd-macro (kbd keys))
        (vtermrs-evil-test--wait (lambda () (equal (funcall command) want)))
        (should (equal (list keys (funcall command)) (list keys want)))))))

(ert-deftest vtermrs-evil-colored-suggestion ()
  "What fish suggests is not in the command, whatever color a theme gives it."
  (skip-unless (executable-find "fish"))
  (vtermrs-evil-test--with-shell
    (vtermrs-send-string "exec fish --no-config --private\n")
    (vtermrs-evil-test--wait (lambda () (string-match-p ">" (vtermrs-evil-test--line))))
    (vtermrs-send-string "function fish_prompt; echo -n '$ '; end; set -g fish_color_autosuggestion 6272a4; clear\n")
    (vtermrs-evil-test--wait (lambda () (equal (vtermrs-evil-test--line) "$")))
    (vtermrs-send-string "echo hello world\n")
    (let ((row (lambda () (save-excursion
                            (vtermrs-goto-cursor)
                            (string-trim-right
                             (buffer-substring-no-properties (line-beginning-position) (line-end-position)))))))
      (vtermrs-evil-test--wait (lambda () (equal (funcall row) "$")))
      (pcase-dolist (`(,keys ,want) '(("A X" "$ echo hX") ("a X" "$ echo hX") ("b D" "$ echo")))
        (evil-insert-state)
        (vtermrs-send-string "\C-a\C-k")
        (vtermrs-evil-test--wait (lambda () (equal (funcall row) "$")))
        (vtermrs-send-string "echo h")
        (vtermrs-evil-test--wait (lambda () (equal (funcall row) "$ echo hello world")))
        (should (equal (funcall row) "$ echo hello world"))
        (vtermrs-goto-cursor)
        (evil-normal-state)
        ;; As in a new terminal, where the color is not known.
        (setq vtermrs--suggestion-color nil)
        (execute-kbd-macro (kbd keys))
        (vtermrs-evil-test--wait (lambda () (equal (funcall row) want)))
        (should (equal (list keys (funcall row)) (list keys want)))))))

(ert-deftest vtermrs-evil-insert-state ()
  "Keys go to the shell in insert state."
  (vtermrs-evil-test--with-shell
    (should (eq evil-state 'insert))
    (vtermrs-evil-test--check "e c h o SPC a b c" "$ echo abc")
    (vtermrs-evil-test--check "C-a X" "$ Xecho abc")
    (vtermrs-evil-test--check "C-d" "$ Xcho abc")
    (vtermrs-evil-test--check "C-e C-w" "$ Xcho")
    (vtermrs-evil-test--check "C-a C-k" "$")
    (vtermrs-evil-test--check "C-y" (if (equal vtermrs-evil-test--setup "collection")
                                        "$ Xcho"
                                      "$")
                              'insert)))

(ert-deftest vtermrs-evil-normal-state ()
  "Commands of normal state change the command line."
  (vtermrs-evil-test--with-shell
    (pcase-dolist
        (`(,command . ,steps)
         `(("echo one two three"
            ("b b" "$ echo one two three" normal) ("d w" "$ echo one three")
            ("u" "$ echo one two three") ("0 w w x" "$ echo ne two three")
            ("D" "$ echo") ("p" "$ echo ne two three"))
           ("echo one two three"
            ("b i X <escape>" "$ echo one two Xthree" normal)
            ("A SPC e n d <escape>" "$ echo one two Xthree end")
            ("I Y <escape>" "$ Yecho one two Xthree end")
            ("^ x" "$ echo one two Xthree end")
            ("w c w N E W <escape>" "$ echo NEW two Xthree end" normal))
           ("abc" ("a Z <escape>" "$ abcZ") ("$ X" "$ abZ") ("0 w l r q" "$ aqZ"))
           ("abc def" ("0 w w 3 x" "$ abc") ("0 w s Q W <escape>" "$ QWbc"))
           ("one two" ("0 w \" a d w" "$ two") ("$ \" a P" "$ twone o"))
           ("one two" ("0 w v e d" "$  two"))
           ("one two" ("0 w v e y w v e p" "$ one one"))
           ("one two three" ("0 w w d $" "$ one"))
           ("one two three" ("0 w w v $ d" "$ one"))
           ("one two" ("S n e w <escape>" "$ new" normal))
           ("echo 한글 단어 end" ("0 w w d w" "$ echo 단어 end") ("x" "$ echo 어 end"))
           ;; Bash itself leaves marks behind when it moves such text to the left.
           ("echo ภาษา ไทย ที่นี่" ("0 W W W D" "$ echo ภาษา"))
           ;; Wezterm, also in the server, gives such text other widths than the shell.
           ,@(unless (member (getenv "VTERMRS_TEST_BACKEND") '("wezterm" "server"))
               '(("echo हिन्दी भाषा नमस्ते" ("0 W W W D" "$ echo हिन्दी"))))
           ("echo مرحبا بالعالم لغة" ("0 W W W i Z <escape>" "$ echo مرحبا Zبالعالم لغة"))
           ("echo 😀 🚀 🎉" ("0 W W W D" "$ echo 😀"))))
      (vtermrs-evil-test--fresh command)
      (dolist (step steps)
        (apply #'vtermrs-evil-test--check step)))
    ;; The rows of a wrapped command are one line.
    (let ((long (concat "echo " (mapconcat #'number-to-string (number-sequence 1000 1030) " "))))
      (vtermrs-evil-test--fresh long)
      (vtermrs-evil-test--check "d d" "$")
      (vtermrs-evil-test--fresh long)
      (goto-char (vtermrs--command-start))
      (vtermrs-evil-test--check "w D" "$ echo")
      (vtermrs-evil-test--check "u" (concat "$ " long))
      ;; From the prompt on, only the command is deleted.
      (goto-char (vtermrs--line-start))
      (vtermrs-evil-test--check "D" "$")
      (vtermrs-evil-test--check "u" (concat "$ " long))
      (vtermrs-evil-test--check "c c l s <escape>" "$ ls" 'normal))))

(ert-deftest vtermrs-evil-output-is-not-changed ()
  "Commands on the output of programs change nothing."
  (vtermrs-evil-test--with-shell
    (vtermrs-send-string "echo out''put\n")
    (vtermrs-evil-test--wait (lambda () (string-match-p "^output" (buffer-string))))
    (vtermrs-evil-test--fresh "one two")
    (goto-char (point-min))
    (re-search-forward "^output")
    (forward-line 0)
    (should-error (vtermrs-evil-test--check "d w" "$ one two") :type 'user-error)
    (should-error (vtermrs-evil-test--check "d d" "$ one two") :type 'user-error)
    (should-error (vtermrs-evil-test--check "D" "$ one two") :type 'user-error)
    (should (equal (vtermrs-evil-test--line) "$ one two"))
    ;; Nor below the command, where there is nothing.
    (goto-char (point-max))
    (dolist (keys '("d d" "c c" "D" "x"))
      (ignore-errors (execute-kbd-macro (kbd keys)))
      (evil-normal-state)
      (goto-char (point-max))
      (vtermrs-evil-test--check "0" "$ one two"))
    (goto-char (point-min))
    (re-search-forward "^output")
    (forward-line 0)
    ;; There, inserting goes to the cursor.
    (vtermrs-evil-test--check "i SPC x <escape>" "$ one two x")))

(ert-deftest vtermrs-evil-copy-mode ()
  "Copy mode is in normal state, and its keys work there."
  (vtermrs-evil-test--with-shell
    (vtermrs-evil-test--fresh "one two")
    (evil-insert-state)
    (dolist (leave '("0 w v e RET" "q" "i"))
      (execute-kbd-macro (kbd "C-c C-t"))
      (should vtermrs-copy-mode)
      (should (eq evil-state 'normal))
      (vtermrs-goto-cursor)
      (execute-kbd-macro (kbd leave))
      (should (equal (list leave vtermrs-copy-mode) (list leave nil)))
      (should (eq evil-state 'insert)))
    (should (equal (substring-no-properties (car kill-ring)) "one"))))

(ert-deftest vtermrs-evil-escape-for-programs ()
  "ESC goes to evil, or to the program in this terminal if that is chosen."
  (vtermrs-evil-test--with-shell
    (let (sent)
      (cl-letf (((symbol-function 'vtermrs-send-key) (lambda (key &rest _) (push key sent))))
        (execute-kbd-macro (kbd "C-c C-z"))
        (execute-kbd-macro [escape])
        (should (equal sent '("<escape>")))
        (should (eq evil-state 'insert))
        (execute-kbd-macro (kbd "C-c C-z"))
        (execute-kbd-macro [escape])
        (should (equal sent '("<escape>")))
        (should (eq evil-state 'normal))))))

(ert-deftest vtermrs-evil-exceptions-are-followed ()
  "`vtermrs-keymap-exceptions' counts in insert state."
  ;; That has bindings of its own.
  (skip-unless (not (equal vtermrs-evil-test--setup "collection")))
  (let ((old vtermrs-keymap-exceptions))
    (with-temp-buffer
      (vtermrs-mode)
      (evil-insert-state)
      (unwind-protect
          (progn
            (should (eq (key-binding "\C-t") 'vtermrs--self-insert))
            (customize-set-variable 'vtermrs-keymap-exceptions (cons "C-t" old))
            (should-not (eq (key-binding "\C-t") 'vtermrs--self-insert)))
        (customize-set-variable 'vtermrs-keymap-exceptions old))
      (should (eq (key-binding "\C-t") 'vtermrs--self-insert)))))

(ert-deftest vtermrs-evil-lists ()
  "The keys of the lists count in normal state, but one can still move."
  (require 'vtermrs-detached)
  (dolist (case '((vtermrs-session-list-mode
                   ("d" . vtermrs-session-kill) ("gr" . vtermrs-list-sessions)
                   ("\r" . vtermrs-session-attach) ("q" . quit-window))
                  (vtermrs-detached-list-mode
                   ("K" . vtermrs-detached-kill-session) ("gr" . vtermrs-detached-list-refresh)
                   ("\r" . vtermrs-detached-open-session))))
    (with-temp-buffer
      (funcall (car case))
      (evil-normal-state)
      (dolist (key (append (cdr case) '(("j" . evil-next-line) ("k" . evil-previous-line)
                                        ("gg" . evil-goto-first-line))))
        (should (equal (list (car case) (car key) (key-binding (car key)))
                       (list (car case) (car key) (cdr key))))))))

(provide 'vtermrs-evil-test)
;;; vtermrs-evil-test.el ends here
