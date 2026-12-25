;;; vtermrs-detached.el --- Detached shell sessions for vtermrs -*- lexical-binding: t; -*-

;; Copyright (C) 2024-2026

;; Author: emacs-vtermrs contributors
;; Version: 0.1.72
;; Package-Requires: ((emacs "28.1") (vtermrs "0.1.28"))
;; Keywords: terminals, processes, tools
;; URL: https://github.com/hwiorn/Emacs-VTermRS

;;; Commentary:

;; Native detached shell session management absorbed from `detached.el`
;; (https://github.com/emacs-straight/detached) into `vtermrs`.
;;
;; Unlike `detached.el`, no external `dtach` binary is required:
;; - When the Rust `vtermrs` session server is running, detached commands
;;   execute inside native server PTYs that survive Emacs restarts, with
;;   live re-attach via `vtermrs--server-mode-create` and full output
;;   teed to per-session log files.
;; - When the server is not running (or inside TRAMP buffers), commands
;;   transparently fall back to `start-file-process` while preserving the
;;   exact same session database, unlimited log files, notifications,
;;   list UI, diff, rerun, and compilation-mode viewing experience.

;;; Code:

(require 'cl-lib)
(require 'ansi-color)
(require 'comint)
(require 'compile)
(require 'diff)
(require 'json)
(require 'seq)
(require 'subr-x)
(require 'tabulated-list)
(require 'vtermrs)

(declare-function dired-get-marked-files "dired")
(declare-function org-babel-sh-evaluate "ob-shell")
(declare-function vtermrs--flock-acquire "vtermrs-module")
(declare-function vtermrs--flock-release "vtermrs-module")

;;; Customization

(defgroup vtermrs-detached nil
  "Detached shell session management for vtermrs."
  :group 'vtermrs
  :prefix "vtermrs-detached-")

(defcustom vtermrs-detached-db-file
  (expand-file-name "vtermrs-detached-sessions.eld" user-emacs-directory)
  "Path to the persistent detached session database file."
  :type 'file
  :group 'vtermrs-detached)

(defcustom vtermrs-detached-log-directory
  (expand-file-name "vtermrs-detached-logs"
                    (or (getenv "XDG_CACHE_HOME")
                        (expand-file-name ".cache" "~")))
  "Directory where detached session output log files are stored."
  :type 'directory
  :group 'vtermrs-detached)

(defcustom vtermrs-detached-shell nil
  "Shell executable used to run detached commands.
When nil, falls back to `vtermrs-shell', `shell-file-name', or \"/bin/sh\"."
  :type '(choice (const :tag "Auto" nil) string)
  :group 'vtermrs-detached)

(defcustom vtermrs-detached-use-server t
  "When non-nil, run local detached commands on the `vtermrs' session server.
Falls back to `start-file-process' when the server is not running or when
the working directory is remote (TRAMP)."
  :type 'boolean
  :group 'vtermrs-detached)

(defcustom vtermrs-detached-max-log-bytes (* 2 1024 1024)
  "Maximum number of bytes to load from a session log file into a buffer."
  :type 'integer
  :group 'vtermrs-detached)

(defcustom vtermrs-detached-notification-function
  #'vtermrs-detached-default-notification
  "Function called with one argument (SESSION) when a detached session finishes.
Set to nil to disable completion notifications."
  :type '(choice (const :tag "Disabled" nil) function)
  :group 'vtermrs-detached)

(defcustom vtermrs-detached-session-finish-hook nil
  "Hook run with one argument (SESSION) when a detached session completes."
  :type 'hook
  :group 'vtermrs-detached)

(defcustom vtermrs-detached-server-poll-interval 2.0
  "Interval in seconds to poll active `vtermrs' server detached sessions."
  :type 'number
  :group 'vtermrs-detached)

(defcustom vtermrs-detached-list-auto-refresh t
  "When non-nil, automatically refresh the session list buffer on state changes."
  :type 'boolean
  :group 'vtermrs-detached)

;;; Faces

(defface vtermrs-detached-active-face
  '((t :inherit font-lock-keyword-face :weight bold))
  "Face for active detached sessions."
  :group 'vtermrs-detached)

(defface vtermrs-detached-success-face
  '((t :inherit success :weight bold))
  "Face for succeeded detached sessions."
  :group 'vtermrs-detached)

(defface vtermrs-detached-failure-face
  '((t :inherit error :weight bold))
  "Face for failed detached sessions."
  :group 'vtermrs-detached)

(defface vtermrs-detached-unknown-face
  '((t :inherit shadow))
  "Face for sessions with unknown status."
  :group 'vtermrs-detached)

(defface vtermrs-detached-header-face
  '((t :inherit header-line))
  "Face for metadata headers in detached log view buffers."
  :group 'vtermrs-detached)

;;; Data Structure

(cl-defstruct (vtermrs-detached-session
               (:constructor vtermrs-detached-session--create)
               (:copier nil))
  "Metadata for a single detached command session."
  id
  command
  working-directory
  host
  origin
  state
  status
  exit-code
  started-at
  ended-at
  log-file
  annotation
  backend
  server-session-id
  server-socket
  owner-pid
  shell
  process)

(defvar vtermrs-detached--sessions (make-hash-table :test 'equal)
  "Hash table mapping session ID string to `vtermrs-detached-session'.")

(defvar vtermrs-detached--db-loaded nil
  "Non-nil once `vtermrs-detached-db-file' has been loaded in this Emacs session.")

(defvar vtermrs-detached--poll-timer nil
  "Timer polling active server-backed detached sessions.")

(defvar vtermrs-detached--id-counter 0
  "Monotonic counter appended to generated session IDs for uniqueness.")

(defvar vtermrs-detached-list-buffer-name "*vtermrs-detached-list*"
  "Name of the buffer displaying detached sessions.")

(defvar-local vtermrs-detached--list-filter nil
  "Current regexp filter active in `vtermrs-detached-list-mode'.")

(defvar-local vtermrs-detached--view-session-id nil
  "Session ID displayed in the current `vtermrs-detached-log-mode' buffer.")

;;; Session Predicates & Formatters

(defun vtermrs-detached-session-active-p (session)
  "Return non-nil if SESSION is currently running."
  (eq (vtermrs-detached-session-state session) 'active))

(defun vtermrs-detached-session-succeeded-p (session)
  "Return non-nil if SESSION finished with status `success'."
  (eq (vtermrs-detached-session-status session) 'success))

(defun vtermrs-detached-session-failed-p (session)
  "Return non-nil if SESSION finished with status `failure'."
  (eq (vtermrs-detached-session-status session) 'failure))

(defun vtermrs-detached-session-duration (session)
  "Return duration of SESSION in seconds as a float."
  (let ((start (or (vtermrs-detached-session-started-at session) 0.0))
        (end (or (vtermrs-detached-session-ended-at session) (float-time))))
    (max 0.0 (- end start))))

(defun vtermrs-detached--format-duration (seconds)
  "Format SECONDS into a compact human-readable duration string."
  (let ((secs (max 0.0 (float seconds))))
    (cond
     ((< secs 60.0) (format "%.1fs" secs))
     ((< secs 3600.0)
      (let* ((total (floor secs))
             (m (/ total 60))
             (s (% total 60)))
        (format "%dm%02ds" m s)))
     (t
      (let* ((total (floor secs))
             (h (/ total 3600))
             (m (/ (% total 3600) 60))
             (s (% total 60)))
        (format "%dh%02dm%02ds" h m s))))))

(defun vtermrs-detached--generate-id ()
  "Generate a unique detached session ID."
  (setq vtermrs-detached--id-counter (1+ vtermrs-detached--id-counter))
  (format "%s-%04d-%04x"
          (format-time-string "%Y%m%d-%H%M%S")
          vtermrs-detached--id-counter
          (random 65536)))

(defun vtermrs-detached--effective-shell ()
  "Return the shell executable path to use for detached commands."
  (or vtermrs-detached-shell
      (and (boundp 'vtermrs-shell) vtermrs-shell)
      shell-file-name
      (getenv "SHELL")
      (if (eq system-type 'windows-nt)
          (or (getenv "COMSPEC") "cmd.exe")
        "/bin/sh")))

(defun vtermrs-detached--shell-in-directory (shell dir)
  "Return SHELL, or /bin/sh if it is a path of this computer and DIR is remote."
  (if (and (file-remote-p dir)
           (string-match-p "\\`[A-Za-z]:\\|cmd\\(\\.exe\\)?\\'\\|\\`/opt/homebrew/" shell))
      "/bin/sh"
    shell))

(defun vtermrs-detached--host-for-directory (dir)
  "Return host name string for directory DIR."
  (if (file-remote-p dir)
      (or (file-remote-p dir 'host) "remote")
    "localhost"))

(defun vtermrs-detached--ensure-log-directory ()
  "Ensure `vtermrs-detached-log-directory' exists and return it."
  (unless (file-directory-p vtermrs-detached-log-directory)
    (make-directory vtermrs-detached-log-directory t))
  vtermrs-detached-log-directory)

;;; Persistent Database

(defun vtermrs-detached--session-to-plist (session)
  "Serialize SESSION to a persistence-safe plist."
  (list :id (vtermrs-detached-session-id session)
        :command (vtermrs-detached-session-command session)
        :working-directory (vtermrs-detached-session-working-directory session)
        :host (vtermrs-detached-session-host session)
        :origin (vtermrs-detached-session-origin session)
        :state (vtermrs-detached-session-state session)
        :status (vtermrs-detached-session-status session)
        :exit-code (vtermrs-detached-session-exit-code session)
        :started-at (vtermrs-detached-session-started-at session)
        :ended-at (vtermrs-detached-session-ended-at session)
        :log-file (vtermrs-detached-session-log-file session)
        :annotation (vtermrs-detached-session-annotation session)
        :backend (vtermrs-detached-session-backend session)
        :server-session-id (vtermrs-detached-session-server-session-id session)
        :server-socket (vtermrs-detached-session-server-socket session)
        :owner-pid (vtermrs-detached-session-owner-pid session)
        :shell (vtermrs-detached-session-shell session)))

(defun vtermrs-detached--plist-to-session (plist)
  "Deserialize a `vtermrs-detached-session' from PLIST, or nil if invalid."
  (when (and (listp plist)
             (stringp (plist-get plist :id))
             (stringp (plist-get plist :command)))
    (vtermrs-detached-session--create
     :id (plist-get plist :id)
     :command (plist-get plist :command)
     :working-directory (or (plist-get plist :working-directory) default-directory)
     :host (or (plist-get plist :host) "localhost")
     :origin (or (plist-get plist :origin) 'shell-command)
     :state (or (plist-get plist :state) 'inactive)
     :status (or (plist-get plist :status) 'unknown)
     :exit-code (plist-get plist :exit-code)
     :started-at (or (plist-get plist :started-at) 0.0)
     :ended-at (plist-get plist :ended-at)
     :log-file (plist-get plist :log-file)
     :annotation (plist-get plist :annotation)
     :backend (or (plist-get plist :backend) 'local)
     :server-session-id (plist-get plist :server-session-id)
     :server-socket (plist-get plist :server-socket)
     :owner-pid (plist-get plist :owner-pid)
     :shell (plist-get plist :shell)
     :process nil)))

(defvar vtermrs-detached--deleted-ids (make-hash-table :test 'equal)
  "Session IDs explicitly deleted in this Emacs process (preserved during DB merge).")

(defvar vtermrs-detached--dirty-ids (make-hash-table :test 'equal)
  "Session IDs created or lifecycle-mutated in this Emacs process since last DB save (H-06).")

(defvar vtermrs-detached--annotation-dirty-ids (make-hash-table :test 'equal)
  "Session IDs whose `:annotation' metadata alone was updated in this Emacs process (R12-H04).")

(defvar vtermrs-detached--loaded-ids (make-hash-table :test 'equal)
  "Session IDs loaded unmodified from disk in this Emacs process (H-06).")

(defun vtermrs-detached--pid-alive-p (pid)
  "Return non-nil if OS process PID appears to be alive (H-07)."
  (and (integerp pid)
       (> pid 0)
       (or (= pid (emacs-pid))
           (not (null (process-attributes pid))))))

(defun vtermrs-detached--with-python-flock (lock-file fn)
  "Acquire an OS-level `fcntl.flock' on LOCK-FILE via a python3 helper process
when native `vtermrs--flock-acquire' is unavailable (R13-H02).
Never unlinks LOCK-FILE, eliminating stale-lock deletion races."
  (let* ((py (executable-find "python3"))
         (ready nil)
         (proc nil))
    (if (not py)
        (progn
          (message "vtermrs-detached: No OS flock provider available; skipping DB save")
          nil)
      (unwind-protect
          (let ((default-directory
                 (or (let ((d (file-name-directory lock-file)))
                       (and d (file-directory-p d) d))
                     temporary-file-directory)))
            (setq proc
                  (make-process
                   :name "vtermrs-detached-flock"
                   :buffer nil
                   :connection-type 'pipe
                   :noquery t
                   :command (list py "-u" "-c"
                                  (concat
                                   "import os,sys,time\n"
                                   "f=open(sys.argv[1],'a+b')\n"
                                   "if os.name=='nt':\n"
                                   "    import msvcrt\n"
                                   "    if f.tell()==0:\n"
                                   "        f.write(b' '); f.flush()\n"
                                   "    f.seek(0)\n"
                                   "    deadline=time.monotonic()+2.0\n"
                                   "    while True:\n"
                                   "        try:\n"
                                   "            msvcrt.locking(f.fileno(),msvcrt.LK_NBLCK,1)\n"
                                   "            break\n"
                                   "        except OSError:\n"
                                   "            if time.monotonic()>=deadline: sys.exit(1)\n"
                                   "            time.sleep(0.02)\n"
                                   "else:\n"
                                   "    import fcntl\n"
                                   "    fcntl.flock(f,fcntl.LOCK_EX)\n"
                                   "sys.stdout.write('OK\\n'); sys.stdout.flush(); sys.stdin.read()\n")
                                  lock-file)
                   :filter (lambda (_p chunk)
                             (when (string-match-p "OK" chunk)
                               (setq ready t)))))
            (let ((deadline (+ (float-time) 2.0)))
              (while (and (not ready)
                          (process-live-p proc)
                          (< (float-time) deadline))
                (accept-process-output proc 0.02 nil 1)))
            (if ready
                (funcall fn)
              (message "vtermrs-detached: Timed out waiting for OS flock on %s; skipping save"
                       lock-file)
              nil))
        (when (and proc (process-live-p proc))
          (ignore-errors (process-send-eof proc))
          (ignore-errors (delete-process proc)))))))

(defun vtermrs-detached--with-db-lock (db-file fn)
  "Execute FN while holding an OS-level advisory exclusive `flock' on DB-FILE.lock (R13-H02).
Uses native `vtermrs--flock-acquire' when the Rust module is loaded, falling back
to an OS `fcntl.flock' helper otherwise. Never deletes the lockfile so stale-lock
reclaim races cannot occur."
  (let ((lock-file (concat db-file ".lock")))
    (if (and (fboundp 'vtermrs--flock-acquire)
             (fboundp 'vtermrs--flock-release))
        (let ((deadline (+ (float-time) 2.0))
              (fd nil))
          (while (and (null fd) (< (float-time) deadline))
            (setq fd (condition-case nil
                         (vtermrs--flock-acquire lock-file)
                       (error nil)))
            (unless fd
              (sleep-for 0.02)))
          (if (null fd)
              (progn
                (message "vtermrs-detached: Timed out waiting for OS flock on %s; skipping save"
                         lock-file)
                nil)
            (unwind-protect
                (funcall fn)
              (ignore-errors (vtermrs--flock-release fd)))))
      (vtermrs-detached--with-python-flock lock-file fn))))

(defcustom vtermrs-detached-max-inactive-sessions 200
  "Maximum number of inactive detached sessions retained in the DB before auto-pruning oldest entries.
Set to nil to disable automatic pruning."
  :type '(choice (const :tag "Unlimited" nil)
                 (integer :tag "Max inactive sessions"))
  :group 'vtermrs-detached)

(defun vtermrs-detached--prune-merged-inactive (merged)
  "Prune oldest inactive entries from MERGED hash table beyond `vtermrs-detached-max-inactive-sessions'."
  (when (and (integerp vtermrs-detached-max-inactive-sessions)
             (> vtermrs-detached-max-inactive-sessions 0))
    (let ((inactive nil)
          (log-root (and (stringp vtermrs-detached-log-directory)
                         (not (string-empty-p vtermrs-detached-log-directory))
                         (file-name-as-directory
                          (expand-file-name vtermrs-detached-log-directory)))))
      (maphash (lambda (id plist)
                 (unless (eq (plist-get plist :state) 'active)
                   (push (cons id plist) inactive)))
               merged)
      (let ((excess (- (length inactive) vtermrs-detached-max-inactive-sessions)))
        (when (> excess 0)
          (setq inactive
                (sort inactive
                      (lambda (a b)
                        (< (or (plist-get (cdr a) :ended-at)
                               (plist-get (cdr a) :started-at)
                               0.0)
                           (or (plist-get (cdr b) :ended-at)
                               (plist-get (cdr b) :started-at)
                               0.0)))))
          (dotimes (_ excess)
            (when-let* ((victim (pop inactive))
                        (vid (car victim))
                        (vplist (cdr victim)))
              (remhash vid merged)
              (remhash vid vtermrs-detached--sessions)
              (when-let* ((log-file (plist-get vplist :log-file))
                          ((stringp log-file))
                          ((not (string-empty-p log-file)))
                          (expanded (expand-file-name log-file)))
                (when (and log-root
                           (string-prefix-p log-root expanded)
                           (file-exists-p expanded))
                  (ignore-errors (delete-file expanded)))))))))))

(defun vtermrs-detached--save-db ()
  "Persist detached sessions atomically to `vtermrs-detached-db-file' under
an exclusive cross-process lock, applying only locally mutated or deleted IDs
so concurrent Emacs instances never revert each other's updates (H-06, R11-H05)."
  (if (not (and (stringp vtermrs-detached-db-file)
                (not (string-empty-p vtermrs-detached-db-file))))
      (progn
        (clrhash vtermrs-detached--dirty-ids)
        (clrhash vtermrs-detached--annotation-dirty-ids)
        (clrhash vtermrs-detached--deleted-ids)
        nil)
    (let ((dir (file-name-directory vtermrs-detached-db-file)))
      (when (and dir (not (file-directory-p dir)))
        (make-directory dir t)))
    (vtermrs-detached--with-db-lock
     vtermrs-detached-db-file
     (lambda ()
       (let* ((tmp-file (format "%s.tmp.%d" vtermrs-detached-db-file (emacs-pid)))
              (merged (make-hash-table :test 'equal))
              (records nil)
              (read-ok t))
         ;; Start from latest on-disk DB, dropping only IDs deleted by this process.
         ;; If the existing DB cannot be read or parsed, abort without overwriting
         ;; or clearing dirty/deleted sets (R11-H05).
         (when (file-exists-p vtermrs-detached-db-file)
           (condition-case err
               (let ((disk-data (with-temp-buffer
                                  (insert-file-contents vtermrs-detached-db-file)
                                  (goto-char (point-min))
                                  (read (current-buffer)))))
                 (if (listp disk-data)
                     (dolist (entry disk-data)
                       (let ((id (and (listp entry) (plist-get entry :id))))
                         (when (and (stringp id)
                                    (not (gethash id vtermrs-detached--deleted-ids)))
                           (puthash id entry merged))))
                   (setq read-ok nil)
                   (message "vtermrs-detached: Refusing to overwrite non-list DB %s"
                            vtermrs-detached-db-file)))
             (error
              (setq read-ok nil)
              (message "vtermrs-detached: Refusing to overwrite unreadable DB %s: %s"
                       vtermrs-detached-db-file
                       (error-message-string err)))))
         (when read-ok
           ;; Overlay ONLY sessions created or lifecycle-mutated by this Emacs instance.
           ;; For existing on-disk records whose annotation was NOT locally modified,
           ;; preserve the latest on-disk `:annotation' so lifecycle finalization in
           ;; Emacs A never wipes an annotation saved concurrently by Emacs B (R13-H04).
           (maphash (lambda (id session)
                      (when (or (gethash id vtermrs-detached--dirty-ids)
                                (not (gethash id vtermrs-detached--loaded-ids)))
                        (let ((disk-entry (gethash id merged))
                              (was-loaded (gethash id vtermrs-detached--loaded-ids)))
                          ;; Do NOT resurrect a previously-loaded session that was
                          ;; explicitly deleted from disk by another Emacs process.
                          (when (or disk-entry (not was-loaded))
                            (let ((plist (vtermrs-detached--session-to-plist session)))
                              (when (and disk-entry
                                         (not (gethash id vtermrs-detached--annotation-dirty-ids)))
                                (let ((disk-ann (plist-get disk-entry :annotation)))
                                  (setq plist (plist-put plist :annotation disk-ann))
                                  (setf (vtermrs-detached-session-annotation session) disk-ann)))
                              (puthash id plist merged))))))
                    vtermrs-detached--sessions)
           ;; Apply annotation-only updates field-by-field onto the latest on-disk
           ;; record so concurrent lifecycle transitions (state/exit-code/ended-at)
           ;; written by the owning Emacs are never overwritten (R12-H04).
           (maphash (lambda (id _v)
                      (when (and (not (gethash id vtermrs-detached--dirty-ids))
                                 (not (gethash id vtermrs-detached--deleted-ids)))
                        (when-let* ((session (gethash id vtermrs-detached--sessions))
                                    (disk-entry (gethash id merged)))
                          (puthash id
                                   (plist-put (copy-sequence disk-entry)
                                              :annotation
                                              (vtermrs-detached-session-annotation session))
                                   merged))))
                    vtermrs-detached--annotation-dirty-ids)
           (vtermrs-detached--prune-merged-inactive merged)
           (maphash (lambda (_id plist) (push plist records)) merged)
           (with-file-modes #o600
             (let ((coding-system-for-write 'utf-8-emacs-unix))
               (with-temp-file tmp-file
                 (let ((print-length nil)
                       (print-level nil))
                   (insert ";; -*- coding: utf-8-emacs-unix -*- "
                           "vtermrs-detached session database (auto-generated)\n")
                   (prin1 (nreverse records) (current-buffer))
                   (insert "\n")))))
           (rename-file tmp-file vtermrs-detached-db-file t)
           (clrhash vtermrs-detached--dirty-ids)
           (clrhash vtermrs-detached--annotation-dirty-ids)
           (clrhash vtermrs-detached--deleted-ids)
           (clrhash vtermrs-detached--loaded-ids)
           (maphash (lambda (id _plist)
                      (puthash id t vtermrs-detached--loaded-ids))
                    merged)
           t))))))

(defun vtermrs-detached--load-db ()
  "Load detached sessions from `vtermrs-detached-db-file'.
Preserves live local process sessions running in this Emacs instance across
forced reloads so their logs can never be misclassified as inactive (R14-H04).
Handles corrupt or unreadable files gracefully without signaling."
  (let ((live-local (make-hash-table :test 'equal))
        (unsaved-dirty (make-hash-table :test 'equal))
        (prev-dirty-ids (copy-hash-table vtermrs-detached--dirty-ids))
        (prev-ann-dirty-ids (copy-hash-table vtermrs-detached--annotation-dirty-ids))
        (prev-loaded-ids (copy-hash-table vtermrs-detached--loaded-ids)))
    (maphash (lambda (id session)
               (let ((proc (vtermrs-detached-session-process session)))
                 (when (and (eq (vtermrs-detached-session-backend session) 'local)
                            (processp proc)
                            (process-live-p proc))
                   (puthash id session live-local)))
               (when (or (gethash id prev-dirty-ids)
                         (gethash id prev-ann-dirty-ids))
                 (puthash id session unsaved-dirty)))
             vtermrs-detached--sessions)
    (clrhash vtermrs-detached--sessions)
    (clrhash vtermrs-detached--dirty-ids)
    (clrhash vtermrs-detached--annotation-dirty-ids)
    (clrhash vtermrs-detached--loaded-ids)
    (when (and (stringp vtermrs-detached-db-file)
               (file-readable-p vtermrs-detached-db-file))
      (condition-case err
          (let ((data (with-temp-buffer
                        (insert-file-contents vtermrs-detached-db-file)
                        (goto-char (point-min))
                        (read (current-buffer)))))
            (when (listp data)
              (dolist (entry data)
                (when-let* ((session (vtermrs-detached--plist-to-session entry)))
                  (let ((sid (vtermrs-detached-session-id session)))
                    (unless (gethash sid vtermrs-detached--deleted-ids)
                      (if-let* ((live (gethash sid live-local)))
                          ;; Preserve live local session object & process handle,
                          ;; while refreshing any updated annotation from disk (R14-H04).
                          (progn
                            (unless (gethash sid prev-ann-dirty-ids)
                              (setf (vtermrs-detached-session-annotation live)
                                    (vtermrs-detached-session-annotation session)))
                            (puthash sid live vtermrs-detached--sessions)
                            (puthash sid t vtermrs-detached--loaded-ids))
                        ;; Local processes cannot survive their owning Emacs exiting,
                        ;; but if another Emacs process owns this active local session
                        ;; and is still alive, preserve it as active (H-07).
                        (when (and (eq (vtermrs-detached-session-backend session) 'local)
                                   (eq (vtermrs-detached-session-state session) 'active))
                          (let ((owner (vtermrs-detached-session-owner-pid session)))
                            (unless (and owner
                                         (not (= owner (emacs-pid)))
                                         (vtermrs-detached--pid-alive-p owner))
                              (setf (vtermrs-detached-session-state session) 'inactive)
                              (unless (vtermrs-detached-session-ended-at session)
                                (setf (vtermrs-detached-session-ended-at session) (float-time))))))
                        (puthash sid session vtermrs-detached--sessions)
                        (puthash sid t vtermrs-detached--loaded-ids))))))))
        (error
         (message "vtermrs-detached: Ignoring corrupt DB %s: %s"
                  vtermrs-detached-db-file
                  (error-message-string err)))))
    ;; Re-insert any live local session not yet present on disk
    (maphash (lambda (id session)
               (unless (gethash id vtermrs-detached--sessions)
                 (puthash id session vtermrs-detached--sessions)
                 (puthash id t vtermrs-detached--dirty-ids)))
             live-local)
    ;; Re-overlay any unsaved dirty sessions/annotations (e.g. after a lock-contention
    ;; save failure) and keep their dirty markers so the next save persists them.
    (maphash (lambda (id session)
               (if-let* ((disk-session (gethash id vtermrs-detached--sessions)))
                   (progn
                     (when (gethash id prev-dirty-ids)
                       (puthash id session vtermrs-detached--sessions)
                       (puthash id t vtermrs-detached--dirty-ids))
                     (when (gethash id prev-ann-dirty-ids)
                       (setf (vtermrs-detached-session-annotation
                              (gethash id vtermrs-detached--sessions))
                             (vtermrs-detached-session-annotation session))
                       (puthash id t vtermrs-detached--annotation-dirty-ids)))
                 (puthash id session vtermrs-detached--sessions)
                 (when (gethash id prev-dirty-ids)
                   (puthash id t vtermrs-detached--dirty-ids))
                 (when (gethash id prev-ann-dirty-ids)
                   (puthash id t vtermrs-detached--annotation-dirty-ids))
                 (when (gethash id prev-loaded-ids)
                   (puthash id t vtermrs-detached--loaded-ids))))
             unsaved-dirty))
  (setq vtermrs-detached--db-loaded t))

(defun vtermrs-detached-initialize (&optional force)
  "Initialize the detached session database and sync server state.
When FORCE is non-nil, reload from disk even if already loaded."
  (when (or force (not vtermrs-detached--db-loaded))
    (vtermrs-detached--load-db))
  (vtermrs-detached-sync-server-sessions)
  (let ((has-active-server nil))
    (maphash (lambda (_id s)
               (when (and (eq (vtermrs-detached-session-backend s) 'server)
                          (vtermrs-detached-session-active-p s))
                 (setq has-active-server t)))
             vtermrs-detached--sessions)
    (when has-active-server
      (vtermrs-detached--ensure-poll-timer))))

(defun vtermrs-detached-get-session (id)
  "Return the detached session for ID, or nil if not found."
  (vtermrs-detached-initialize)
  (gethash id vtermrs-detached--sessions))

(defun vtermrs-detached-get-sessions ()
  "Return all detached sessions sorted newest-first by start time."
  (vtermrs-detached-initialize)
  (let (res)
    (maphash (lambda (_id session) (push session res))
             vtermrs-detached--sessions)
    (sort res (lambda (a b)
                (> (or (vtermrs-detached-session-started-at a) 0.0)
                   (or (vtermrs-detached-session-started-at b) 0.0))))))

;;; Notifications & Completion Lifecycle

(defun vtermrs-detached-default-notification (session)
  "Default notification handler for finished SESSION."
  (let* ((status (vtermrs-detached-session-status session))
         (code (vtermrs-detached-session-exit-code session))
         (dur (vtermrs-detached--format-duration
               (vtermrs-detached-session-duration session)))
         (cmd (vtermrs-detached-session-command session))
         (title (format "vtermrs-detached: %s"
                        (pcase status
                          ('success "Finished")
                          ('failure (format "Failed (exit %s)" (or code "?")))
                          (_ "Ended"))))
         (body (format "%s (%s)" cmd dur)))
    (if (fboundp 'vtermrs--handle-notification)
        (vtermrs--handle-notification title body)
      (message "%s — %s" title body))))

(defun vtermrs-detached--finalize-session (session exit-code &optional ended-at)
  "Mark SESSION inactive with EXIT-CODE and optional ENDED-AT, save DB, and notify."
  (let ((was-active (vtermrs-detached-session-active-p session)))
    (setf (vtermrs-detached-session-state session) 'inactive
          (vtermrs-detached-session-exit-code session) exit-code
          (vtermrs-detached-session-status session)
          (cond
           ((null exit-code) 'unknown)
           ((= exit-code 0) 'success)
           (t 'failure))
          (vtermrs-detached-session-ended-at session)
          (or ended-at (vtermrs-detached-session-ended-at session) (float-time))
          (vtermrs-detached-session-process session) nil)
    (puthash (vtermrs-detached-session-id session) t vtermrs-detached--dirty-ids)
    (vtermrs-detached--save-db)
    (when was-active
      (run-hook-wrapped 'vtermrs-detached-session-finish-hook
                        (lambda (function)
                          (condition-case err
                              (funcall function session)
                            ((error quit)
                             (message "vtermrs-detached: Error in the finish hook: %s"
                                      (error-message-string err))))
                          nil))
      (when (functionp vtermrs-detached-notification-function)
        (condition-case err
            (funcall vtermrs-detached-notification-function session)
          (error
           (message "vtermrs-detached: Notification error: %s"
                    (error-message-string err))))))
    (when vtermrs-detached-list-auto-refresh
      (vtermrs-detached--refresh-list-buffer))))

;;; Server IPC & Synchronization

(defun vtermrs-detached--server-available-p (dir)
  "Return non-nil if `vtermrs' server backend should be used for DIR."
  (and vtermrs-detached-use-server
       (not (file-remote-p dir))
       (fboundp 'vtermrs--session-server-running-p)
       (vtermrs--session-server-running-p)))

(defun vtermrs-detached--text-p (string)
  "Return non-nil if STRING is text, without bytes that are no characters."
  (if (multibyte-string-p string)
      (cl-every (lambda (char) (<= char #x10ffff)) string)
    (not (string-match-p "[^[:ascii:]]" string))))

(defun vtermrs-detached--server-env ()
  "Return the environment of Emacs for a command on the server.
The server sets the variables about the terminal, and has its own environment
otherwise.  Values that are no text cannot be sent."
  (let ((env (make-hash-table :test 'equal)))
    (dolist (entry process-environment env)
      (when (string-match "\\`\\([[:ascii:]]+?\\)=" entry)
        (let* ((name (match-string 1 entry))
               (value (getenv name)))
          (when (and value
                     (not (member name '("TERM" "COLORTERM" "TERMCAP" "INSIDE_EMACS"
                                         "LINES" "COLUMNS")))
                     (vtermrs-detached--text-p value))
            (puthash name value env)))))))

(defun vtermrs-detached--server-create (command cwd log-file &optional name shell)
  "Create a detached command session on the running `vtermrs' server.
SHELL is the program that runs COMMAND, `vtermrs-detached-shell' if nil.
Returns the server session ID string on success, or nil on failure."
  (condition-case err
      (let* ((shell (or shell (vtermrs-detached--effective-shell)))
             (rows (max 24 (if (fboundp 'window-body-height) (window-body-height) 24)))
             (cols (max 80 (if (fboundp 'window-body-width) (window-body-width) 80)))
             (payload `((type . "Create")
                        (shell . ,shell)
                        (args . [])
                        (cwd . ,(expand-file-name cwd))
                        (env . ,(vtermrs-detached--server-env))
                        (rows . ,rows)
                        (cols . ,cols)
                        (command . ,command)
                        (log_file . ,(expand-file-name log-file))))
             (payload (if name (cons `(name . ,name) payload) payload))
             (response (vtermrs--session-server-send-message payload)))
        (if (equal (cdr (assoc 'type response)) "Created")
            (cdr (assoc 'session_id response))
          (message "vtermrs-detached: Server Create failed: %s"
                   (or (cdr (assoc 'message response)) response))
          nil))
    (error
     (message "vtermrs-detached: Server Create error: %s"
              (error-message-string err))
     nil)))

(defmacro vtermrs-detached--with-server-socket (socket &rest body)
  "Execute BODY with `VTERMRS_SOCKET' bound to SOCKET when non-nil (R20-H03)."
  (declare (indent 1))
  `(let* ((sock ,socket)
          (process-environment
           (if (and (stringp sock) (not (string-empty-p sock)))
               (cons (concat "VTERMRS_SOCKET=" sock) process-environment)
             process-environment)))
     ,@body))

(defun vtermrs-detached--server-fetch-log (server-session-id &optional max-bytes server-socket)
  "Fetch log output from `vtermrs' server for SERVER-SESSION-ID on SERVER-SOCKET.
Returns a cons cell (DATA . TRUNCATED), or nil on error."
  (condition-case nil
      (vtermrs-detached--with-server-socket server-socket
        (when (and server-session-id
                   (fboundp 'vtermrs--session-server-running-p)
                   (vtermrs--session-server-running-p))
          (let ((response (vtermrs--session-server-send-message
                           `((type . "GetLog")
                             (session_id . ,server-session-id)
                             (max_bytes . ,(or max-bytes vtermrs-detached-max-log-bytes))))))
            (when (equal (cdr (assoc 'type response)) "Log")
              (cons (or (cdr (assoc 'data response)) "")
                    (eq (cdr (assoc 'truncated response)) t))))))
    (error nil)))

(defcustom vtermrs-detached-max-unreachable-polls 30
  "Maximum consecutive unreachable polls for a server socket before finalizing its stale sessions."
  :type 'integer
  :group 'vtermrs-detached)

(defvar vtermrs-detached--socket-fail-counts (make-hash-table :test 'equal)
  "Map of server socket path -> consecutive unreachable poll count.")

(defvar vtermrs-detached--in-sync nil
  "Non-nil while `vtermrs-detached-sync-server-sessions' is running (prevents re-entrancy).")

(defun vtermrs-detached--record-socket-unreachable (sock sessions-for-sock)
  "Track consecutive unreachable polls for SOCK.
Returns non-nil if polling should continue, or nil after finalizing stale SESSIONS-FOR-SOCK."
  (let ((fails (1+ (gethash sock vtermrs-detached--socket-fail-counts 0))))
    (if (< fails (max 1 vtermrs-detached-max-unreachable-polls))
        (progn
          (puthash sock fails vtermrs-detached--socket-fail-counts)
          t)
      (remhash sock vtermrs-detached--socket-fail-counts)
      (dolist (session sessions-for-sock)
        (vtermrs-detached--finalize-session session nil))
      nil)))

(defun vtermrs-detached-sync-server-sessions ()
  "Synchronize active server-backed detached sessions across all known `vtermrs'
server sockets so multi-server setups never drop polling or mis-finalize jobs (R20-H03)."
  (unless vtermrs-detached--in-sync
    (let ((vtermrs-detached--in-sync t))
      (let* ((cur-socket (and (fboundp 'vtermrs--session-socket-path)
                              (vtermrs--session-socket-path)))
             (by-socket (make-hash-table :test 'equal))
             (still-active nil))
        (maphash (lambda (_id s)
                   (when (and (eq (vtermrs-detached-session-backend s) 'server)
                              (vtermrs-detached-session-active-p s))
                     (let ((sock (or (vtermrs-detached-session-server-socket s) cur-socket "")))
                       (puthash sock (cons s (gethash sock by-socket)) by-socket))))
                 vtermrs-detached--sessions)
        (if (= (hash-table-count by-socket) 0)
            (progn
              (clrhash vtermrs-detached--socket-fail-counts)
              (vtermrs-detached--stop-poll-timer))
          (maphash
           (lambda (sock sessions-for-sock)
             (let ((effective-sock (unless (string-empty-p sock) sock)))
               (vtermrs-detached--with-server-socket effective-sock
                 (if (not (and (fboundp 'vtermrs--session-server-running-p)
                               (vtermrs--session-server-running-p)))
                     ;; Keep poll timer alive briefly if a server socket is temporarily unreachable,
                     ;; then finalize stale sessions once `vtermrs-detached-max-unreachable-polls' is reached.
                     (when (vtermrs-detached--record-socket-unreachable sock sessions-for-sock)
                       (setq still-active t))
                   (condition-case nil
                       (let ((response (vtermrs--session-server-send-message '((type . "List")))))
                         (if (not (and (listp response)
                                       (equal (cdr (assoc 'type response)) "Sessions")))
                             (when (vtermrs-detached--record-socket-unreachable sock sessions-for-sock)
                               (setq still-active t))
                           (remhash sock vtermrs-detached--socket-fail-counts)
                           (let ((by-id (make-hash-table :test 'equal)))
                             (dolist (entry (cdr (assoc 'sessions response)))
                               (when-let* ((sid (cdr (assoc 'id entry))))
                                 (puthash sid entry by-id)))
                             (dolist (session sessions-for-sock)
                               (let* ((sid (vtermrs-detached-session-server-session-id session))
                                      (info (and sid (gethash sid by-id))))
                                 (cond
                                  ((null info)
                                   (vtermrs-detached--finalize-session session nil))
                                  ((eq (cdr (assoc 'alive info)) t)
                                   (setq still-active t))
                                  (t
                                   (let ((log-failed (eq (cdr (assoc 'log_write_failed info)) t))
                                         (exit-code (cdr (assoc 'exit_code info))))
                                     (when log-failed
                                       (message "vtermrs-detached: Warning: log write failed for session %s" sid))
                                     (vtermrs-detached--finalize-session
                                      session
                                      (if (and log-failed (or (null exit-code) (zerop exit-code)))
                                          -1
                                        exit-code)
                                      (let ((ended (cdr (assoc 'ended_at info))))
                                        (and (numberp ended) (float ended))))))))))))
                     (error
                      (when (vtermrs-detached--record-socket-unreachable sock sessions-for-sock)
                        (setq still-active t))))))))
           by-socket)
          ;; Re-check whether exit hooks started any new active server session
          ;; during this poll before stopping the poll timer.
          (unless still-active
            (maphash (lambda (_id s)
                       (when (and (eq (vtermrs-detached-session-backend s) 'server)
                                  (vtermrs-detached-session-active-p s))
                         (setq still-active t)))
                     vtermrs-detached--sessions))
          (unless still-active
            (vtermrs-detached--stop-poll-timer)))))))

(defun vtermrs-detached--ensure-poll-timer ()
  "Start the background poll timer for server-backed detached sessions."
  (unless (timerp vtermrs-detached--poll-timer)
    (setq vtermrs-detached--poll-timer
          (run-with-timer vtermrs-detached-server-poll-interval
                          vtermrs-detached-server-poll-interval
                          #'vtermrs-detached-sync-server-sessions))))

(defun vtermrs-detached--stop-poll-timer ()
  "Stop the background poll timer if running."
  (when (timerp vtermrs-detached--poll-timer)
    (cancel-timer vtermrs-detached--poll-timer)
    (setq vtermrs-detached--poll-timer nil)))

;;; Local / TRAMP Process Execution Fallback

(defun vtermrs-detached--hold-pty (argv)
  "Wrap the local command ARGV so the PTY outlives it for a moment.
On macOS the last output of a short command is sometimes lost when its exit
closes the PTY.  The outer shell keeps the PTY open while Emacs reads and
returns the exit status of ARGV."
  (append '("/bin/sh" "-c" "\"$@\"; s=$?; sleep 0.05; exit $s" "sh") argv))

(defun vtermrs-detached--start-local-process (session)
  "Start SESSION using `start-file-process' with output streamed to its log file.
Creates the log file BEFORE spawning the process and terminates the process if
any post-spawn initialization step fails so no untracked command can run (R15-H04)."
  (let* ((default-directory (vtermrs-detached-session-working-directory session))
         (shell (vtermrs-detached--shell-in-directory
                 (or (vtermrs-detached-session-shell session)
                     (vtermrs-detached--effective-shell))
                 default-directory))
         (log-file (vtermrs-detached-session-log-file session))
         (proc-name (format "vtermrs-detached-%s" (vtermrs-detached-session-id session)))
         (process-environment (append '("TERM=xterm-256color" "INSIDE_EMACS=vterm")
                                      process-environment))
         (log-write-failed nil))
    ;; Create empty log file BEFORE starting the command so permission/disk errors
    ;; fail cleanly without spawning an untracked process (R15-H04).
    (with-file-modes #o600
      (write-region "" nil log-file nil 'silent))
    (let* ((shell-base (downcase (file-name-nondirectory shell)))
           (shell-flag (if (member shell-base '("cmd" "cmd.exe")) "/C" "-c"))
           (argv (list shell shell-flag (vtermrs-detached-session-command session)))
           (proc (apply #'start-file-process proc-name nil
                        (if (and (eq system-type 'darwin)
                                 (not (file-remote-p default-directory)))
                            (vtermrs-detached--hold-pty argv)
                          argv)))
           (setup-ok nil))
      (unwind-protect
          (progn
            ;; Use raw no-conversion for process stdout -> file write so multi-byte
            ;; UTF-8 sequences (e.g. Korean/emoji) split across PTY chunks are never
            ;; corrupted and are decoded cleanly as utf-8-unix on read.
            (set-process-coding-system proc 'no-conversion 'utf-8-unix)
            (set-process-query-on-exit-flag proc nil)
            (set-process-filter
             proc
             (lambda (_p chunk)
               (when (and (stringp chunk) (> (length chunk) 0))
                 (let ((coding-system-for-write 'no-conversion))
                   (condition-case err
                       (write-region chunk nil log-file 'append 'silent)
                     (error
                      (unless log-write-failed
                        (setq log-write-failed t)
                        (message "vtermrs-detached: Log write failed for %s: %s"
                                 (vtermrs-detached-session-id session)
                                 (error-message-string err)))))))))
            (set-process-sentinel
             proc
             (lambda (p _event)
               (when (memq (process-status p) '(exit signal))
                 (let ((code (process-exit-status p)))
                   (vtermrs-detached--finalize-session
                    session
                    (if (and log-write-failed (eql code 0)) -1 code))))))
            (setf (vtermrs-detached-session-process session) proc)
            (setq setup-ok t)
            proc)
        (unless setup-ok
          (when (and proc (process-live-p proc))
            (ignore-errors (delete-process proc))))))))

;;; Log Reading Helpers

(defun vtermrs-detached--read-log-file (path &optional max-bytes)
  "Read up to MAX-BYTES from tail of PATH.
Returns cons cell (CONTENT . TRUNCATED)."
  (let* ((limit (max 1 (or max-bytes vtermrs-detached-max-log-bytes)))
         (attrs (and path (file-readable-p path) (file-attributes path)))
         (size (and attrs (file-attribute-size attrs))))
    (if (not size)
        (cons "" nil)
      (with-temp-buffer
        (set-buffer-multibyte nil)
        (let ((truncated (> size limit)))
          (if truncated
              (insert-file-contents-literally path nil (- size limit) size)
            (insert-file-contents-literally path))
          ;; When truncated, skip up to 3 leading UTF-8 continuation bytes
          ;; (0x80..0xBF) so we never start mid-character.
          (when truncated
            (goto-char (point-min))
            (let ((skipped 0))
              (while (and (< skipped 3)
                          (not (eobp))
                          (let ((b (following-char)))
                            (and (>= b #x80) (<= b #xbf))))
                (delete-char 1)
                (setq skipped (1+ skipped)))))
          (decode-coding-region (point-min) (point-max) 'utf-8-unix)
          (set-buffer-multibyte t)
          (cons (buffer-string) truncated))))))

(defun vtermrs-detached--clean-output (start end)
  "Show what a terminal would leave of the output from START to END.
Colors (SGR sequences) stay."
  (let ((end (copy-marker end))
        (case-fold-search nil))
    ;; Titles, links, images and the like.
    (goto-char start)
    (while (re-search-forward "\e[]PX^_][^\a\e\n]*\\(?:\a\\|\e\\\\\\)?" end t)
      (replace-match "" t t))
    ;; A line that is erased and written again.
    (goto-char start)
    (while (re-search-forward "\e\\[2K\\|\r\\(?:\e\\[[0-9;]*m\\)*\e\\[0?K" end t)
      (delete-region (max start (line-beginning-position)) (point)))
    (goto-char start)
    (while (re-search-forward "\e\\(?:\\[[0-?]*[ -/]*[@-ln-~]\\|[ -/]+[0-~]\\|[0-Z`-~]\\)" end t)
      (replace-match "" t t))
    (comint-carriage-motion start end)
    (set-marker end nil)))

(defun vtermrs-detached-session-output-with-meta (session &optional strip-ansi)
  "Return `(OUTPUT . TRUNCATED-P)' captured for SESSION.
When STRIP-ANSI is non-nil, strip escape sequences."
  (let* ((log-file (vtermrs-detached-session-log-file session))
         (pair (cond
                ((and log-file (file-readable-p log-file))
                 (vtermrs-detached--read-log-file log-file))
                ((eq (vtermrs-detached-session-backend session) 'server)
                 (or (vtermrs-detached--server-fetch-log
                      (vtermrs-detached-session-server-session-id session)
                      nil
                      (vtermrs-detached-session-server-socket session))
                     (cons "" nil)))
                (t (cons "" nil))))
         ;; The PTY turns "\n" into "\r\n"; a lone "\r" is a progress redraw.
         (raw (replace-regexp-in-string "\r+\n" "\n" (or (car pair) "")))
         (truncated (and (cdr pair) t)))
    (cons (if strip-ansi
              (with-temp-buffer
                (insert raw)
                (vtermrs-detached--clean-output (point-min) (point-max))
                (ansi-color-filter-region (point-min) (point-max))
                (buffer-string))
            raw)
          truncated)))

(defun vtermrs-detached-session-output (session &optional strip-ansi)
  "Return the output string captured for SESSION.
When STRIP-ANSI is non-nil, strip ANSI SGR escape sequences."
  (car (vtermrs-detached-session-output-with-meta session strip-ansi)))

;;; Core Session Creation

;;;###autoload
(defun vtermrs-detached-start-session (command &optional origin working-directory shell)
  "Start COMMAND as a detached session in WORKING-DIRECTORY with ORIGIN.
SHELL is the program that runs it, `vtermrs-detached-shell' if nil.
Returns the created `vtermrs-detached-session' struct."
  (when (or (not (stringp command)) (string-empty-p (string-trim command)))
    (user-error "vtermrs-detached: Command must be a non-empty string"))
  (vtermrs-detached-initialize)
  (let* ((dir (file-name-as-directory
               (file-name-unquote
                (expand-file-name (or working-directory default-directory)))))
         (_ (unless (file-accessible-directory-p dir)
              (user-error "vtermrs-detached: No such directory: %s" dir)))
         (id (vtermrs-detached--generate-id))
         (log-dir (vtermrs-detached--ensure-log-directory))
         (log-file (expand-file-name (concat id ".log") log-dir))
         (host (vtermrs-detached--host-for-directory dir))
         (use-server (and (vtermrs-detached--text-p command)
                          (vtermrs-detached--server-available-p dir)))
         (server-sid (when use-server
                       (or (vtermrs-detached--server-create command dir log-file nil shell)
                           (user-error
                            "vtermrs-detached: Server session creation failed or timed out; refusing local fallback to avoid duplicate execution"))))
         (backend (if server-sid 'server 'local))
         (session (vtermrs-detached-session--create
                   :id id
                   :command command
                   :working-directory dir
                   :host host
                   :origin (or origin 'shell-command)
                   :state 'active
                   :status 'unknown
                   :exit-code nil
                   :started-at (float-time)
                   :ended-at nil
                   :log-file log-file
                   :annotation nil
                   :backend backend
                   :server-session-id server-sid
                   :server-socket (when (and server-sid
                                             (fboundp 'vtermrs--session-socket-path))
                                    (vtermrs--session-socket-path))
                   :owner-pid (emacs-pid)
                   :shell shell
                   :process nil)))
    (puthash id session vtermrs-detached--sessions)
    (puthash id t vtermrs-detached--dirty-ids)
    (condition-case err
        (if (eq backend 'server)
            (vtermrs-detached--ensure-poll-timer)
          (vtermrs-detached--start-local-process session))
      (error
       ;; Roll back session registration if local process start fails (M26).
       (remhash id vtermrs-detached--sessions)
       (remhash id vtermrs-detached--dirty-ids)
       (signal (car err) (cdr err))))
    (vtermrs-detached--save-db)
    (when vtermrs-detached-list-auto-refresh
      (vtermrs-detached--refresh-list-buffer))
    session))

;;; Session Selection Helper

(defun vtermrs-detached--one-line (string)
  "Return STRING, or an empty string if nil, with its lines joined into one."
  (replace-regexp-in-string "[ \t]*[\n\r][ \t\n\r]*" " ↵ " (string-trim (or string ""))))

(defun vtermrs-detached--format-candidate (session)
  "Format SESSION as a completion candidate label."
  (let ((state-tag (cond
                    ((vtermrs-detached-session-active-p session) "[RUN]")
                    ((vtermrs-detached-session-succeeded-p session) "[OK]")
                    ((vtermrs-detached-session-failed-p session)
                     (format "[ERR:%s]" (or (vtermrs-detached-session-exit-code session) "?")))
                    (t "[END]")))
        (dur (vtermrs-detached--format-duration (vtermrs-detached-session-duration session)))
        (ann (vtermrs-detached-session-annotation session)))
    (format "%-8s %-8s %s%s  (%s)"
            state-tag
            dur
            (vtermrs-detached--one-line (vtermrs-detached-session-command session))
            (if (and ann (not (string-empty-p ann)))
                (format "  #%s" (vtermrs-detached--one-line ann))
              "")
            (abbreviate-file-name (vtermrs-detached-session-working-directory session)))))

(defun vtermrs-detached--completing-read-session (&optional prompt)
  "Prompt the user to select a detached session."
  (let* ((sessions (vtermrs-detached-get-sessions)))
    (unless sessions
      (user-error "vtermrs-detached: No detached sessions found"))
    (let* ((alist (mapcar (lambda (s)
                            (cons (format "%s  [%s]"
                                          (vtermrs-detached--format-candidate s)
                                          (vtermrs-detached-session-id s))
                                  s))
                          sessions))
           (choice (completing-read (or prompt "Detached session: ")
                                    alist nil t)))
      (cdr (assoc choice alist)))))

(defun vtermrs-detached--session-at-point-or-prompt (&optional prompt)
  "Return session at point in list/view mode, or prompt user."
  (or (and (derived-mode-p 'vtermrs-detached-list-mode)
           (when-let* ((id (tabulated-list-get-id)))
             (vtermrs-detached-get-session id)))
      (and (derived-mode-p 'vtermrs-detached-log-mode)
           vtermrs-detached--view-session-id
           (vtermrs-detached-get-session vtermrs-detached--view-session-id))
      (vtermrs-detached--completing-read-session prompt)))

;;; Interactive Commands

;;;###autoload
(defun vtermrs-detached-shell-command (command &optional suppress-output)
  "Execute COMMAND as a detached shell session.
With prefix argument SUPPRESS-OUTPUT, run in the background without opening
or attaching to the session."
  (interactive
   (list (read-shell-command "Detached shell command: ")
         current-prefix-arg))
  (let ((session (vtermrs-detached-start-session command 'shell-command default-directory)))
    (if suppress-output
        (message "vtermrs-detached: Started [%s] %s"
                 (vtermrs-detached-session-id session)
                 command)
      (vtermrs-detached-open-session session))
    session))

;;;###autoload
(defun vtermrs-detached-compile (command &optional suppress-output)
  "Execute compilation COMMAND as a detached session.
Opens with `compilation-minor-mode' enabled for `next-error' navigation.
With prefix argument SUPPRESS-OUTPUT, run in the background."
  (interactive
   (list (compilation-read-command compile-command)
         current-prefix-arg))
  (setq compile-command command)
  (let ((session (vtermrs-detached-start-session command 'compile default-directory)))
    (if suppress-output
        (message "vtermrs-detached: Compiling in background [%s] %s"
                 (vtermrs-detached-session-id session)
                 command)
      (vtermrs-detached-view-session session))
    session))

;;;###autoload
(defun vtermrs-detached-dired-do-shell-command (command &optional suppress-output)
  "Run detached shell COMMAND on marked Dired files.
Replaces `*' or `?' placeholders with shell-quoted file names, or appends them."
  (interactive
   (list (read-shell-command "Detached dired command: ")
         current-prefix-arg))
  (unless (derived-mode-p 'dired-mode)
    (user-error "vtermrs-detached: Not in a Dired buffer"))
  (let* ((files (dired-get-marked-files t))
         (quoted (mapconcat #'shell-quote-argument files " "))
         ;; Like in Dired, only a `*' or `?' by itself stands for the files.
         (mark "\\(\\`\\|[ \t]\\)[*?]\\([ \t]\\|\\'\\)")
         (expanded (if (string-match-p mark command)
                       (let ((start 0))
                         (while (string-match mark command start)
                           (setq start (+ (match-end 1) (length quoted))
                                 command (concat (substring command 0 (match-end 1)) quoted
                                                 (substring command (match-beginning 2)))))
                         command)
                     (concat command " " quoted))))
    (let ((session (vtermrs-detached-start-session expanded 'dired default-directory)))
      (if suppress-output
          (message "vtermrs-detached: Started dired command [%s]"
                   (vtermrs-detached-session-id session))
        (vtermrs-detached-open-session session))
      session)))

;;;###autoload
(defun vtermrs-detached-attach-session (session)
  "Attach live to an active server-backed detached SESSION.
Falls back to `vtermrs-detached-view-session' if SESSION is inactive or local."
  (interactive (list (vtermrs-detached--session-at-point-or-prompt "Attach session: ")))
  (vtermrs-detached-sync-server-sessions)
  (if (and (eq (vtermrs-detached-session-backend session) 'server)
           (vtermrs-detached-session-active-p session)
           (vtermrs-detached-session-server-session-id session)
           (fboundp 'vtermrs--server-mode-create))
      (vtermrs-detached--with-server-socket (vtermrs-detached-session-server-socket session)
        (vtermrs--server-mode-create (vtermrs-detached-session-server-session-id session)))
    (message "vtermrs-detached: Session is %s; opening log view"
             (if (vtermrs-detached-session-active-p session) "local" "inactive"))
    (vtermrs-detached-view-session session)))

;;;###autoload
(defun vtermrs-detached-open-session (session)
  "Open SESSION (DWIM): attach live if active on server, otherwise view log."
  (interactive (list (vtermrs-detached--session-at-point-or-prompt "Open session: ")))
  (vtermrs-detached-sync-server-sessions)
  (if (and (eq (vtermrs-detached-session-backend session) 'server)
           (vtermrs-detached-session-active-p session)
           (vtermrs-detached-session-server-session-id session)
           (fboundp 'vtermrs--server-mode-create))
      (vtermrs-detached--with-server-socket (vtermrs-detached-session-server-socket session)
        (vtermrs--server-mode-create (vtermrs-detached-session-server-session-id session)))
    (vtermrs-detached-view-session session)))

;;; Log Viewer Mode

(defvar vtermrs-detached-log-mode-map
  (let ((map (make-sparse-keymap)))
    (define-key map (kbd "g") #'vtermrs-detached-log-refresh)
    (define-key map (kbd "r") #'vtermrs-detached-rerun-session)
    (define-key map (kbd "k") #'vtermrs-detached-kill-session)
    (define-key map (kbd "w") #'vtermrs-detached-copy-output)
    (define-key map (kbd "o") #'vtermrs-detached-open-log-file)
    (define-key map (kbd "q") #'quit-window)
    map)
  "Keymap for `vtermrs-detached-log-mode'.")

(define-derived-mode vtermrs-detached-log-mode special-mode "VTermRS-Detached-Log"
  "Major mode for viewing output of a detached `vtermrs' session."
  (setq-local buffer-read-only t)
  (compilation-minor-mode 1)
  (let ((map (make-sparse-keymap)))
    (set-keymap-parent map compilation-minor-mode-map)
    (define-key map (kbd "g") #'vtermrs-detached-log-refresh)
    (setq-local minor-mode-overriding-map-alist
                (cons (cons 'compilation-minor-mode map)
                      minor-mode-overriding-map-alist))))

(defvar-local vtermrs-detached--view-timer nil
  "Timer that shows new output of an active session.")

(defvar-local vtermrs-detached--view-body nil
  "Marker where the output starts, after the header.")

(defvar-local vtermrs-detached--view-tail nil
  "Marker where the last line starts, which is not complete.")

(defvar-local vtermrs-detached--view-offset nil
  "Where the line at `vtermrs-detached--view-tail' starts in the log file.
This is nil if the session has no log file that Emacs can read.")

(defun vtermrs-detached--insert-header (session)
  "Insert what is known about SESSION at point."
  (insert (propertize
           (format "Command: %s\nDir:     %s (%s)\nStatus:  %s  Exit: %s  Duration: %s  Backend: %s\n%s\n"
                   (vtermrs-detached-session-command session)
                   (vtermrs-detached-session-working-directory session)
                   (vtermrs-detached-session-host session)
                   (if (vtermrs-detached-session-active-p session)
                       "active"
                     (symbol-name (vtermrs-detached-session-status session)))
                   (if (vtermrs-detached-session-exit-code session)
                       (number-to-string (vtermrs-detached-session-exit-code session))
                     "-")
                   (vtermrs-detached--format-duration
                    (vtermrs-detached-session-duration session))
                   (vtermrs-detached-session-backend session)
                   (make-string 72 ?─))
           'face 'vtermrs-detached-header-face)))

(defun vtermrs-detached--insert-output (text)
  "Insert TEXT at the end of the buffer as a terminal would show it."
  (let ((start (goto-char (point-max))))
    (insert (replace-regexp-in-string "\r+\n" "\n" text))
    (vtermrs-detached--clean-output start (point-max))
    (ansi-color-apply-on-region start (point-max))))

(defun vtermrs-detached--log-size (session)
  "Return the size of the log file of SESSION, or nil without a readable one."
  (let ((log-file (vtermrs-detached-session-log-file session)))
    (and log-file (file-readable-p log-file)
         (file-attribute-size (file-attributes log-file)))))

(defun vtermrs-detached--read-log-from (path offset)
  "Return the text in PATH from the byte OFFSET as (LINES LAST LENGTH).
LINES are the complete lines, which have LENGTH bytes, and LAST is the rest."
  (with-temp-buffer
    (set-buffer-multibyte nil)
    (insert-file-contents-literally path nil offset (+ offset vtermrs-detached-max-log-bytes))
    (goto-char (point-max))
    (let* ((last (if (search-backward "\n" nil t) (1+ (point)) (point-min)))
           (decode (lambda (start end)
                     (decode-coding-string (buffer-substring start end) 'utf-8-unix))))
      (list (funcall decode (point-min) last) (funcall decode last (point-max))
            (- last (point-min))))))

(defun vtermrs-detached--append-log (session)
  "Append what is new in the log file of SESSION.
The text before stays, with the errors that `compilation-minor-mode' found."
  (let ((start (- (vtermrs-detached--log-size session) vtermrs-detached-max-log-bytes)))
    ;; More than is shown at all: begin again there.
    (when (> start vtermrs-detached--view-offset)
      (setq vtermrs-detached--view-offset start
            ansi-color-context-region nil)
      (delete-region vtermrs-detached--view-body (point-max))
      (set-marker vtermrs-detached--view-tail (point-max))))
  (pcase-let ((`(,lines ,last ,length)
               (vtermrs-detached--read-log-from (vtermrs-detached-session-log-file session)
                                                vtermrs-detached--view-offset)))
    (delete-region vtermrs-detached--view-tail (point-max))
    ;; After a cut the text can start with the rest of a character.
    (when (= vtermrs-detached--view-tail vtermrs-detached--view-body)
      (setq lines (replace-regexp-in-string "\\`[\x3fff80-\x3fffff]+" "" lines)))
    (vtermrs-detached--insert-output lines)
    (set-marker vtermrs-detached--view-tail (point-max))
    (cl-incf vtermrs-detached--view-offset length)
    ;; The last line comes again with its end, in the colors from before it.
    ;; `copy-tree' copies neither markers, which Emacs 28 makes point nowhere, nor
    ;; bool-vectors.
    (let ((context (mapcar (lambda (part) (if (markerp part) (copy-marker part) (copy-tree part)))
                           ansi-color-context-region)))
      ;; It can start with (COLORS FOREGROUND BACKGROUND), with a bool-vector.
      (when (bool-vector-p (car-safe (car context)))
        (setcar (car context) (copy-sequence (caar context))))
      (vtermrs-detached--insert-output last)
      (setq ansi-color-context-region context))
    (let ((excess (- (point-max) vtermrs-detached--view-body vtermrs-detached-max-log-bytes)))
      ;; Not for each line, as that is slow.
      (when (> excess (/ vtermrs-detached-max-log-bytes 4))
        (goto-char (+ vtermrs-detached--view-body excess))
        (forward-line 1)
        (delete-region vtermrs-detached--view-body (min (point) vtermrs-detached--view-tail))))))

(defun vtermrs-detached--render-log-buffer (session)
  "Populate current buffer with SESSION metadata header and ANSI-rendered log."
  (widen)
  (let ((inhibit-read-only t)
        (size (vtermrs-detached--log-size session)))
    (erase-buffer)
    (setq default-directory (vtermrs-detached-session-working-directory session)
          vtermrs-detached--view-session-id (vtermrs-detached-session-id session)
          ansi-color-context-region nil)
    (vtermrs-detached--insert-header session)
    (setq vtermrs-detached--view-body (copy-marker (point))
          vtermrs-detached--view-tail (copy-marker (point))
          vtermrs-detached--view-offset (and size 0))
    (if (not size)
        (vtermrs-detached--insert-output (vtermrs-detached-session-output session nil))
      (vtermrs-detached--append-log session))
    (goto-char (point-min)))
  (vtermrs-detached--follow-session session))

(defun vtermrs-detached--follow-session (session)
  "Update the current buffer while SESSION is active."
  (when (timerp vtermrs-detached--view-timer)
    (cancel-timer vtermrs-detached--view-timer))
  (setq vtermrs-detached--view-timer
        (when (vtermrs-detached-session-active-p session)
          (run-with-timer 1 nil #'vtermrs-detached--update-view (current-buffer) session))))

(defun vtermrs-detached--update-view (buffer session)
  "Show new output of SESSION in BUFFER.
Point and mark stay on their text, or at the end if they are there."
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (save-restriction
        (widen)
        (vtermrs-detached--update-output session)))))

(defun vtermrs-detached--update-output (session)
  "Do the work of `vtermrs-detached--update-view' for SESSION in this buffer."
  (let* ((active (vtermrs-detached-session-active-p session))
         (size (vtermrs-detached--log-size session))
         (inhibit-read-only t)
         (tail (marker-position vtermrs-detached--view-tail))
         ;; Only the last line is written again.
         (place (lambda (pos)
                  (cond ((null pos) nil)
                        ((= pos (point-max)) 'end)
                        ((> pos tail) (- pos tail)))))
         (put (lambda (place set)
                (pcase place
                  ('end (funcall set (point-max)))
                  ((pred integerp) (funcall set (min (+ tail place) (point-max)))))))
         (point (copy-marker (point)))
         (point-place (funcall place (point)))
         (mark-place (funcall place (mark t)))
         (windows (mapcar (lambda (win) (cons win (funcall place (window-point win))))
                          (get-buffer-window-list (current-buffer) nil t))))
    (when (or windows (not active))
      (cond
       ;; Another log than before.
       ((and size vtermrs-detached--view-offset
             (< size vtermrs-detached--view-offset))
        (vtermrs-detached--render-log-buffer session))
       ((and size vtermrs-detached--view-offset
             (> size vtermrs-detached--view-offset))
        (setq tail (copy-marker tail))
        (vtermrs-detached--append-log session))
       ;; Without a file, all of it comes from the server: once, at the end.
       ((and (not active) (null vtermrs-detached--view-offset))
        (delete-region vtermrs-detached--view-body (point-max))
        (vtermrs-detached--insert-output (vtermrs-detached-session-output session nil))))
      (unless active
        (let ((old (marker-position vtermrs-detached--view-body)))
          (goto-char vtermrs-detached--view-body)
          (vtermrs-detached--insert-header session)
          (set-marker vtermrs-detached--view-body (point))
          (delete-region (point-min) old)))
      (goto-char point)
      (funcall put point-place #'goto-char)
      (funcall put mark-place (lambda (pos) (set-marker (mark-marker) pos)))
      (pcase-dolist (`(,win . ,place) windows)
        (funcall put place (lambda (pos) (set-window-point win pos)))))
    (set-marker point nil)
    (vtermrs-detached--follow-session session)))

(defun vtermrs-detached-log-refresh ()
  "Refresh the current detached session log buffer."
  (interactive)
  (unless vtermrs-detached--view-session-id
    (user-error "vtermrs-detached: No session associated with this buffer"))
  (vtermrs-detached-sync-server-sessions)
  (let ((session (vtermrs-detached-get-session vtermrs-detached--view-session-id)))
    (unless session
      (user-error "vtermrs-detached: Session %s no longer exists"
                  vtermrs-detached--view-session-id))
    (vtermrs-detached--render-log-buffer session)))

;;;###autoload
(defun vtermrs-detached-view-session (session)
  "View the captured output of SESSION in a dedicated buffer."
  (interactive (list (vtermrs-detached--session-at-point-or-prompt "View session: ")))
  (let* ((id (or (vtermrs-detached-session-id session) ""))
         (short-id (if (> (length id) 11)
                       (substring id (- (length id) 11))
                     id))
         (clean-cmd (replace-regexp-in-string
                     "[\r\n\t]+" " "
                     (or (vtermrs-detached-session-command session) "")))
         (buf-name (if (string-empty-p short-id)
                       (format "*vtermrs-detached: %s*"
                               (truncate-string-to-width clean-cmd 48 nil nil "..."))
                     (format "*vtermrs-detached[%s]: %s*"
                             short-id
                             (truncate-string-to-width clean-cmd 40 nil nil "..."))))
         (buf (get-buffer-create buf-name)))
    (with-current-buffer buf
      (vtermrs-detached-log-mode)
      (vtermrs-detached--render-log-buffer session))
    (pop-to-buffer buf)
    buf))

;;;###autoload
(defun vtermrs-detached-rerun-session (session &optional suppress-output)
  "Re-run SESSION's command in its original working directory and origin.
With prefix argument SUPPRESS-OUTPUT, run in the background."
  (interactive
   (list (vtermrs-detached--session-at-point-or-prompt "Rerun session: ")
         current-prefix-arg))
  (let ((new-session (vtermrs-detached-start-session
                      (vtermrs-detached-session-command session)
                      (vtermrs-detached-session-origin session)
                      (vtermrs-detached-session-working-directory session)
                      (vtermrs-detached-session-shell session))))
    (unless suppress-output
      (vtermrs-detached-open-session new-session))
    new-session))

(defun vtermrs-detached--foreign-active-local-p (session)
  "Return non-nil if SESSION is an active local session owned by another live Emacs PID (R11-H06)."
  (and (eq (vtermrs-detached-session-backend session) 'local)
       (eq (vtermrs-detached-session-state session) 'active)
       (null (vtermrs-detached-session-process session))
       (let ((owner (vtermrs-detached-session-owner-pid session)))
         (and owner
              (not (= owner (emacs-pid)))
              (vtermrs-detached--pid-alive-p owner)))))

;;;###autoload
(defun vtermrs-detached-kill-session (session)
  "Terminate an active detached SESSION."
  (interactive (list (vtermrs-detached--session-at-point-or-prompt "Kill session: ")))
  (unless (vtermrs-detached-session-active-p session)
    (user-error "vtermrs-detached: Session %s is already inactive"
                (vtermrs-detached-session-id session)))
  (pcase (vtermrs-detached-session-backend session)
    ('server
     (when-let* ((sid (vtermrs-detached-session-server-session-id session)))
       (vtermrs-detached--with-server-socket (vtermrs-detached-session-server-socket session)
         (unless (and (fboundp 'vtermrs--session-server-running-p)
                      (vtermrs--session-server-running-p)
                      (fboundp 'vtermrs--session-server-kill-session)
                      (vtermrs--session-server-kill-session sid))
           (user-error "vtermrs-detached: Failed to kill server session %s" sid)))))
    ('local
     (when (vtermrs-detached--foreign-active-local-p session)
       (user-error "vtermrs-detached: Session %s is running in another Emacs process (PID %d)"
                   (vtermrs-detached-session-id session)
                   (vtermrs-detached-session-owner-pid session)))
     (let ((proc (vtermrs-detached-session-process session)))
       (when (and (processp proc) (process-live-p proc))
         (ignore-errors (set-process-filter proc nil))
         (ignore-errors (set-process-sentinel proc nil))
         (delete-process proc)))))
  (vtermrs-detached--finalize-session session -1)
  (message "vtermrs-detached: Killed session %s" (vtermrs-detached-session-id session)))

;;;###autoload
(defun vtermrs-detached-delete-session (session)
  "Delete SESSION from the database and remove its log file."
  (interactive (list (vtermrs-detached--session-at-point-or-prompt "Delete session: ")))
  (when (vtermrs-detached--foreign-active-local-p session)
    (user-error "vtermrs-detached: Cannot delete session %s owned by another live Emacs (PID %d)"
                (vtermrs-detached-session-id session)
                (vtermrs-detached-session-owner-pid session)))
  (when (vtermrs-detached-session-active-p session)
    (vtermrs-detached-kill-session session))
  (let ((log-file (vtermrs-detached-session-log-file session)))
    (when (and log-file (file-exists-p log-file))
      (condition-case err
          (delete-file log-file)
        (error
         (user-error "vtermrs-detached: Failed to delete log file %s (%s); session preserved"
                     log-file (error-message-string err))))))
  (let ((sid (vtermrs-detached-session-id session)))
    (puthash sid t vtermrs-detached--deleted-ids)
    (remhash sid vtermrs-detached--dirty-ids)
    (remhash sid vtermrs-detached--annotation-dirty-ids)
    (remhash sid vtermrs-detached--loaded-ids)
    (remhash sid vtermrs-detached--sessions))
  (vtermrs-detached--save-db)
  (when vtermrs-detached-list-auto-refresh
    (vtermrs-detached--refresh-list-buffer))
  (message "vtermrs-detached: Deleted session %s" (vtermrs-detached-session-id session)))

;;;###autoload
(defun vtermrs-detached-delete-inactive-sessions ()
  "Delete all inactive detached sessions and their log files."
  (interactive)
  (vtermrs-detached-initialize)
  (let ((to-delete nil))
    (maphash (lambda (_id s)
               (unless (vtermrs-detached-session-active-p s)
                 (push s to-delete)))
             vtermrs-detached--sessions)
    (let ((deleted 0)
          (failed 0))
      (dolist (s to-delete)
        (let ((log-file (vtermrs-detached-session-log-file s))
              (sid (vtermrs-detached-session-id s))
              (log-ok t))
          (when (and log-file (file-exists-p log-file))
            (condition-case err
                (delete-file log-file)
              (error
               (setq log-ok nil
                     failed (1+ failed))
               (message "vtermrs-detached: Failed to delete log %s (%s); preserving session %s"
                        log-file (error-message-string err) sid))))
          (when log-ok
            (setq deleted (1+ deleted))
            (puthash sid t vtermrs-detached--deleted-ids)
            (remhash sid vtermrs-detached--dirty-ids)
            (remhash sid vtermrs-detached--annotation-dirty-ids)
            (remhash sid vtermrs-detached--loaded-ids)
            (remhash sid vtermrs-detached--sessions))))
      (when (> deleted 0)
        (vtermrs-detached--save-db))
      (when vtermrs-detached-list-auto-refresh
        (vtermrs-detached--refresh-list-buffer))
      (if (> failed 0)
          (message "vtermrs-detached: Deleted %d inactive session(s); %d preserved due to log deletion errors"
                   deleted failed)
        (message "vtermrs-detached: Deleted %d inactive session(s)" deleted))
      deleted)))

;;;###autoload
(defun vtermrs-detached-copy-output (session)
  "Copy ANSI-stripped output of SESSION to the kill ring."
  (interactive (list (vtermrs-detached--session-at-point-or-prompt "Copy output of session: ")))
  (let ((text (vtermrs-detached-session-output session t)))
    (kill-new text)
    (message "vtermrs-detached: Copied %d chars from session %s"
             (length text) (vtermrs-detached-session-id session))
    text))

;;;###autoload
(defun vtermrs-detached-open-log-file (session)
  "Open the raw log file of SESSION."
  (interactive (list (vtermrs-detached--session-at-point-or-prompt "Open log file: ")))
  (let ((log-file (vtermrs-detached-session-log-file session)))
    (unless (and log-file (file-exists-p log-file))
      (user-error "vtermrs-detached: Log file does not exist for session %s"
                  (vtermrs-detached-session-id session)))
    (find-file log-file)))

;;;###autoload
(defun vtermrs-detached-annotate-session (session annotation)
  "Set ANNOTATION string on SESSION and persist to DB."
  (interactive
   (let ((s (vtermrs-detached--session-at-point-or-prompt "Annotate session: ")))
     (list s (read-string "Annotation (empty to clear): "
                          (or (vtermrs-detached-session-annotation s) "")))))
  (setf (vtermrs-detached-session-annotation session)
        (if (and (stringp annotation) (not (string-empty-p (string-trim annotation))))
            (string-trim annotation)
          nil))
  (puthash (vtermrs-detached-session-id session) t vtermrs-detached--annotation-dirty-ids)
  (vtermrs-detached--save-db)
  (when vtermrs-detached-list-auto-refresh
    (vtermrs-detached--refresh-list-buffer))
  session)

;;;###autoload
(defun vtermrs-detached-diff-sessions (session1 session2)
  "Display a unified diff between the ANSI-stripped outputs of SESSION1 and SESSION2."
  (interactive
   (list (vtermrs-detached--session-at-point-or-prompt "First session to diff: ")
         (vtermrs-detached--completing-read-session "Second session to diff: ")))
  (let* ((res1 (vtermrs-detached-session-output-with-meta session1 t))
         (res2 (vtermrs-detached-session-output-with-meta session2 t))
         (buf1 (generate-new-buffer (format " *vtermrs-diff-%s*" (vtermrs-detached-session-id session1))))
         (buf2 (generate-new-buffer (format " *vtermrs-diff-%s*" (vtermrs-detached-session-id session2)))))
    (unwind-protect
        (progn
          (with-current-buffer buf1
            (when (cdr res1)
              (insert (format "[vtermrs-detached: WARNING — log truncated to last %d bytes; prefix differences may not be shown]\n"
                              vtermrs-detached-max-log-bytes)))
            (insert (car res1)))
          (with-current-buffer buf2
            (when (cdr res2)
              (insert (format "[vtermrs-detached: WARNING — log truncated to last %d bytes; prefix differences may not be shown]\n"
                              vtermrs-detached-max-log-bytes)))
            (insert (car res2)))
          (when (or (cdr res1) (cdr res2))
            (message "vtermrs-detached: Warning — one or both logs were truncated; diff compares only the trailing %d bytes"
                     vtermrs-detached-max-log-bytes))
          (let ((diff-buf (diff-no-select buf1 buf2 nil 'noasync)))
            (pop-to-buffer diff-buf)
            diff-buf))
      (when (buffer-live-p buf1) (kill-buffer buf1))
      (when (buffer-live-p buf2) (kill-buffer buf2)))))

;;; Tabulated List UI

(defun vtermrs-detached--status-badge (session)
  "Return a propertized status badge string for SESSION."
  (cond
   ((vtermrs-detached-session-active-p session)
    (propertize "active" 'face 'vtermrs-detached-active-face))
   ((vtermrs-detached-session-succeeded-p session)
    (propertize "success" 'face 'vtermrs-detached-success-face))
   ((vtermrs-detached-session-failed-p session)
    (propertize "failure" 'face 'vtermrs-detached-failure-face))
   (t
    (propertize "unknown" 'face 'vtermrs-detached-unknown-face))))

(defun vtermrs-detached--matches-filter-p (session regexp)
  "Return non-nil if SESSION matches REGEXP."
  (if (or (null regexp) (string-empty-p regexp))
      t
    (condition-case nil
        (let ((case-fold-search t))
          (or (string-match-p regexp (or (vtermrs-detached-session-command session) ""))
              (string-match-p regexp (or (vtermrs-detached-session-working-directory session) ""))
              (string-match-p regexp (or (vtermrs-detached-session-host session) ""))
              (string-match-p regexp (or (vtermrs-detached-session-annotation session) ""))
              (string-match-p regexp (symbol-name (or (vtermrs-detached-session-status session) 'unknown)))
              (string-match-p regexp (symbol-name (or (vtermrs-detached-session-state session) 'inactive)))))
      (invalid-regexp nil))))

(defun vtermrs-detached--list-entries ()
  "Build `tabulated-list-entries' for `vtermrs-detached-list-mode'."
  (let ((filter vtermrs-detached--list-filter)
        (entries nil))
    (dolist (s (vtermrs-detached-get-sessions))
      (when (vtermrs-detached--matches-filter-p s filter)
        (push (list (vtermrs-detached-session-id s)
                    (vector
                     (vtermrs-detached--status-badge s)
                     (if (vtermrs-detached-session-exit-code s)
                         (number-to-string (vtermrs-detached-session-exit-code s))
                       "-")
                     (vtermrs-detached--format-duration
                      (vtermrs-detached-session-duration s))
                     (or (vtermrs-detached-session-host s) "localhost")
                     (abbreviate-file-name
                      (or (vtermrs-detached-session-working-directory s) ""))
                     (vtermrs-detached--one-line (vtermrs-detached-session-command s))
                     (vtermrs-detached--one-line (vtermrs-detached-session-annotation s))))
              entries)))
    (nreverse entries)))

(defun vtermrs-detached--list-command-bar-items ()
  "Return top command bar items for `vtermrs-detached-list-mode'."
  '(("RET" "Open" vtermrs-detached-open-session)
    ("a" "Attach" vtermrs-detached-attach-session)
    ("v" "View" vtermrs-detached-view-session)
    ("!" "Run" vtermrs-detached-shell-command)
    ("C" "Compile" vtermrs-detached-compile)
    ("r" "Rerun" vtermrs-detached-rerun-session)
    ("k" "Kill" vtermrs-detached-kill-session)
    ("d" "Del" vtermrs-detached-delete-session)
    ("x" "Clean" vtermrs-detached-delete-inactive-sessions)
    ("=" "Diff" vtermrs-detached-diff-sessions)
    ("/" "Filter" vtermrs-detached-list-narrow)
    ("g" "Refresh" vtermrs-detached-list-refresh)
    ("S" "Sessions" vtermrs-list-sessions)
    ("q" "Quit" quit-window)))

(defun vtermrs-detached--install-list-command-bar ()
  "Install or refresh the top command bar in the detached list buffer."
  (when (fboundp 'vtermrs--install-command-bar)
    (let* ((count (length tabulated-list-entries))
           (prefix (if (and vtermrs-detached--list-filter
                            (not (string-empty-p vtermrs-detached--list-filter)))
                       (format "Detached (%d | /%s/)" count vtermrs-detached--list-filter)
                     (format "Detached (%d)" count))))
      (vtermrs--install-command-bar
       (vtermrs-detached--list-command-bar-items)
       prefix))))

(defun vtermrs-detached--refresh-list-buffer ()
  "Refresh `vtermrs-detached-list-buffer-name' if it exists."
  (when-let* ((buf (get-buffer vtermrs-detached-list-buffer-name)))
    (when (buffer-live-p buf)
      (with-current-buffer buf
        (when (derived-mode-p 'vtermrs-detached-list-mode)
          (setq vtermrs--command-bar-reinstaller #'vtermrs-detached--install-list-command-bar)
          (setq tabulated-list-entries (vtermrs-detached--list-entries))
          (tabulated-list-print t))))))

(defun vtermrs-detached-list-narrow (regexp)
  "Narrow the detached sessions list to entries matching REGEXP."
  (interactive "sFilter sessions (regexp): ")
  (when (and (stringp regexp) (not (string-empty-p regexp)))
    (condition-case err
        (string-match-p regexp "")
      (invalid-regexp
       (user-error "vtermrs-detached: Invalid filter regexp: %s"
                   (error-message-string err)))))
  (setq vtermrs-detached--list-filter (if (string-empty-p regexp) nil regexp))
  (vtermrs-detached--refresh-list-buffer))

(defun vtermrs-detached-list-clear-filter ()
  "Clear any active filter in the detached sessions list."
  (interactive)
  (setq vtermrs-detached--list-filter nil)
  (vtermrs-detached--refresh-list-buffer))

(defun vtermrs-detached-list-refresh ()
  "Reload DB, sync server state, and refresh the detached sessions list."
  (interactive)
  (vtermrs-detached--load-db)
  (vtermrs-detached-sync-server-sessions)
  (vtermrs-detached--refresh-list-buffer))

(defvar vtermrs-detached-list-mode-map
  (let ((map (make-sparse-keymap)))
    (define-key map (kbd "RET") #'vtermrs-detached-open-session)
    (define-key map (kbd "a") #'vtermrs-detached-attach-session)
    (define-key map (kbd "v") #'vtermrs-detached-view-session)
    (define-key map (kbd "!") #'vtermrs-detached-shell-command)
    (define-key map (kbd "C") #'vtermrs-detached-compile)
    (define-key map (kbd "r") #'vtermrs-detached-rerun-session)
    (define-key map (kbd "k") #'vtermrs-detached-kill-session)
    (define-key map (kbd "d") #'vtermrs-detached-delete-session)
    (define-key map (kbd "x") #'vtermrs-detached-delete-inactive-sessions)
    (define-key map (kbd "=") #'vtermrs-detached-diff-sessions)
    (define-key map (kbd "w") #'vtermrs-detached-copy-output)
    (define-key map (kbd "o") #'vtermrs-detached-open-log-file)
    (define-key map (kbd "A") #'vtermrs-detached-annotate-session)
    (define-key map (kbd "/") #'vtermrs-detached-list-narrow)
    (define-key map (kbd "c") #'vtermrs-detached-list-clear-filter)
    (define-key map (kbd "S") #'vtermrs-list-sessions)
    (define-key map (kbd "g") #'vtermrs-detached-list-refresh)
    map)
  "Keymap for `vtermrs-detached-list-mode'.")

(define-derived-mode vtermrs-detached-list-mode tabulated-list-mode "VTermRS-Detached"
  "Major mode for managing detached `vtermrs' sessions."
  (setq tabulated-list-format
        [("Status" 9 t)
         ("Exit" 5 t)
         ("Duration" 10 t)
         ("Host" 12 t)
         ("Directory" 24 t)
         ("Command" 36 t)
         ("Annotation" 20 t)])
  (setq tabulated-list-padding 2)
  (tabulated-list-init-header)
  (add-hook 'tabulated-list-revert-hook #'vtermrs-detached-list-refresh nil t))

;;;###autoload
(defun vtermrs-detached-list-sessions ()
  "Display a tabulated list of all detached `vtermrs' sessions."
  (interactive)
  (vtermrs-detached-initialize)
  (let ((buf (get-buffer-create vtermrs-detached-list-buffer-name)))
    (with-current-buffer buf
      (unless (derived-mode-p 'vtermrs-detached-list-mode)
        (vtermrs-detached-list-mode))
      (setq vtermrs--command-bar-reinstaller #'vtermrs-detached--install-list-command-bar)
      (setq tabulated-list-entries (vtermrs-detached--list-entries))
      (tabulated-list-print t))
    (pop-to-buffer buf)
    buf))

;;; Org Babel Integration

(defun vtermrs-detached--org-babel-enabled-arg-p (val)
  "Return non-nil if Org Babel `:detached' header value VAL enables detachment."
  (and val
       (not (member (if (stringp val) (downcase (string-trim val)) val)
                    '("no" "nil" "false" "0" 0 no)))))

(defun vtermrs-detached--org-babel-command (body params stdin cmdline shell)
  "Return the command for an Org block with BODY, PARAMS, STDIN and CMDLINE in SHELL."
  (when (or stdin (not (member (cdr (assq :shebang params)) '(nil ""))))
    (user-error "vtermrs-detached: :detached does not work with :stdin or :shebang"))
  (let ((args (and cmdline (string-trim (format "%s" cmdline))))
        (program (shell-quote-argument shell)))
    (cond
     ((or (null args) (string-empty-p args)) body)
     ((string-match-p "csh\\'" shell)
      (user-error "vtermrs-detached: :detached does not work with :cmdline in %s" shell))
     ;; As in Org, ARGS are shell code after the program, such as a pipe.
     (t (format "%s -c %s %s %s" program (shell-quote-argument body)
                (if (string-match-p "fish\\'" shell) "--" program)
                args)))))

(defun vtermrs-detached--org-babel-sh-advice (orig-fun session body &optional params &rest rest)
  "Around-advice for `org-babel-sh-evaluate' supporting `:detached' header arg."
  (if (and (listp params)
           (vtermrs-detached--org-babel-enabled-arg-p (cdr (assq :detached params))))
      (let* ((param-dir (cdr (assq :dir params)))
             (dir (if (and (stringp param-dir)
                           (or (file-name-absolute-p param-dir)
                               (file-remote-p param-dir)))
                      param-dir
                    default-directory))
             ;; Org binds `shell-file-name' to the shell of the block.
             (shell (or (and (not (file-remote-p dir)) (executable-find shell-file-name))
                        (vtermrs-detached--shell-in-directory shell-file-name dir)))
             (s (vtermrs-detached-start-session
                 (vtermrs-detached--org-babel-command
                  body params (car rest) (cadr rest) shell)
                 'org-babel dir shell)))
        (format "vtermrs-detached session %s started (%s)"
                (vtermrs-detached-session-id s)
                (vtermrs-detached-session-log-file s)))
    (if (or params rest)
        (apply orig-fun session body params rest)
      (funcall orig-fun session body))))

;;;###autoload
(defun vtermrs-detached-org-babel-enable ()
  "Enable `:detached t' header argument support for Org Babel shell blocks."
  (interactive)
  (advice-add 'org-babel-sh-evaluate :around #'vtermrs-detached--org-babel-sh-advice)
  (message "vtermrs-detached: Org Babel :detached integration enabled"))

;;;###autoload
(defun vtermrs-detached-org-babel-disable ()
  "Disable `:detached t' header argument support for Org Babel shell blocks."
  (interactive)
  (advice-remove 'org-babel-sh-evaluate #'vtermrs-detached--org-babel-sh-advice)
  (message "vtermrs-detached: Org Babel :detached integration disabled"))

(provide 'vtermrs-detached)
;;; vtermrs-detached.el ends here
