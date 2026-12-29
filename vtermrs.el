;;; vtermrs.el --- Rust-based terminal emulator for Emacs -*- lexical-binding: t; -*-

;; Author: emacs-vtermrs contributors
;; Version: 0.1.74
;; Package-Requires: ((emacs "27.1"))
;; Keywords: terminals
;; URL: https://github.com/hwiorn/Emacs-VTermRS

;;; Commentary:

;; vtermrs is a Rust-based terminal emulator for Emacs.
;; It provides its own API (vtermrs--*) and can coexist with the original
;; C-based vterm package.
;;
;; Usage:
;;   (require 'vtermrs)
;;   (vtermrs)  ; or M-x vtermrs
;;
;; For drop-in replacement of vterm.el, use vtermrs-compat.el:
;;   (require 'vtermrs-compat)
;;
;; The two packages can coexist:
;;   - vterm uses vterm-module.so (C) with vterm--* functions
;;   - vtermrs uses vtermrs-module.so (Rust) with vtermrs--* functions

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'json)
(require 'url)

;;; ============================================================
;;; Module Loading and Installation
;;; ============================================================

(defconst vtermrs-module-name "vtermrs-module"
  "Name of the vtermrs dynamic module.")

(defcustom vtermrs-github-repo "hwiorn/Emacs-VTermRS"
  "GitHub repository (OWNER/REPO) for vtermrs prebuilt releases."
  :type 'string
  :group 'vtermrs)

(defcustom vtermrs-version "0.1.74"
  "Release version tag (without leading `v') or \"latest\" for prebuilt downloads."
  :type 'string
  :group 'vtermrs)

(defcustom vtermrs-github-token nil
  "Optional GitHub token (or env `VTERMRS_GITHUB_TOKEN' / `GITHUB_TOKEN') for downloading
prebuilt binaries from private repositories."
  :type '(choice (const :tag "None" nil) string)
  :group 'vtermrs)

(defvar vtermrs--module-loaded nil
  "Non-nil if the vtermrs module has been loaded.")

(defvar vtermrs--source-dir
  (file-name-directory
   (file-truename (or load-file-name buffer-file-name default-directory)))
  "Directory containing vtermrs source files (symlinks resolved for Elpaca/straight).")

(defcustom vtermrs-install-dir
  (expand-file-name "vtermrs" user-emacs-directory)
  "Directory for vtermrs module and server binary installation."
  :type 'directory
  :group 'vtermrs)

(defcustom vtermrs-server-install-dir
  (expand-file-name "bin" (or (getenv "XDG_DATA_HOME")
                              (expand-file-name ".local" "~")))
  "Directory for vtermrs server binary installation.
Used for both local and remote installations."
  :type 'directory
  :group 'vtermrs)

(defcustom vtermrs-compile-features
  '("backend-libvtermrs" "backend-wezterm" "backend-ghostty" "backend-alacritty")
  "Cargo features to enable when compiling vtermrs module."
  :type '(repeat string)
  :group 'vtermrs)

(defun vtermrs--system-info ()
  "Return system info as (OS . ARCH) for download selection."
  (let ((os (pcase system-type
              ('darwin "macos")
              ('gnu/linux "linux")
              ('windows-nt "windows")
              (_ nil)))
        (arch (pcase (car (split-string system-configuration "-"))
                ((or "x86_64" "amd64") "x86_64")
                ((or "aarch64" "arm64") "aarch64")
                ((or "armv7l" "armv7" "armhf" "arm") "armv7")
                (_ nil))))
    (cons os arch)))

(defun vtermrs--module-extension ()
  "Return the dynamic module extension for current OS."
  (pcase system-type
    ('darwin ".dylib")
    ('windows-nt ".dll")
    (_ ".so")))

(defun vtermrs--find-module ()
  "Find the vtermrs dynamic module file.
Returns the path to the module or nil if not found."
  (let* ((ext (vtermrs--module-extension))
         (is-win (eq system-type 'windows-nt))
         (cargo-names (if is-win
                          (list (concat "emacs_vtermrs" ext)
                                (concat "libemacs_vtermrs" ext))
                        (list (concat "libemacs_vtermrs" ext))))
         (candidates
          (append
           ;; Installed location
           (list (expand-file-name (concat "vtermrs-module" ext) vtermrs-install-dir))
           ;; Development / release bundle in source dir
           (when vtermrs--source-dir
             (append
              (list (expand-file-name (concat "vtermrs-module" ext) vtermrs--source-dir)
                    (expand-file-name "vtermrs-module.so" vtermrs--source-dir)
                    (expand-file-name "vtermrs-module.dylib" vtermrs--source-dir)
                    (expand-file-name "vtermrs-module.dll" vtermrs--source-dir))
              (mapcar (lambda (n) (expand-file-name (concat "target/release/" n) vtermrs--source-dir))
                      cargo-names)
              (mapcar (lambda (n) (expand-file-name (concat "target/debug/" n) vtermrs--source-dir))
                      cargo-names))))))
    (cl-find-if #'file-exists-p candidates)))

(defun vtermrs--release-download-base-url ()
  "Return GitHub release download base URL for `vtermrs-version'."
  (if (or (null vtermrs-version)
          (string= vtermrs-version "latest"))
      (format "https://github.com/%s/releases/latest/download" vtermrs-github-repo)
    (format "https://github.com/%s/releases/download/v%s"
            vtermrs-github-repo vtermrs-version)))

(defun vtermrs--download-url (artifact)
  "Return download URL for ARTIFACT (\"vtermrs-module\" or \"vtermrs\")."
  (let* ((info (vtermrs--system-info))
         (os (car info))
         (arch (cdr info))
         (ext (cond
               ((string= artifact "vtermrs-module") (vtermrs--module-extension))
               ((string= os "windows") ".exe")
               (t ""))))
    (unless (and os arch)
      (error "Unsupported system: %s" system-configuration))
    (format "%s/%s-%s-%s%s"
            (vtermrs--release-download-base-url)
            artifact
            os
            arch
            ext)))

(defun vtermrs--valid-binary-file-p (file)
  "Return non-nil if FILE begins with a valid ELF, Mach-O, or PE/MZ magic header."
  (when (and (file-exists-p file)
             (> (or (file-attribute-size (file-attributes file)) 0) 1024))
    (with-temp-buffer
      (set-buffer-multibyte nil)
      (insert-file-contents-literally file nil 0 4)
      (when (>= (buffer-size) 2)
        (let ((hdr (buffer-string)))
          (or (and (>= (length hdr) 4)
                   (member hdr (list (unibyte-string #x7f ?E ?L ?F)
                                     (unibyte-string #xfe #xed #xfa #xce)
                                     (unibyte-string #xce #xfa #xed #xfe)
                                     (unibyte-string #xfe #xed #xfa #xcf)
                                     (unibyte-string #xcf #xfa #xed #xfe)
                                     (unibyte-string #xca #xfe #xba #xbe)
                                     (unibyte-string #xbe #xba #xfe #xca))))
              (string-prefix-p "MZ" hdr)))))))

(defun vtermrs--release-checksum (url)
  "Return the SHA-256 checksum of the release file at URL, from the same release."
  (let ((sums (make-temp-file "vtermrs-checksums"))
        (case-fold-search nil))
    (unwind-protect
        (progn
          (url-copy-file (concat (file-name-directory url) "SHA256SUMS.txt") sums t)
          (with-temp-buffer
            (insert-file-contents sums)
            (if (re-search-forward
                 (format "^\\([0-9a-f]\\{64\\}\\) [ *]%s$"
                         (regexp-quote (file-name-nondirectory url)))
                 nil t)
                (match-string 1)
              (error "No checksum for %s; Emacs needs to reach SHA256SUMS.txt beside it" url))))
      (delete-file sums))))

(defun vtermrs--download-file (url dest &optional callback)
  "Download release file from URL to DEST, verifying its checksum and binary magic.
If CALLBACK is provided, call it with (success . message) when done."
  (make-directory (file-name-directory dest) t)
  (let* ((temp-file (make-temp-file (concat (expand-file-name dest) ".")))
         (token (or vtermrs-github-token
                    (getenv "VTERMRS_GITHUB_TOKEN")
                    (getenv "GITHUB_TOKEN")))
         (url-request-extra-headers
          (if token
              `(("Authorization" . ,(format "Bearer %s" token))
                ("Accept" . "application/octet-stream"))
            '(("Accept" . "application/octet-stream")))))
    (unwind-protect
        (progn
          (url-copy-file url temp-file t)
          (unless (vtermrs--valid-binary-file-p temp-file)
            (error "Downloaded file from %s is empty, HTML error page, or invalid binary" url))
          ;; A connection that ends too early is no error for `url-copy-file'.
          (unless (equal (vtermrs--release-checksum url)
                         (with-temp-buffer
                           (set-buffer-multibyte nil)
                           (insert-file-contents-literally temp-file)
                           (secure-hash 'sha256 (current-buffer))))
            (error "Downloaded file from %s is incomplete or damaged; try again" url))
          (rename-file temp-file dest t)
          (unless (eq system-type 'windows-nt)
            (set-file-modes dest #o755))
          (when callback
            (funcall callback (cons t (format "Downloaded to %s" dest)))))
      (when (file-exists-p temp-file)
        (delete-file temp-file)))))

(defun vtermrs--resolve-compile-features ()
  "Return the list of Cargo features safe to compile on the current host.
Omits `backend-ghostty' on Windows (unsupported) or on Unix hosts lacking
Zig 0.14.x/0.15.x so local source builds succeed out of the box."
  (let ((features (copy-sequence vtermrs-compile-features)))
    (when (member "backend-ghostty" features)
      (if (eq system-type 'windows-nt)
          (setq features (delete "backend-ghostty" features))
        (let ((zig-ver (and (executable-find "zig")
                            (string-trim (shell-command-to-string "zig version 2>/dev/null")))))
          (unless (and zig-ver
                       (or (string-prefix-p "0.15." zig-ver)
                           (string-prefix-p "0.14." zig-ver)))
            (setq features (delete "backend-ghostty" features))))))
    features))

(defun vtermrs--compile-module ()
  "Compile vtermrs module using Cargo."
  (interactive)
  (unless (executable-find "cargo")
    (error "Cargo not found. Please install Rust: https://rustup.rs"))
  (let* ((source-dir (file-truename vtermrs--source-dir))
         (default-directory source-dir)
         (feature-list (vtermrs--resolve-compile-features))
         (features (mapconcat #'identity feature-list ","))
         (cmd (format "cargo build --release --lib --no-default-features --features \"%s\"" features))
         (buffer (get-buffer-create "*vtermrs-compile*")))
    (unless (file-exists-p (expand-file-name "Cargo.toml" source-dir))
      (error "vtermrs: Cargo.toml not found in %s" source-dir))
    (with-current-buffer buffer
      (erase-buffer)
      (insert (format "Compiling vtermrs module in %s...\n" source-dir))
      (when (and (member "backend-ghostty" vtermrs-compile-features)
                 (not (member "backend-ghostty" feature-list)))
        (insert "Note: no Zig that fits; building without backend-ghostty.\n"))
      (insert (format "\n$ %s\n\n" cmd)))
    (display-buffer buffer)
    (let ((proc (start-process-shell-command "vtermrs-compile" buffer cmd)))
      (set-process-sentinel
       proc
       (lambda (p _event)
         (when (eq (process-status p) 'exit)
           (if (= (process-exit-status p) 0)
               (progn
                 (when (buffer-live-p buffer)
                   (with-current-buffer buffer
                     (goto-char (point-max))
                     (insert "\n\nCompilation successful!\n")
                     (insert "Installing module...\n")))
                 (vtermrs--install-compiled-module)
                 (unless vtermrs--module-loaded
                   (when (vtermrs--find-module)
                     (vtermrs--load-module)))
                 (message "vtermrs: Module compiled, installed, and loaded successfully"))
             (when (buffer-live-p buffer)
               (with-current-buffer buffer
                 (goto-char (point-max))
                 (insert "\n\nCompilation FAILED.\n")))
             (message "vtermrs: Compilation failed. See *vtermrs-compile* buffer"))))))))

(defun vtermrs--install-compiled-module ()
  "Install compiled module to `vtermrs-install-dir'."
  (let* ((ext (vtermrs--module-extension))
         (lib-prefix (if (eq system-type 'windows-nt) "" "lib"))
         (target-dir (or (vtermrs--non-empty-string (getenv "CARGO_TARGET_DIR"))
                         (expand-file-name "target" vtermrs--source-dir)))
         (src (expand-file-name (concat "release/" lib-prefix "emacs_vtermrs" ext)
                                target-dir))
         (dest (expand-file-name (concat "vtermrs-module" ext) vtermrs-install-dir)))
    (when (file-exists-p src)
      (make-directory vtermrs-install-dir t)
      ;; Not into the old file, which this Emacs can have loaded.
      (let ((temp (make-temp-file (concat dest "."))))
        (unwind-protect
            (progn
              (copy-file src temp t)
              (set-file-modes temp #o755)
              (rename-file temp dest t))
          (when (file-exists-p temp)
            (delete-file temp)))))))

(defun vtermrs--prompt-install-module ()
  "Prompt user to download or compile the vtermrs module."
  (let ((choice (read-char-choice
                 "vtermrs module not found. [d]ownload prebuilt, [c]ompile from source, [q]uit? "
                 '(?d ?c ?q))))
    (pcase choice
      (?d (vtermrs-download-module))
      (?c (vtermrs--compile-module))
      (?q (error "vtermrs: Module installation cancelled")))))

;;;###autoload
(defun vtermrs-download-module ()
  "Download prebuilt vtermrs module from GitHub releases."
  (interactive)
  (let* ((url (vtermrs--download-url "vtermrs-module"))
         (dest (expand-file-name (concat "vtermrs-module" (vtermrs--module-extension))
                                 vtermrs-install-dir)))
    (message "vtermrs: Downloading module from %s..." url)
    (condition-case err
        (progn
          (vtermrs--download-file url dest)
          (message "vtermrs: Module downloaded to %s" dest))
      (error
       (message "vtermrs: Download failed: %s" (error-message-string err))
       (when (yes-or-no-p "Download failed. Try compiling from source? ")
         (vtermrs--compile-module))))))

;;;###autoload
(defun vtermrs-download-module-and-server (&optional remote-dir)
  "Download both the prebuilt vtermrs dynamic module and the server binary.
Downloads the dynamic module to `vtermrs-install-dir' via
`vtermrs-download-module', then installs the standalone `vtermrs'
session server binary via `vtermrs-install-server'.
When called from a TRAMP buffer or with REMOTE-DIR, installs the
server binary on the remote host."
  (interactive
   (list (when (vtermrs--tramp-remote-p)
           (read-directory-name "Install server directory on remote: "
                                (concat (file-remote-p default-directory)
                                        "~/.local/bin")))))
  (vtermrs-download-module)
  (vtermrs-install-server remote-dir))

;;;###autoload
(defun vtermrs-compile-module ()
  "Compile vtermrs module from source."
  (interactive)
  (vtermrs--compile-module))

(defun vtermrs--load-module ()
  "Load the vtermrs dynamic module.
If module is not found, prompt user to download or compile it."
  (unless vtermrs--module-loaded
    (let ((module-path (vtermrs--find-module)))
      (unless module-path
        (vtermrs--prompt-install-module)
        (setq module-path (vtermrs--find-module)))
      (cond
       (module-path
        (message "vtermrs: Loading module from %s" module-path)
        (module-load module-path)
        (setq vtermrs--module-loaded t))
       ((get-process "vtermrs-compile")
        (user-error "vtermrs: Compiling module in *vtermrs-compile*; please retry once compilation finishes"))
       (t
        (error "vtermrs: Cannot find dynamic module after installation attempt"))))))

;; Load module silently at load time only if already present on disk, so autoloaded
;; install commands (e.g. `vtermrs-download-module-and-server') can run cleanly first.
(when (vtermrs--find-module)
  (vtermrs--load-module))

;;; ============================================================
;;; Server Binary Installation
;;; ============================================================

(defun vtermrs--server-binary-name (&optional remote)
  "Return the server binary name for current OS, or remote OS when REMOTE is non-nil."
  (if remote
      (let ((remote-os (car (vtermrs--remote-system-info))))
        (if (string= remote-os "windows")
            "vtermrs.exe"
          "vtermrs"))
    (if (eq system-type 'windows-nt)
        "vtermrs.exe"
      "vtermrs")))

(defun vtermrs--find-server-binary (&optional remote)
  "Find vtermrs server binary.
If REMOTE is non-nil, search on the remote host via TRAMP."
  (let ((binary-name (vtermrs--server-binary-name remote)))
    (if remote
        ;; Search on remote host using remote `~` (never expand `~` locally!)
        (let* ((tramp-prefix (file-remote-p default-directory))
               (remote-candidates
                (list (concat tramp-prefix "~/.local/bin/" binary-name)
                      (concat tramp-prefix "~/.config/bin/" binary-name)
                      (concat tramp-prefix "~/bin/" binary-name)
                      (concat tramp-prefix "/usr/local/bin/" binary-name))))
          (cl-find-if #'file-exists-p remote-candidates))
      ;; Search locally, also check PATH
      (let ((search-paths (list
                           (expand-file-name binary-name vtermrs-server-install-dir)
                           (expand-file-name (concat ".local/bin/" binary-name) "~")
                           (expand-file-name (concat ".config/bin/" binary-name) "~")
                           (expand-file-name (concat "bin/" binary-name) "~"))))
        (or (and (not (equal vtermrs-session-server-path "vtermrs"))
                 (executable-find vtermrs-session-server-path))
            (cl-find-if #'file-exists-p search-paths)
            (executable-find "vtermrs"))))))

(defun vtermrs--remote-system-info ()
  "Get system info from remote host via TRAMP using `process-file' directly
in the remote `default-directory' (avoiding double-SSH) (R19-H05).
Returns (OS . ARCH) or nil if detection fails."
  (when (vtermrs--tramp-remote-p)
    (let* ((uname-s (with-temp-buffer
                      (when (zerop (process-file "uname" nil t nil "-s"))
                        (string-trim (buffer-string)))))
           (uname-m (with-temp-buffer
                      (when (zerop (process-file "uname" nil t nil "-m"))
                        (string-trim (buffer-string)))))
           (os (pcase uname-s
                 ("Darwin" "macos")
                 ("Linux" "linux")
                 (_ nil)))
           (arch (pcase uname-m
                   ((or "x86_64" "amd64") "x86_64")
                   ((or "aarch64" "arm64") "aarch64")
                   ((or "armv7l" "armv7" "armhf" "arm") "armv7")
                   (_ nil))))
      (when (and os arch)
        (cons os arch)))))

(defun vtermrs--server-download-url (&optional remote)
  "Return download URL for vtermrs server binary.
If REMOTE is non-nil, detect remote system info."
  (let* ((info (if remote
                   (vtermrs--remote-system-info)
                 (vtermrs--system-info)))
         (os (car info))
         (arch (cdr info))
         (ext (if (string= os "windows") ".exe" "")))
    (unless (and os arch)
      (error "Cannot detect system type%s" (if remote " on remote host" "")))
    (format "%s/vtermrs-%s-%s%s"
            (vtermrs--release-download-base-url)
            os
            arch
            ext)))

;;;###autoload
(defun vtermrs-install-server (&optional remote-dir)
  "Download and install vtermrs server binary.
If called from a TRAMP buffer or with REMOTE-DIR, install on remote host.
Otherwise, install locally."
  (interactive
   (list (when (vtermrs--tramp-remote-p)
           (read-directory-name "Install directory on remote: "
                                (concat (file-remote-p default-directory)
                                        "~/.local/bin")))))
  (let* ((remote (if remote-dir
                     (file-remote-p remote-dir)
                   (vtermrs--tramp-remote-p)))
         (install-dir (cond
                       (remote-dir remote-dir)
                       (remote (concat (file-remote-p default-directory) "~/.local/bin"))
                       (t vtermrs-server-install-dir)))
         (default-directory (if (and remote-dir (file-remote-p remote-dir))
                                (file-remote-p remote-dir)
                              default-directory))
         (binary-name (vtermrs--server-binary-name remote))
         (dest (expand-file-name binary-name install-dir))
         (url (vtermrs--server-download-url remote)))
    (message "vtermrs: Downloading server from %s..." url)
    (condition-case err
        (if remote
            ;; Remote installation via curl/wget
            (vtermrs--install-server-remote url dest)
          ;; Local installation
          (vtermrs--download-file url dest)
          (set-file-modes dest #o755)
          (message "vtermrs: Server installed to %s" dest))
      (error
       (message "vtermrs: Server installation failed: %s" (error-message-string err))))))

(defun vtermrs--install-server-remote (url dest)
  "Install the server binary at URL as DEST on its host.
The host downloads it with curl or wget to a temporary file, which replaces
DEST only if it has the checksum of the release."
  (let* ((default-directory (or (file-remote-p dest) default-directory))
         (local-path (file-local-name dest))
         (tmp-path (format "%s.tmp.%d" local-path (emacs-pid)))
         (checksum (vtermrs--release-checksum url)))
    (make-directory (file-name-directory dest) t)
    (unwind-protect
        (unless (cl-some
                 (lambda (download)
                   ;; The paths are arguments, so that each is there only once:
                   ;; TRAMP hangs on macOS hosts if a command has 1024 bytes.
                   (pcase (process-file
                           "sh" nil nil nil "-c"
                           (concat "for s in sha256sum 'shasum -a 256' 'openssl dgst -sha256 -r' '';"
                                   " do $s </dev/null >/dev/null 2>&1 && break; done;"
                                   " [ -n \"$s\" ] || exit 125; "
                                   download " \"$1\" \"$2\" && $s <\"$1\" | grep -q \"^$4\""
                                   " && chmod +x \"$1\" && mv -f \"$1\" \"$3\"")
                           "sh" tmp-path url local-path checksum)
                     (0 t)
                     ;; A status that curl and wget do not have.
                     (125 (error "The host has none of sha256sum, shasum and openssl to check the server"))))
                 '("curl -fsSL -o" "wget -q -O"))
          (error "Failed to download the server, or it is incomplete or damaged"))
      (process-file "rm" nil nil nil "-f" tmp-path))
    (message "vtermrs: Server installed to %s" dest)))

;;;###autoload
(defun vtermrs-start-server ()
  "Start vtermrs server locally.
Downloads and installs the server if not found."
  (interactive)
  (let* ((default-directory (if (file-remote-p default-directory)
                                (expand-file-name "~/")
                              default-directory))
         (binary (vtermrs--find-server-binary)))
    (unless binary
      (if (yes-or-no-p "vtermrs server not found. Download and install? ")
          (progn
            (vtermrs-install-server)
            (setq binary (vtermrs--find-server-binary)))
        (error "vtermrs server not available")))
    (when binary
      (let ((proc (start-process "vtermrs-server" nil binary "-d")))
        (set-process-query-on-exit-flag proc nil)
        (sleep-for 0.5)
        (if (vtermrs--session-server-running-p)
            (message "vtermrs: Server started")
          (message "vtermrs: Server may have failed to start"))))))

;;;###autoload
(defun vtermrs-start-remote-server ()
  "Start vtermrs server on remote host.
Downloads and installs the server if not found."
  (interactive)
  (unless (vtermrs--tramp-remote-p)
    (user-error "Not in a TRAMP remote directory"))
  (unless (vtermrs--tramp-ssh-args)
    (user-error "The server needs a directory that TRAMP reaches with ssh"))
  (let* ((binary (vtermrs--find-server-binary t))
         (host (vtermrs--tramp-get-host))
         (user (vtermrs--tramp-get-user))
         (ssh-target (if user (format "%s@%s" user host) host)))
    (unless binary
      (if (yes-or-no-p (format "vtermrs server not found on %s. Download and install? " host))
          (progn
            (vtermrs-install-server)
            (setq binary (vtermrs--find-server-binary t)))
        (error "vtermrs server not available on %s" host)))
    (when binary
      ;; Start server directly on remote host via TRAMP process-file (no double-SSH) (R19-H05)
      (let* ((local-bin (if (file-remote-p binary) (file-local-name binary) binary))
             (quoted-bin (if (string-prefix-p "~/" local-bin)
                             (format "\"$HOME\"/%s"
                                     (shell-quote-argument (substring local-bin 2)))
                           (shell-quote-argument local-bin)))
             (remote-cmd (format "nohup %s -d </dev/null >/dev/null 2>&1 &"
                                 quoted-bin)))
        (process-file "sh" nil nil nil "-c" remote-cmd)
        (sleep-for 1)
        (if (vtermrs--tramp-check-remote-server)
            (message "vtermrs: Server started on %s" host)
          (message "vtermrs: Server may have failed to start on %s" host))))))

;;; ============================================================
;;; Module Function Declarations
;;; ============================================================

(declare-function vtermrs--new "vtermrs-module")
(declare-function vtermrs--write-input "vtermrs-module")
(declare-function vtermrs--send-string "vtermrs-module")
(declare-function vtermrs--update "vtermrs-module")
(declare-function vtermrs--redraw "vtermrs-module")
(declare-function vtermrs--redraw-diff "vtermrs-module")
(declare-function vtermrs--redraw-char-diff "vtermrs-module")
(declare-function vtermrs--reset-point "vtermrs-module")
(declare-function tramp-compute-multi-hops "tramp-sh")
(declare-function vtermrs--redraw-force "vtermrs-module")
(declare-function vtermrs--set-size "vtermrs-module")
(declare-function vtermrs--set-channel "vtermrs-module")
(declare-function vtermrs--server-read-message "vtermrs-module")
(declare-function vtermrs--server-input-message "vtermrs-module")
(declare-function vtermrs--get-prerendered-frame "vtermrs-module")
(declare-function vtermrs--get-scrollback-slice "vtermrs-module")
(declare-function vtermrs--get-scrollback-len "vtermrs-module")
(declare-function vtermrs--visible-links "vtermrs-module")
(declare-function vtermrs--image-ops "vtermrs-module")
(declare-function vtermrs--wrapped-lines "vtermrs-module")
(declare-function vtermrs--line-origin "vtermrs-module")
(declare-function vtermrs--prompts "vtermrs-module")
(declare-function vtermrs--poll-events "vtermrs-module")
(declare-function vtermrs--encode-mouse-event "vtermrs-module")
(declare-function vtermrs--encode-mouse-event-px "vtermrs-module")
(declare-function vtermrs--get-mouse-mode "vtermrs-module")
(declare-function vtermrs--set-mouse-mode "vtermrs-module")
(declare-function vtermrs--encode-clipboard-response "vtermrs-module")
(declare-function vtermrs--available-backends "vtermrs-module")
(declare-function vtermrs--current-os "vtermrs-module")
(declare-function vtermrs--default-backend "vtermrs-module")
(declare-function vtermrs--set-ansi-palette "vtermrs-module")

;;; ============================================================
;;; Customization
;;; ============================================================

(defgroup vtermrs nil
  "Rust-based terminal emulator."
  :group 'terminals)

(defun vtermrs--default-shell ()
  "Return the default shell executable for the current operating system."
  (or (getenv "SHELL")
      (if (eq system-type 'windows-nt)
          (or (getenv "COMSPEC") "cmd.exe")
        "/bin/sh")))

(defcustom vtermrs-shell (vtermrs--default-shell)
  "Shell to use for vtermrs."
  :type 'string
  :group 'vtermrs)

(defcustom vtermrs-term-environment-variable "xterm-256color"
  "Value of the TERM environment variable passed to shell processes."
  :type 'string
  :group 'vtermrs)

(defcustom vtermrs-max-scrollback 1000
  "Maximum number of scrollback lines.
In copy mode so many lines of new output wait in memory, but at least 16384 and
at most 131072.  Some 100000 lines can take several hundred megabytes."
  :type 'integer
  :group 'vtermrs)

(defcustom vtermrs-scroll-to-bottom-on-input t
  "When non-nil, scroll back to the live cursor on keyboard input.
Ensures pressing Return or typing after scrolling up in scrollback
returns the viewport to the active prompt."
  :type 'boolean
  :group 'vtermrs)

(defcustom vtermrs-enable-virtual-scrollback nil
  "When non-nil, enable experimental Elisp-side virtual scrollback windowing.
Disabled by default because the Rust renderer already bounds scrollback
to `vtermrs-max-scrollback' in lockstep with its line counter."
  :type 'boolean
  :group 'vtermrs)

(defcustom vtermrs-enable-bell t
  "When non-nil, ring the Emacs bell (coalesced per batch) on terminal BEL."
  :type 'boolean
  :group 'vtermrs)

(defcustom vtermrs-kill-buffer-on-exit nil
  "When non-nil, kill the buffer when its shell exits."
  :type 'boolean
  :group 'vtermrs)

(defcustom vtermrs-environment nil
  "Environment variables for the shell, as a list of \"NAME=VALUE\" strings.
The first one counts if a name is there twice."
  :type '(repeat string)
  :group 'vtermrs)

(defcustom vtermrs-eval-cmds
  '(("find-file" find-file)
    ("message" message)
    ("vterm-clear-scrollback" vtermrs-clear-scrollback))
  "Allowlist of Emacs commands callable from the shell via OSC 51;E.
Each entry has the form (NAME FUNCTION), matching `vterm-eval-cmds'."
  :type '(alist :key-type string :value-type (list function))
  :group 'vtermrs)

(defvar vtermrs-progress-hook nil
  "Hook run with (STATE PERCENT) when OSC 9;4 progress updates.")

(defvar vtermrs-termprop-hook nil
  "Hook run with (NAME VALUE) when a terminal property changes.")

(defvar vtermrs-font-size-hook nil
  "Hook run with (SIZE) when OSC 7770 font size changes.")

(defvar vtermrs-windows-terminal-action-hook nil
  "Hook run with (ACTION ARGS) when OSC 9001 Windows Terminal action arrives.")

(defcustom vtermrs-frame-rate 144
  "Maximum frame rate for terminal rendering.
Higher values give smoother updates but use more CPU.
Set to 0 to disable frame coalescing."
  :type 'integer
  :group 'vtermrs)

(defcustom vtermrs-use-async-channel t
  "Use async channel for event notification on Emacs 28+.
When non-nil and running on Emacs 28+, use `open_channel' for
instant event notification instead of timer polling.
This reduces CPU usage and improves responsiveness."
  :type 'boolean
  :group 'vtermrs)

(defcustom vtermrs-render-method 'normal
  "Rendering method to use.
- `normal': Fast text-property redraw (recommended, zero overlays)
- `row-diff': Row-level diff
- `char-diff': Character-level diff"
  :type '(choice (const :tag "Normal (full redraw)" normal)
                 (const :tag "Row diff" row-diff)
                 (const :tag "Character diff" char-diff))
  :group 'vtermrs)

(defcustom vtermrs-tramp-shells
  '(("ssh" login-shell) ("scp" login-shell) ("docker" "/bin/sh") ("podman" "/bin/sh"))
  "The shells for other hosts, where `vtermrs-shell' may not exist.
Each element is (METHOD SHELL FALLBACK), with a method of TRAMP or t for all
others.  SHELL is a command, or `login-shell' for the one of the user there;
FALLBACK, a command, is optional and used if that is not found.
Without an element, this is `vtermrs-shell' if the host has it, or /bin/sh."
  :type '(repeat (list (choice string (const t))
                       (choice (const login-shell) string)
                       (choice (const nil) string)))
  :group 'vtermrs)

(defcustom vtermrs-buffer-name-format "*vtermrs*<%d>"
  "Format for vtermrs buffer names."
  :type 'string
  :group 'vtermrs)

(defcustom vtermrs-backend nil
  "Backend to use for terminal emulation.
When nil, automatically selects the best available backend for the OS:
- Unix (Linux/macOS): libvtermrs (if available), otherwise wezterm
- Windows: wezterm (if available), otherwise alacritty

Available backends depend on compile-time features:
- libvtermrs: Pure Rust port of libvterm (Unix/Windows)
- wezterm: Pure Rust, good performance (Unix/Windows)
- ghostty: Zig-based, fastest (Unix only)
- alacritty: Pure Rust, good compatibility (Unix/Windows)
- libvterm: Original C library (Unix only)

New sessions of the session server use it too, if the server has it.  When nil,
they use the server's own choice, which is wezterm unless it was started with
another one."
  :type '(choice (const :tag "Auto-detect (recommended)" nil)
                 (const :tag "libvtermrs (Rust)" libvtermrs)
                 (const :tag "wezterm (Rust)" wezterm)
                 (const :tag "ghostty (Zig, Unix only)" ghostty)
                 (const :tag "alacritty (Rust)" alacritty)
                 (const :tag "libvterm (C, Unix only)" libvterm))
  :group 'vtermrs)

(defun vtermrs-available-backends ()
  "Return list of available backends compiled into the module."
  (vtermrs--available-backends))

(defun vtermrs-current-os ()
  "Return the current operating system as a symbol.
Possible values: linux, macos, windows, unix, unknown."
  (vtermrs--current-os))

(defun vtermrs-default-backend ()
  "Return the default backend for the current OS."
  (vtermrs--default-backend))

(defun vtermrs--effective-backend ()
  "Return the effective backend to use.
If `vtermrs-backend' is nil, returns the default backend for the OS.
Otherwise validates that the requested backend is available."
  (let ((requested (if (or (null vtermrs-backend) (eq vtermrs-backend 'auto))
                       (vtermrs-default-backend)
                     vtermrs-backend))
        (available (vtermrs-available-backends)))
    (if (memq requested available)
        requested
      (let ((fallback (car available)))
        (message "vtermrs: Backend '%s' not available, using '%s'" requested fallback)
        fallback))))

(defcustom vtermrs-enable-session-management t
  "Enable session management via vtermrs server.
When non-nil, terminals are managed by a separate server process
that survives Emacs crashes. Requires vtermrs server to be running."
  :type 'boolean
  :group 'vtermrs)

(defcustom vtermrs-session-on-shell-exit 'keep-for-review
  "What to do when shell exits in session mode.
- `destroy': Immediate cleanup
- `keep-for-review': Keep session for N seconds (see `vtermrs-session-review-timeout')
- `keep-until-detach': Keep until client detaches"
  :type '(choice (const :tag "Destroy immediately" destroy)
                 (const :tag "Keep for review" keep-for-review)
                 (const :tag "Keep until detach" keep-until-detach))
  :group 'vtermrs)

(defcustom vtermrs-session-review-timeout 30
  "Seconds to keep dead session for review when `vtermrs-session-on-shell-exit' is `keep-for-review'."
  :type 'integer
  :group 'vtermrs)

(defcustom vtermrs-buffer-name-function #'vtermrs--default-buffer-name
  "Function to generate buffer names for vtermrs terminals.
The function receives a plist with :shell, :cwd, and :title keys
and should return a string for the buffer name."
  :type 'function
  :group 'vtermrs)

(defcustom vtermrs-confirm-kill-processes t
  "Ask before killing running processes, with their buffer or on Emacs exit.
When non-nil, prompt user if processes are running.
When nil with session management enabled, sessions are preserved.
When nil without session management, processes are killed silently."
  :type 'boolean
  :group 'vtermrs)

(defcustom vtermrs-auto-reattach 'last
  "Auto-reattach behavior when vtermrs server is running.
- `last': Reattach to most recently used session that no terminal here shows
- `ask': Prompt user to select session
- nil: Always create new session"
  :type '(choice (const :tag "Reattach to last session" last)
                 (const :tag "Ask user" ask)
                 (const :tag "Always create new" nil))
  :group 'vtermrs)

(defcustom vtermrs-session-backend 'auto
  "Auto-reattach behavior when vtermrs server is running.

Possible values:
- `auto': Automatically detect (vtermrs server > tmux > zellij > none)
- `server': Use vtermrs server
- `tmux': Use tmux
- `zellij': Use Zellij
- `none': Disable session management"
  :type '(choice (const :tag "Auto-detect" auto)
                 (const :tag "vtermrs server" server)
                 (const :tag "tmux" tmux)
                 (const :tag "Zellij" zellij)
                 (const :tag "None" none))
  :group 'vtermrs)

(defcustom vtermrs-tmux-session-prefix "emacs"
  "Prefix for tmux session names created by vtermrs."
  :type 'string
  :group 'vtermrs)

(defcustom vtermrs-zellij-session-prefix "emacs"
  "Prefix for Zellij session names created by vtermrs."
  :type 'string
  :group 'vtermrs)

(defcustom vtermrs-session-server-path "vtermrs"
  "Local vtermrs server executable, as a path or a command name.
The default searches the installation directories first, then variable `exec-path'."
  :type 'string
  :group 'vtermrs)

(defcustom vtermrs-tramp-enable t
  "Enable TRAMP integration for remote vtermrs servers.
When non-nil and `default-directory' is a TRAMP path, vtermrs will
attempt to connect to a vtermrs server on the remote host via SSH tunnel."
  :type 'boolean
  :group 'vtermrs)

(defcustom vtermrs-tramp-fallback-to-direct t
  "Fall back to Direct mode if remote vtermrs server is unavailable.
When non-nil, if the remote vtermrs server cannot be reached,
vtermrs will start a Direct mode terminal on the remote host instead."
  :type 'boolean
  :group 'vtermrs)

(defcustom vtermrs-tramp-tunnel-port-range '(10000 . 20000)
  "Port range for SSH tunnel local ports.
A cons cell (MIN . MAX) specifying the range of ports to try."
  :type '(cons integer integer)
  :group 'vtermrs)

(defvar vtermrs-exit-functions nil
  "Hook run when vtermrs process exits.")

(defvar-local vtermrs--tramp-tunnel-process nil
  "SSH tunnel process for remote vtermrs server connection.")

(defvar-local vtermrs--tramp-tunnel-port nil
  "Local end of the SSH tunnel to the remote vtermrs server.
The name of a Unix socket, or a port on Windows.")

;;; ============================================================
;;; Faces
;;; ============================================================

;; The module asks for these two when it makes a terminal.  They have no effect
;; on what is shown: the colors come from the theme.

(defface vtermrs-color-black
  '((t :foreground "#3F3F3F" :background "#2B2B2B"))
  "The background that the module takes for new terminals."
  :group 'vtermrs)

(defface vtermrs-color-white
  '((t :foreground "#F0F0F0" :background "#F0F0F0"))
  "The foreground that the module takes for new terminals."
  :group 'vtermrs)

;;; ============================================================
;;; Internal Variables
;;; ============================================================

(defvar vtermrs--process-filter #'vtermrs--filter
  "The process filter of new terminals in direct mode.")

(defvar-local vtermrs--term nil
  "The vtermrs terminal object.")

(defvar-local vtermrs--process nil
  "The shell process.")

(defvar-local vtermrs--pipe-process nil
  "Pipe process for async notifications from Rust module.")

(defvar-local vtermrs--use-channel nil
  "Non-nil if using async channel instead of timer polling.")

(defvar-local vtermrs--last-output-time 0
  "When output of the process came last.")

(defvar-local vtermrs--render-timer nil
  "Timer for coalesced rendering.")

(defvar-local vtermrs--render-pending nil
  "Non-nil when a render is pending.")

(defvar-local vtermrs--last-render-time 0
  "Time of last render.")

(defvar-local vtermrs--server-history-readers nil
  "Windows that showed the scrollback before it was hidden.
Each is (WINDOW START-LINE POINT-LINE), as the server numbers lines, plus one.")

(defvar-local vtermrs--scroll-to-bottom-pending nil
  "Non-nil when the next render must snap the selected window to the cursor.")

(defvar-local vtermrs--last-cursor-point nil
  "Buffer position of the live terminal cursor from the previous render.")

(defvar-local vtermrs--server-cursor-point nil
  "Buffer position of the cursor in the last frame of the server.
`vtermrs--last-cursor-point' only changes in windows that follow the cursor.")

(defvar-local vtermrs--last-size nil
  "Last `(height . width)' applied to this terminal buffer.")

(defvar-local vtermrs--cursor-shape 'box
  "Current cursor shape: box, bar, or hbar.")

(defvar-local vtermrs--cursor-visible t
  "Non-nil when the terminal cursor is visible (DECTCEM ?25h/?25l).")

(defvar-local vtermrs--command-start-marker nil
  "Marker for the start of the current command.")

(defvar-local vtermrs--mouse-mode nil
  "Current mouse mode flags as a list of symbols.")

(defvar-local vtermrs--kitty-images (make-hash-table :test 'equal)
  "Buffer-local hash table of Kitty images by ID (copy-on-write per buffer).
Each value is a tagged cons cell: `(data . BYTES)' or `(file . PATH)'.")

(defvar-local vtermrs--progress nil
  "Current OSC 9;4 progress state as `(STATE . PERCENT)', or nil when hidden.")

(defvar-local vtermrs--color-stack nil
  "Stack of saved palette snapshots for XTPUSHCOLORS / XTPOPCOLORS.")

(defvar-local vtermrs--term-props nil
  "Alist of terminal properties set via OSC termprop.")

(defvar-local vtermrs--pointer-shape nil
  "Current OSC 22 pointer shape name.")

(defvar-local vtermrs--pointer-shape-stack nil
  "Stack of saved OSC 22 pointer shapes.")

(defvar-local vtermrs--locale nil
  "Current OSC 701 locale string.")

(defvar-local vtermrs--font-size nil
  "Current OSC 7770 font size setting.")

(defvar-local vtermrs--emoji-style nil
  "Current OSC 7750 emoji presentation style.")

(defvar vtermrs--buffer-counter 0
  "Counter for unique buffer names.")

;;; ============================================================
;;; Session Management State
;;; ============================================================

(defvar-local vtermrs--session-id nil
  "Session ID when connected to vtermrs server.
Format: \"vtermrs-<uuid>\".")

(defvar vtermrs--session-list nil
  "Cached list of available sessions from vtermrs server.")

(defvar-local vtermrs--server-process nil
  "Network process connected to vtermrs server for Server mode.")

(defvar-local vtermrs--server-mode nil
  "Non-nil when buffer is in Server mode (PTY owned by server).")

(defvar-local vtermrs--last-activity-time nil
  "Time of last process activity (for detecting running commands).")

;;; ============================================================
;;; Virtual Scrollback State
;;; ============================================================

;; Virtual scrollback window state
(defvar-local vtermrs--sb-window-start 0)
(defvar-local vtermrs--sb-window-limit 0)
(defvar-local vtermrs--sb-max-buffer-lines 3000)
(defvar-local vtermrs--sb-chunk-size 400)
(defvar-local vtermrs--sb-scroll-guard 80)
(defvar-local vtermrs--sb-pending-op nil) ; (:action load/trim :arg N)
(defvar-local vtermrs--sb-debounce-timer nil)

;;; ============================================================
;;; Color Support
;;; ============================================================

(defconst vtermrs--color-palette
  ["#2B2B2B" "#E00000" "#00E000" "#E0E000"
   "#0000E0" "#E000E0" "#00E0E0" "#F0F0F0"
   "#5F5F5F" "#FF5F5F" "#5FFF5F" "#FFFF5F"
   "#5F5FFF" "#FF5FFF" "#5FFFFF" "#FFFFFF"]
  "16-color palette for vtermrs.")

(defvar vtermrs--theme-palette nil
  "Active Emacs theme's 16-color ANSI palette vector, synced by `vtermrs--sync-theme-palette'.")

(defvar vtermrs--custom-palette)
(defvar vtermrs--saved-cursor-color)
(defcustom vtermrs-identify-as nil
  "Name of the terminal that new terminals pass for, or nil for their own.
Some programs show images only in terminals that they know by name, although
others can show them too.  Claude Code shows its thumbnails in Kitty and Ghostty
only.  Programs may also use other features of the terminal that is named here,
some of which vtermrs lacks."
  :type '(choice (const :tag "None" nil) (const ghostty) (const kitty))
  :group 'vtermrs)

(defvar vtermrs-enable-inline-images)

(defun vtermrs--get-color (index &optional args)
  "Get color string for INDEX (0..255).
Consults buffer-local OSC 4 overrides (`vtermrs--custom-palette') first,
then the active theme palette (`vtermrs--theme-palette') for indices 0..15,
falling back to `vtermrs--color-palette' and the xterm 256-color cube/grayscale.
ARGS is ignored (for compatibility)."
  (ignore args)
  (or (and (vectorp vtermrs--custom-palette)
           (integerp index) (>= index 0) (< index (length vtermrs--custom-palette))
           (aref vtermrs--custom-palette index))
      (cond
       ((< index 16)
        (or (and (vectorp vtermrs--theme-palette)
                 (= (length vtermrs--theme-palette) 16)
                 (aref vtermrs--theme-palette index))
            (aref vtermrs--color-palette index)))
       ((< index 232)
        ;; 216 color cube (6x6x6)
        (let* ((idx (- index 16))
               (r (/ idx 36))
               (g (/ (mod idx 36) 6))
               (b (mod idx 6)))
          (format "#%02X%02X%02X"
                  (if (= r 0) 0 (+ 55 (* r 40)))
                  (if (= g 0) 0 (+ 55 (* g 40)))
                  (if (= b 0) 0 (+ 55 (* b 40))))))
       (t
        ;; 24 grayscale
        (let ((gray (+ 8 (* (- index 232) 10))))
          (format "#%02X%02X%02X" gray gray gray))))))

;;; ============================================================
;;; Functions called by Rust module
;;; ============================================================

(defun vtermrs--flush-output (output)
  "Send OUTPUT to the shell process."
  (when (and vtermrs--process (process-live-p vtermrs--process))
    (vtermrs--send-to-process vtermrs--process output)))

(defun vtermrs--invalidate ()
  "Schedule a redraw of the terminal."
  (vtermrs--schedule-render))

;;; ============================================================
;;; Async Channel (Emacs 28+)
;;; ============================================================

(defun vtermrs--async-channel-available-p ()
  "Return non-nil if async channel is available (Emacs 28+)."
  (and vtermrs-use-async-channel
       (>= emacs-major-version 28)))

(defun vtermrs--pipe-filter (proc output)
  "Process filter for pipe process notifications.
OUTPUT is ignored; we just use this as a signal to render."
  (ignore output)
  (let ((buf (process-buffer proc)))
    (when (buffer-live-p buf)
      (with-current-buffer buf
        (when vtermrs--term
          (vtermrs--schedule-render))))))

(defun vtermrs--setup-async-channel ()
  "Set up async channel for event notification.
Returns non-nil if successful."
  (when (vtermrs--async-channel-available-p)
    (let ((pipe nil))
      (condition-case err
          (progn
            (setq pipe (make-pipe-process
                        :name "vtermrs-pipe"
                        :buffer (current-buffer)
                        :filter #'vtermrs--pipe-filter
                        :noquery t))
            (vtermrs--set-channel vtermrs--term pipe)
            (setq vtermrs--pipe-process pipe
                  vtermrs--use-channel t)
            t)
        (error
         (when (and pipe (process-live-p pipe))
           (ignore-errors (delete-process pipe)))
         (message "vtermrs: async channel setup failed: %s" (error-message-string err))
         nil)))))

;;; ============================================================
;;; Frame Coalescing
;;; ============================================================

(defun vtermrs--frame-interval ()
  "Return frame interval in seconds, or nil if disabled."
  (when (> vtermrs-frame-rate 0)
    (/ 1.0 vtermrs-frame-rate)))

(defun vtermrs--schedule-virtual-scroll ()
  "Debounce virtual scrollback operations."
  (when vtermrs--sb-debounce-timer
    (cancel-timer vtermrs--sb-debounce-timer)
    (setq vtermrs--sb-debounce-timer nil))
  (when vtermrs--sb-pending-op
    (let ((buf (current-buffer)))
      (setq vtermrs--sb-debounce-timer
            (run-at-time 0.02 nil
                         (lambda ()
                           (when (buffer-live-p buf)
                             (with-current-buffer buf
                               (vtermrs--run-virtual-scroll-op)))))))))

(defun vtermrs--run-virtual-scroll-op ()
  "Execute pending virtual scrollback op (load/trim)."
  (let ((op vtermrs--sb-pending-op))
    (setq vtermrs--sb-pending-op nil)
    (when (and vtermrs-enable-virtual-scrollback
               vtermrs--term
               (not (and (fboundp 'vtermrs--is-alt-screen)
                         (ignore-errors (vtermrs--is-alt-screen vtermrs--term)))))
      (pcase op
        (`(:action load :arg ,n) (vtermrs--load-scrollback-chunk n))
        (`(:action trim :arg ,n)
         (let ((excess (- (count-lines (point-min) (point-max))
                          vtermrs--sb-max-buffer-lines)))
           (when (> excess 0)
             (vtermrs--trim-old-lines (min n excess)))))
        (_ nil)))))

(defun vtermrs--sb-total-lines ()
  (count-lines (point-min) (point-max)))

(defun vtermrs--sb-window-range ()
  (let ((win (get-buffer-window (current-buffer))))
    (when win
      (cons (line-number-at-pos (window-start win))
            (line-number-at-pos (window-end win nil))))))

(defun vtermrs--load-scrollback-chunk (n)
  "Load previous N lines from Rust scrollback into buffer start."
  (when vtermrs--term
    (let* ((sb-len (vtermrs--get-scrollback-len vtermrs--term))
           (_ (when (> vtermrs--sb-window-start sb-len)
                (setq vtermrs--sb-window-start sb-len)))
           (want (min n vtermrs--sb-window-start)))
      (when (> want 0)
        (let* ((start (max 0 (- vtermrs--sb-window-start want)))
               (vec (vtermrs--get-scrollback-slice vtermrs--term start want))
               (lines (append vec nil)))
          (when lines
            (let* ((old-max (point-max))
                   (win (get-buffer-window (current-buffer)))
                   (old-start (and win (window-start win)))
                   (old-point (and win (window-point win))))
              (save-excursion
                (let ((inhibit-read-only t)
                      (inhibit-modification-hooks t))
                  (goto-char (point-min))
                  (dolist (entry lines)
                    (let* ((text (aref entry 0))
                           (spans (aref entry 1))
                           (start-pos (point)))
                      (insert text)
                      (insert "\n")
                      (dotimes (i (length spans))
                        (let* ((span (aref spans i))
                               (s (aref span 0))
                               (e (aref span 1))
                               (face (aref span 2))
                               (p-start (+ start-pos s))
                               (p-end (min (point) (+ start-pos e))))
                          (when (and face (> p-end p-start))
                            (put-text-property p-start p-end 'face face))))))))
              (when (integerp vtermrs--last-cursor-point)
                (setq vtermrs--last-cursor-point
                      (+ vtermrs--last-cursor-point (- (point-max) old-max))))
              ;; Keep the same text in view.  A window that starts at the very
              ;; top would otherwise show the new lines and trigger the next load.
              (when (and win (not vtermrs--scroll-to-bottom-pending))
                (let ((added (- (point-max) old-max)))
                  (set-window-start win (+ old-start added) t)
                  (set-window-point win (+ old-point added)))))
            (setq vtermrs--sb-window-start start)
            (setq vtermrs--sb-window-limit (min sb-len (+ vtermrs--sb-window-limit (length lines))))
            (when (and vtermrs-enable-virtual-scrollback
                       vtermrs--term
                       (> vtermrs--sb-window-limit 0)
                       (fboundp 'vtermrs--sync-scrollback-window))
              (vtermrs--sync-scrollback-window
               vtermrs--term
               vtermrs--sb-window-limit
               vtermrs--sb-window-start
               vtermrs--sb-window-limit))))))))



(defun vtermrs--trim-old-lines (n)
  "Trim N lines from buffer start to enforce max buffer size."
  (when (> n 0)
    (save-excursion
      (let ((inhibit-read-only t)
            (inhibit-modification-hooks t))
        (goto-char (point-min))
        (forward-line n)
        (let* ((del-start (point-min))
               (del-end (point))
               (deleted (count-lines del-start del-end)))
          (when (> deleted 0)
            ;; Remove overlays BEFORE delete-region; calling remove-overlays after
            ;; delete-region shifts del-end into surviving lines and wipes their colors!
            (remove-overlays del-start del-end 'vtermrs t)
            (vtermrs--flush-and-remove-image-overlays del-start del-end 'vtermrs-image t)
            (delete-region del-start del-end)
            (when (integerp vtermrs--last-cursor-point)
              (setq vtermrs--last-cursor-point
                    (max (point-min) (- vtermrs--last-cursor-point (- del-end del-start)))))
            (setq vtermrs--sb-window-start (+ vtermrs--sb-window-start deleted))
            (setq vtermrs--sb-window-limit
                  (if (> vtermrs--sb-window-limit 0)
                      (max 0 (- vtermrs--sb-window-limit deleted))
                    (max 0 (- (count-lines (point-min) (point-max))
                              (or (car-safe vtermrs--last-size)
                                  (let ((w (get-buffer-window (current-buffer) t)))
                                    (if (window-live-p w)
                                        (window-body-height w)
                                      24)))))))
            (when (and vtermrs-enable-virtual-scrollback
                       vtermrs--term
                       (fboundp 'vtermrs--sync-scrollback-window))
              (vtermrs--sync-scrollback-window
               vtermrs--term
               vtermrs--sb-window-limit
               vtermrs--sb-window-start
               vtermrs--sb-window-limit))))))))

(defun vtermrs--setup-virtual-scrollback ()
  "Initialize virtual scrollback window tracking."
  (setq vtermrs--sb-window-start 0
        vtermrs--sb-window-limit 0
        vtermrs--sb-pending-op nil)
  (add-hook 'window-scroll-functions #'vtermrs--on-window-scroll nil t)
  (vtermrs--schedule-virtual-scroll))

(defun vtermrs--teardown-virtual-scrollback ()
  "Cleanup virtual scrollback hooks/timers."
  (remove-hook 'window-scroll-functions #'vtermrs--on-window-scroll t)
  (when vtermrs--sb-debounce-timer
    (cancel-timer vtermrs--sb-debounce-timer)
    (setq vtermrs--sb-debounce-timer nil))
  (setq vtermrs--sb-pending-op nil))

(defun vtermrs--on-window-scroll (_win _start)
  "Handle window scroll to trigger lazy load/trim."
  (when vtermrs-enable-virtual-scrollback
    (vtermrs--maybe-trigger-virtual-scroll)))

(defun vtermrs--window-at-bottom-p (win)
  "Return non-nil if WIN is currently following the live cursor/bottom."
  (when (window-live-p win)
    (let ((wpt (window-point win))
          (last-line-beg (save-excursion
                           (goto-char (point-max))
                           (line-beginning-position)))
          (viewport-at-bottom (or noninteractive
                                  (>= (window-end win t) (point-max)))))
      (or (and (integerp vtermrs--last-cursor-point)
               (= wpt vtermrs--last-cursor-point)
               ;; There may be more empty rows after the cursor than fit.
               (or viewport-at-bottom (pos-visible-in-window-p wpt win)))
          (>= wpt last-line-beg)
          (and (not noninteractive)
               viewport-at-bottom)))))

(defun vtermrs--scroll-to-bottom ()
  "Scroll windows displaying the current vtermrs buffer back to the live cursor.
When the selected window is already at `vtermrs--last-cursor-point' AND the
bottom of the buffer is visible in the viewport, leaves point untouched so
typing or pressing Enter never jumps smooth-cursor animations to `(point-max)'.
When scrolled up (including while cursor is hidden or `vtermrs--last-cursor-point'
is stale above the active screen), snaps to `(point-max)' and sets
`vtermrs--scroll-to-bottom-pending'."
  (unless (bound-and-true-p vtermrs-copy-mode)
    (setq vtermrs--server-history-readers
          (assq-delete-all (selected-window) vtermrs--server-history-readers))
    (when vtermrs--main-screen-readers
      (setcdr vtermrs--main-screen-readers
              (assq-delete-all (selected-window) (cdr vtermrs--main-screen-readers))))
    (let* ((sel (selected-window))
           (live-pt (and (integerp vtermrs--last-cursor-point)
                         (>= vtermrs--last-cursor-point (point-min))
                         (<= vtermrs--last-cursor-point (point-max))
                         vtermrs--last-cursor-point))
           (viewport-at-bottom
            (and (window-live-p sel)
                 (or noninteractive
                     (>= (window-end sel t) (point-max))
                     ;; Images take room, so the empty rows below may not fit.
                     (and vtermrs--cursor-visible live-pt
                          (eq (window-buffer sel) (current-buffer))
                          (pos-visible-in-window-p live-pt sel)))))
           (already-at-cursor
            (and vtermrs--cursor-visible
                 live-pt
                 viewport-at-bottom
                 (eq (window-buffer sel) (current-buffer))
                 (= (window-point sel) live-pt)))
           (already-at-bottom-hidden
            (and (not vtermrs--cursor-visible)
                 viewport-at-bottom
                 (eq (window-buffer sel) (current-buffer)))))
      (unless (or already-at-cursor already-at-bottom-hidden)
        (setq vtermrs--scroll-to-bottom-pending t)
        (let ((target (if (and vtermrs--cursor-visible live-pt viewport-at-bottom)
                          live-pt
                        (point-max))))
          (unless (= (point) target)
            (goto-char target))
          (dolist (win (get-buffer-window-list (current-buffer) nil t))
            (when (and (window-live-p win)
                       (/= (window-point win) target)
                       ;; Another window may be there to read the scrollback.
                       (or (eq win sel) (vtermrs--window-at-bottom-p win)))
              (set-window-point win target))
            (when (and (eq win sel)
                       (window-live-p win)
                       (not (pos-visible-in-window-p target win)))
              (ignore-errors
                (with-selected-window win
                  (recenter -1))))))))))

(defun vtermrs--sync-windows-to-cursor (pt &optional selected-was-at-bottom at-bottom-wins)
  "Sync windows displaying the current vtermrs buffer to cursor position PT.
Moves `selected-window' to PT when `vtermrs--scroll-to-bottom-pending' or
SELECTED-WAS-AT-BOTTOM is non-nil; preserves scrolled-up viewports otherwise.
For non-selected windows, preserves scrolled-up viewports when AT-BOTTOM-WINS
is provided (moving only windows that were following the bottom or when
`vtermrs--scroll-to-bottom-pending' is active)."
  (let ((force-bottom vtermrs--scroll-to-bottom-pending))
    (setq vtermrs--scroll-to-bottom-pending nil)
    (when (and vtermrs--cursor-visible
               (or force-bottom
                   selected-was-at-bottom
                   (null vtermrs--last-cursor-point)
                   (not (eq (window-buffer (selected-window)) (current-buffer)))))
      (setq vtermrs--last-cursor-point pt))
    (dolist (win (get-buffer-window-list (current-buffer) nil t))
      (if (eq win (selected-window))
          (when (or force-bottom selected-was-at-bottom)
            (when (and (window-live-p win) (/= (window-point win) pt))
              (set-window-point win pt))
            (when (and (or vtermrs--cursor-visible force-bottom)
                       (window-live-p win)
                       (not (pos-visible-in-window-p pt win)))
              (ignore-errors
                (with-selected-window win
                  (recenter -1)))))
        (when (and (or (not (windowp win)) (window-live-p win))
                   (or (not (windowp win))
                       (null at-bottom-wins)
                       (and (listp at-bottom-wins) (memq win at-bottom-wins))))
          (unless (and (window-live-p win) (= (window-point win) pt))
            (set-window-point win pt)))))))

(defcustom vtermrs-enable-frame-coalescing t
  "When non-nil, coalesce Direct-mode screen redraws at 144fps instead of
redrawing synchronously inside `vtermrs--filter'."
  :type 'boolean
  :group 'vtermrs)

(defconst vtermrs--max-pending-pre-events 512
  "Maximum queued pre-render events retained while redraw is paused.")

(defconst vtermrs--max-pending-deferred-events 256
  "Maximum queued post-render deferred events retained while redraw is paused.")

(defun vtermrs--poll-and-handle-pre-events (&optional queries-only)
  "Poll intercepted Rust events, queue post-render events, and run pre-events.
When QUERIES-ONLY is non-nil (called from `vtermrs--filter' before
`vtermrs--update' flushes backend DA1/CPR replies), run ONLY immediate
query/reply and color-state events (`color-query', `color-changed',
`color-stack-push', `color-stack-pop', `kitty-keyboard-query',
`color-scheme-query', `kitty-color-query',
`program-status-query', `window-size-query', `terminal-reply',
`clipboard-query') and queue all other pre-render events (such as
`move-screen-to-scrollback', `shell-integration') in
`vtermrs--pending-pre-events' so `vtermrs-copy-mode' buffers and
frame-coalesced screens are never mutated before redraw."
  (when vtermrs--term
    (condition-case err
        (let ((events (vtermrs--poll-events vtermrs--term))
              (immediate (unless queries-only
                           (prog1 vtermrs--pending-pre-events
                             (setq vtermrs--pending-pre-events nil))))
              (new-immediate nil)
              (queued-pre nil)
              (deferred nil))
          (when (listp events)
            (dolist (ev events)
              (cond
               ((and (listp ev)
                     (memq (car ev) '(inline-image kitty-image sixel-image
                                      audio-data)))
                (push ev deferred))
               ((or (not queries-only)
                    (and (listp ev)
                         (memq (car ev) '(color-query kitty-color-query color-changed
                                          color-stack-push color-stack-pop
                                          kitty-keyboard-query color-scheme-query
                                          program-status-query
                                          window-size-query terminal-reply
                                          clipboard-set clipboard-query))))
                (push ev new-immediate))
               (t
                (push ev queued-pre)))))
          (when deferred
            (setq vtermrs--pending-deferred-events
                  (nconc vtermrs--pending-deferred-events (nreverse deferred)))
            (let ((excess (- (length vtermrs--pending-deferred-events)
                             vtermrs--max-pending-deferred-events)))
              (when (> excess 0)
                (vtermrs--take-image-ops))
              (while (> excess 0)
                (let ((dropped (pop vtermrs--pending-deferred-events)))
                  (when (vtermrs--image-event-shown-p dropped)
                    (vtermrs--next-image-anchor))
                  (vtermrs--cleanup-unhandled-image-event dropped))
                (setq excess (1- excess)))))
          (when queued-pre
            (setq vtermrs--pending-pre-events
                  (nconc vtermrs--pending-pre-events (nreverse queued-pre)))
            (let ((excess (- (length vtermrs--pending-pre-events)
                             vtermrs--max-pending-pre-events)))
              (when (> excess 0)
                (setq vtermrs--pending-pre-events
                      (nthcdr excess vtermrs--pending-pre-events)))))
          (let ((to-run (nconc immediate (nreverse new-immediate))))
            (when to-run
              (vtermrs--handle-events to-run))))
      (error
       (message "vtermrs: Event handler error: %s" (error-message-string err))))))

(defun vtermrs--line-text ()
  "Return the text of the line at point, without the spaces at its end."
  (string-trim-right (buffer-substring-no-properties
                      (line-beginning-position) (line-end-position))))

(defconst vtermrs--place-context 30
  "Characters on each side by which a place in the text is found again.")

(defun vtermrs--place-text (pos step)
  "Return the characters next to POS, without blanks and line ends.
They are after it if STEP is 1, and before it if STEP is -1."
  (save-excursion
    (goto-char pos)
    (let ((chars nil) (count 0))
      (while (and (< count vtermrs--place-context)
                  (progn (if (> step 0)
                             (skip-chars-forward " \n")
                           (skip-chars-backward " \n"))
                         (not (if (> step 0) (eobp) (bobp)))))
        (push (if (> step 0) (char-after) (char-before)) chars)
        (forward-char step)
        (setq count (1+ count)))
      (if (> step 0) (nreverse chars) chars))))

(defun vtermrs--note-place (pos)
  "Return what is needed to find the text at POS in a buffer that is drawn again.
This is (LINE COLUMN BEFORE AFTER LINES SPACES END START): the line and column,
the text around it from `vtermrs--place-text', the line ends and then the
characters since that before it, and how far the ends of the buffer are."
  (save-excursion
    (goto-char pos)
    (let* ((bol (line-beginning-position))
           (text-end (save-excursion (skip-chars-backward " \n") (point)))
           (lines (count-lines text-end bol)))
      (list (1+ (count-lines (point-min) bol))
            (- pos bol)
            (vtermrs--place-text pos -1)
            (vtermrs--place-text pos 1)
            (if (< text-end bol) (max 1 lines) 0)
            (- pos (max bol text-end))
            (- (point-max) pos)
            (- pos (point-min))))))

(defun vtermrs--find-place (place moved)
  "Return the position of PLACE in a buffer that was drawn again.
MOVED is by how many rows the terminal says that text moved, or nil."
  (pcase-let ((`(,line ,column ,before ,after ,lines ,spaces ,end ,start) place))
    (save-excursion
      (or
       ;; The same row, unless the text was wrapped for another width.
       (let ((row (+ line (or moved 0))))
         (when (>= row 1)
           (goto-char (point-min))
           (when (zerop (forward-line (1- row)))
             (let ((pos (min (line-end-position) (+ (point) column))))
               (and (equal (vtermrs--place-text pos -1) before)
                    (equal (vtermrs--place-text pos 1) after)
                    pos)))))
       ;; The nearest place with the same text around it, or with that on one side.
       (let ((regexp (lambda (chars)
                       (mapconcat (lambda (char) (regexp-quote (string char))) chars "[ \n]*")))
             (wanted (if (< end start) (- (point-max) end) (+ (point-min) start)))
             (case-fold-search nil)
             (best nil))
         (cl-loop
          for (left . right) in (list (cons before after) (cons before nil) (cons nil after))
          until best
          when (or left right)
          do (goto-char (point-min))
          (while (re-search-forward (concat "\\(" (funcall regexp left) (if left "\\)[ \n]*\\(" "\\)\\(")
                                            (funcall regexp right) "\\)")
                                    nil t)
            (let ((next (match-end 0))
                  (pos (if (and right (or (null left) (and (= lines 0) (= spaces 0))))
                           (match-beginning 2)
                         (goto-char (match-end 1))
                         (if (= lines 0)
                             (min (line-end-position) (+ (point) spaces))
                           (forward-line lines)
                           (min (line-end-position) (+ (point) spaces))))))
              (when (or (null best) (< (abs (- pos wanted)) (abs (- best wanted))))
                (setq best pos))
              ;; Repeated text can match again inside of this.
              (goto-char (max (1+ (match-beginning 0)) (min next (line-end-position)))))))
         best)
       ;; It is gone: at the start, or changed on the screen.
       (if (< end start)
           (max (point-min) (- (point-max) end))
         (point-min))))))

(defvar-local vtermrs--line-origin nil
  "The buffer line of the terminal's line 0, from the last redraw.
It is nil while the alternate screen is shown.")

(defvar-local vtermrs--main-screen-readers nil
  "What windows showed of the main screen when the alternate one was shown.
This is (ORIGIN . READERS), see `vtermrs--line-origin' and `vtermrs--note-readers'.")

(defvar-local vtermrs--main-screen-narrowing nil
  "The places that the buffer was narrowed to when the alternate screen was shown.
This is (ORIGIN START END).")

(defun vtermrs--note-readers (following)
  "Note the mark and what the windows show that are not FOLLOWING the output.
Each element is (WINDOW PLACE START-LINES), where START-LINES are the lines from
the start of the window to PLACE.  WINDOW is nil for the mark."
  (nconc
   (when (and (mark t) (> (mark t) (point-min)))
     (list (list nil (vtermrs--note-place (mark t)))))
   (cl-loop for win in (get-buffer-window-list (current-buffer) nil t)
            unless (or (not (window-live-p win)) (memq win following)
                       (= (window-point win) (point-min)))
            collect (save-excursion
                      (goto-char (window-point win))
                      (let ((line (line-beginning-position))
                            (start (window-start win)))
                        (list win (vtermrs--note-place (window-point win))
                              ;; A new window has no start yet.
                              (and (<= start line)
                                   (<= (count-lines start line) (window-body-height win))
                                   (count-lines start line))))))))

(defun vtermrs--restore-readers (readers moved)
  "Show again what READERS showed.
MOVED is as in `vtermrs--find-place'."
  (pcase-dolist (`(,win ,place ,start-lines) readers)
    (cond
     ((null win)
      (when (mark t)
        (set-marker (mark-marker) (vtermrs--find-place place moved))))
     ((and (window-live-p win) (eq (window-buffer win) (current-buffer)))
      (let ((pos (vtermrs--find-place place moved)))
        (set-window-point win pos)
        (when start-lines
          (save-excursion
            (goto-char pos)
            (forward-line (- start-lines))
            (set-window-start win (point) t))))))))

(defun vtermrs--readers-after-redraw (readers origin replaced)
  "Restore READERS after a redraw that replaced the text if REPLACED is non-nil.
ORIGIN was the value of `vtermrs--line-origin' before it."
  (let ((moved (and origin vtermrs--line-origin (- vtermrs--line-origin origin))))
    (cond
     ;; Markers stay on text that was not replaced.
     ((not replaced))
     ;; The alternate screen hides the text.
     ((null vtermrs--line-origin)
      (when origin
        (setq vtermrs--main-screen-readers (cons origin readers))))
     (vtermrs--main-screen-readers
      (pcase-let ((`(,old . ,saved) vtermrs--main-screen-readers))
        (setq vtermrs--main-screen-readers nil)
        ;; Those that only showed the alternate screen follow the output again.
        (pcase-dolist (`(,win . ,_) readers)
          (when (and win (window-live-p win) (not (assq win saved)))
            (set-window-point win (point))))
        (vtermrs--restore-readers saved (- vtermrs--line-origin old))))
     (t (vtermrs--restore-readers readers moved)))))

(defun vtermrs--do-render ()
  "Execute pending render, also while the buffer is narrowed."
  (let* ((origin vtermrs--line-origin)
         (beg (point-min))
         (end (point-max))
         (narrowed (and (buffer-narrowed-p) vtermrs--render-pending
                        (save-restriction
                          (widen)
                          (list (vtermrs--note-place beg) (vtermrs--note-place end)
                                (copy-marker (point-max)))))))
    (save-restriction
      (widen)
      (vtermrs--do-render-widened))
    (when (buffer-live-p (current-buffer))
      (pcase-let ((`(,start ,stop ,last) narrowed)
                  (replaced nil))
        (when last
          (setq replaced (save-restriction (widen) (= last (point-min))))
          (set-marker last nil))
        (cond
         ((and replaced origin)
          (widen)
          (if vtermrs--line-origin
              (vtermrs--narrow-to-places start stop (- vtermrs--line-origin origin))
            (setq vtermrs--main-screen-narrowing (list origin start stop))))
         ((and vtermrs--main-screen-narrowing vtermrs--line-origin)
          (pcase-let ((`(,old ,start ,stop) vtermrs--main-screen-narrowing))
            (setq vtermrs--main-screen-narrowing nil)
            (unless (buffer-narrowed-p)
              (vtermrs--narrow-to-places start stop (- vtermrs--line-origin old))))))))))

(defun vtermrs--narrow-to-places (start end moved)
  "Narrow to the text between the places START and END.
MOVED is as in `vtermrs--find-place'."
  (let ((beg (vtermrs--find-place start moved)) (end (vtermrs--find-place end moved)))
    (when (< beg end)
      (narrow-to-region beg end))))

(defun vtermrs--do-render-widened ()
  "Execute pending render in the whole buffer."
  (vtermrs--cancel-render-timer)
  (when (and vtermrs--render-pending
             vtermrs--term
             (not (bound-and-true-p vtermrs-copy-mode))
             (buffer-live-p (current-buffer)))
    (setq vtermrs--render-pending nil
          vtermrs--last-render-time (float-time))
    (let* ((inhibit-read-only t)
           (inhibit-modification-hooks t)
           (selected-win (let ((w (selected-window)))
                           (and (window-live-p w)
                                (eq (window-buffer w) (current-buffer))
                                w)))
           (selected-was-at-bottom (and selected-win
                                        (vtermrs--window-at-bottom-p selected-win)))
           (at-bottom-wins (cl-remove-if-not #'vtermrs--window-at-bottom-p
                                             (get-buffer-window-list (current-buffer) nil t)))
           (following (append (and selected-was-at-bottom (list selected-win)) at-bottom-wins))
           (origin vtermrs--line-origin)
           (last nil)
           (readers nil)
           (render-result nil))
      ;; Poll and handle intercepted events (clipboard, mouse mode, etc.).
      ;; Defer inline image events until AFTER redraw so text redraws never
      ;; wipe newly placed images and images anchor to the post-redraw cursor line.
      ;; Isolate hook errors so a failing user hook never aborts rendering.
      (vtermrs--poll-and-handle-pre-events)
      ;; Re-check buffer/term/copy-mode liveness after pre-event hooks (a user hook
      ;; may have killed the buffer or entered `vtermrs-copy-mode').
      (when (and (buffer-live-p (current-buffer))
                 vtermrs--term
                 (not (bound-and-true-p vtermrs-copy-mode)))
        ;; Render the terminal
        (setq readers (vtermrs--note-readers following)
              ;; Only when all the text is replaced it goes to the start.
              last (and (> (buffer-size) 0) (copy-marker (point-max)))
              render-result
              (pcase vtermrs-render-method
                ('normal (vtermrs--redraw vtermrs--term))
                ('row-diff (vtermrs--redraw-diff vtermrs--term))
                ('char-diff
                 (vtermrs--redraw-char-diff vtermrs--term)
                 ;; This may have deleted characters without any new text.
                 (vtermrs--align-screen-again))
                (_ (vtermrs--redraw vtermrs--term))))
        ;; Place links and deferred inline images only after an actual redraw.
        ;; While DEC 2026 synchronized output returns 'sync-pending, keep them
        ;; queued so they anchor to the synchronized post-render buffer.
        (unless (eq render-result 'sync-pending)
          (vtermrs--note-line-origin)
          (vtermrs--apply-hyperlinks)
          (let ((to-run vtermrs--pending-deferred-events))
            (setq vtermrs--pending-deferred-events nil)
            (vtermrs--take-image-ops)
            (when to-run
              (condition-case err
                  (vtermrs--handle-events to-run)
                (error
                 (message "vtermrs: Image event handler error: %s" (error-message-string err)))))
            (vtermrs--sync-images)
            (vtermrs--show-placeholders)))
        ;; Sync windows to live cursor point (preserving intentionally scrolled-up
        ;; selected viewports unless keyboard input requested scrolling to bottom).
        (when (buffer-live-p (current-buffer))
          (unless (eq render-result 'sync-pending)
            (vtermrs--sync-windows-to-cursor (point) selected-was-at-bottom (or at-bottom-wins 'none))
            (vtermrs--readers-after-redraw readers origin (and last (= last (point-min)))))
          ;; Edits have to update each marker until it is collected.
          (when last (set-marker last nil))
          ;; If DEC 2026 synchronized output deferred rendering, schedule a bounded
          ;; retry so an unclosed CSI ? 2026 h can never freeze or blank the screen.
          (when (eq render-result 'sync-pending)
            (setq vtermrs--render-pending t)
            (unless vtermrs--render-timer
              (let ((buf (current-buffer)))
                (setq vtermrs--render-timer
                      (run-at-time 0.05 nil
                                   (lambda ()
                                     (when (buffer-live-p buf)
                                       (with-current-buffer buf
                                         (vtermrs--do-render))))))))))))
    (when (and vtermrs-enable-virtual-scrollback
               (buffer-live-p (current-buffer)))
      (vtermrs--maybe-trigger-virtual-scroll))))

(defconst vtermrs--hidden-render-delay 0.25
  "Seconds between renders of a buffer that no window shows.")

(defun vtermrs--render-when-shown (_window)
  "Render the output that arrived while no window showed the buffer."
  (when vtermrs--render-pending
    (vtermrs--do-render)))

(defun vtermrs--schedule-render ()
  "Schedule a render with frame coalescing."
  (setq vtermrs--render-pending t)
  (let ((interval (vtermrs--frame-interval)))
    (cond
     ((null interval)
      (vtermrs--do-render))
     (vtermrs--render-timer
      nil)
     (t
      (let* ((elapsed (- (float-time) vtermrs--last-render-time))
             ;; Keep a tiny coalescing floor (<= 4ms) so multi-chunk PTY bursts
             ;; (e.g. vim ?25l..?25h or shell \r\n + prompt) batch into one frame.
             (min-delay (min interval 0.004))
             (delay (max min-delay
                         (- (if (get-buffer-window nil t)
                                interval
                              vtermrs--hidden-render-delay)
                            elapsed)))
             (buf (current-buffer)))  ; Capture buffer at schedule time
        (setq vtermrs--render-timer
              (run-at-time delay nil #'vtermrs--render-after-burst buf
                           (+ (float-time) delay vtermrs--burst-limit))))))))

(defconst vtermrs--burst-limit 0.016
  "Seconds that a render waits at most for output that comes without a pause.")

(defconst vtermrs--burst-pause 0.002
  "Seconds without output after which a burst is over.")

(defun vtermrs--render-after-burst (buffer latest &optional seen)
  "Render BUFFER once its output pauses, at the time LATEST at the latest.
A program's screen comes in pieces; one drawn in between shows the cursor in the
middle of the screen.  SEEN is when output had come last at the last look."
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (if (and vtermrs--render-timer
               (not (eql seen vtermrs--last-output-time))
               (< (float-time) latest))
          ;; Emacs reads output only between timers: look again after that.
          (setq vtermrs--render-timer
                (run-at-time vtermrs--burst-pause nil #'vtermrs--render-after-burst
                             buffer latest vtermrs--last-output-time))
        (vtermrs--do-render)))))

(defun vtermrs--cancel-render-timer ()
  "Cancel pending render timer."
  (when vtermrs--render-timer
    (cancel-timer vtermrs--render-timer)
    (setq vtermrs--render-timer nil)))

(defun vtermrs--maybe-trigger-virtual-scroll ()
  "Trigger lazy load or trim around window position.
Fast-paths out in O(1) when neither lazy-load nor trimming is possible,
and never calls `(window-end win t)' to avoid forcing C redisplay stalls."
  (when (and vtermrs--term
             (not vtermrs--render-pending)
             (not (and (fboundp 'vtermrs--is-alt-screen)
                       (ignore-errors (vtermrs--is-alt-screen vtermrs--term)))))
    (let ((can-load (> vtermrs--sb-window-start 0))
          ;; Each line contains at least 1 newline character, so buffer-size <=
          ;; max-lines implies total-lines <= max-lines in O(1).
          (maybe-trim (> (- (point-max) (point-min)) vtermrs--sb-max-buffer-lines)))
      (when (or can-load maybe-trim)
        (let ((win (get-buffer-window (current-buffer))))
          (when win
            (let* ((need-load (and can-load
                                   (<= (line-number-at-pos (window-start win))
                                       (max 1 vtermrs--sb-scroll-guard))))
                   (total-lines (when (and (not need-load) maybe-trim)
                                  (count-lines (point-min) (point-max))))
                   (need-trim (and total-lines
                                   (> total-lines vtermrs--sb-max-buffer-lines)
                                   (> (line-number-at-pos (window-end win nil))
                                      (- total-lines vtermrs--sb-scroll-guard)))))
              (cond
               (need-load
                (setq vtermrs--sb-pending-op `(:action load :arg ,vtermrs--sb-chunk-size)))
               (need-trim
                (setq vtermrs--sb-pending-op
                      `(:action trim :arg ,(- total-lines vtermrs--sb-max-buffer-lines)))))
              (when vtermrs--sb-pending-op
                (vtermrs--schedule-virtual-scroll)))))))))

;;; ============================================================
;;; Process Filter
;;; ============================================================

(defconst vtermrs-control-seq-regexp
  "\e\\[\\??[0-9;]*[a-zA-Z]\\|\e][0-9]*;[^\a\e]*\\(\a\\|\e\\\\\\)\\|\e[()][AB012]\\|\e[>=]\\|\e[78DMHcn]\\|\e%[@G]\\|\e#[0-9]\\|\C-g\\|\C-h\\|\C-n\\|\C-o"
  "Regexp matching terminal control sequences.")

(defconst vtermrs-control-seq-prefix-regexp
  "\e\\[\\??[0-9;]*\\|\e][0-9]*;?[^\a\e]*\\|\e[()#%]?\\|\e$"
  "Regexp matching incomplete control sequences.")

(defvar-local vtermrs--undecoded-bytes nil
  "Undecoded bytes from previous filter call.")

(defun vtermrs--filter (process input)
  "Process filter for vtermrs."
  (when-let* ((buf (process-buffer process)))
    (when (buffer-live-p buf)
      (with-current-buffer buf
        (when vtermrs--term
          (let ((inhibit-read-only t)
                (inhibit-modification-hooks t))
            (vtermrs--update-activity-time)
            (vtermrs--write-input vtermrs--term input)
            ;; Answer intercepted queries (OSC 10/11, Kitty ?u, XTVERSION, DECRQM,
            ;; OSC 7501, XTWINOPS) BEFORE `vtermrs--update' flushes backend DA1/CPR
            ;; replies so shells like fish 4.x never see DA1 before query replies.
            (vtermrs--poll-and-handle-pre-events t)
            (when (and (buffer-live-p buf) vtermrs--term)
              (if (and (boundp 'vtermrs-enable-frame-coalescing)
                       (not vtermrs-enable-frame-coalescing))
                  (progn
                    (vtermrs--update vtermrs--term nil)
                    (setq vtermrs--render-pending t)
                    (vtermrs--do-render))
                ;; Flush terminal query replies (CPR/DA1 for htop/vim) immediately without
                ;; forcing a synchronous full redraw; coalesce rendering at 144fps.
                (setq vtermrs--last-output-time (float-time))
                (vtermrs--update vtermrs--term nil)
                (vtermrs--schedule-render)))))))))

;;; ============================================================
;;; Key Handling
;;; ============================================================

(defvar-local vtermrs--server-app-cursor nil
  "Non-nil when DECCKM (application cursor keys, ?1h) is active in server mode.")

(defvar-local vtermrs--server-kitty-keyboard-flags 0
  "Active Kitty keyboard protocol flags synced from server in server mode.")

(defun vtermrs--key-to-bytes (key &optional shift meta ctrl)
  "Convert KEY with modifiers to terminal byte sequence.
Supports xterm modifier encoding (Shift/Meta/Ctrl) for arrows, Home/End,
PageUp/PageDown, Insert/Delete, F1..F12, Ctrl+Meta, Meta+RET/DEL, and
Ctrl+punctuation (@ [ \\ ] ^ _ ?).
Returns a string suitable for sending to the terminal."
  (let ((mod (+ 1 (if shift 1 0) (if meta 2 0) (if ctrl 4 0)))
        (result nil))
    (cond
     ;; Empty/nil keys produce no bytes
     ((or (null key) (string-empty-p key))
      (setq result nil))
     ;; Special keys (support both Emacs angle-bracket names and short names)
     ((member key '("RET" "<return>" "<kp-enter>"))
      (setq result (cond (ctrl (format "\e[13;%du" (if meta 7 5)))
                         (meta "\e\r")
                         (t "\r"))))
     ((or (member key '("<backtab>" "<iso-lefttab>"))
          (and shift (member key '("TAB" "<tab>"))))
      (setq result (if (or meta ctrl)
                       (format "\e[1;%dZ" (+ 2 (if meta 2 0) (if ctrl 4 0)))
                     "\e[Z")))
     ((member key '("TAB" "<tab>"))
      (setq result (cond (ctrl (format "\e[9;%du" mod))
                         (meta "\e\t")
                         (t "\t"))))
     ((member key '("ESC" "<escape>"))
      (setq result (cond ((or shift ctrl) (format "\e[27;%du" mod))
                         (meta "\e\e")
                         (t "\e"))))
     ((member key '("DEL" "backspace" "<backspace>"))
      (setq result (cond
                    (shift (format "\e[127;%du" mod))
                    ((and meta ctrl) "\e\x08")
                    (meta "\e\177")
                    (ctrl "\x08")
                    (t "\177"))))
     ((member key '("SPC" "<space>"))
      (setq result (cond
                    ((and meta ctrl) "\e\0")
                    (ctrl "\0")
                    (meta "\e ")
                    (t " "))))
     ;; Arrow & Home/End keys (xterm CSI 1;<mod><letter> when modified;
     ;; SS3 `\eO<letter>` when unmodified and DECCKM application cursor mode is active)
     ((member key '("up" "<up>"))
      (setq result (cond ((> mod 1) (format "\e[1;%dA" mod))
                         (vtermrs--server-app-cursor "\eOA")
                         (t "\e[A"))))
     ((member key '("down" "<down>"))
      (setq result (cond ((> mod 1) (format "\e[1;%dB" mod))
                         (vtermrs--server-app-cursor "\eOB")
                         (t "\e[B"))))
     ((member key '("right" "<right>"))
      (setq result (cond ((> mod 1) (format "\e[1;%dC" mod))
                         (vtermrs--server-app-cursor "\eOC")
                         (t "\e[C"))))
     ((member key '("left" "<left>"))
      (setq result (cond ((> mod 1) (format "\e[1;%dD" mod))
                         (vtermrs--server-app-cursor "\eOD")
                         (t "\e[D"))))
     ((member key '("home" "<home>"))
      (setq result (cond ((> mod 1) (format "\e[1;%dH" mod))
                         (vtermrs--server-app-cursor "\eOH")
                         (t "\e[H"))))
     ((member key '("end" "<end>"))
      (setq result (cond ((> mod 1) (format "\e[1;%dF" mod))
                         (vtermrs--server-app-cursor "\eOF")
                         (t "\e[F"))))
     ;; Tilde navigation keys (xterm CSI <code>;<mod>~ when modified)
     ((member key '("prior" "<prior>"))
      (setq result (if (> mod 1) (format "\e[5;%d~" mod) "\e[5~")))
     ((member key '("next" "<next>"))
      (setq result (if (> mod 1) (format "\e[6;%d~" mod) "\e[6~")))
     ((member key '("insert" "<insert>"))
      (setq result (if (> mod 1) (format "\e[2;%d~" mod) "\e[2~")))
     ((member key '("delete" "<delete>"))
      (setq result (if (> mod 1) (format "\e[3;%d~" mod) "\e[3~")))
     ;; Function keys (f1..f12 or <f1>..<f12>) with xterm modifier support
     ((string-match "^<?f\\([0-9]+\\)>?$" key)
      (let ((n (string-to-number (match-string 1 key))))
        (setq result
              (pcase n
                (1 (if (> mod 1) (format "\e[1;%dP" mod) "\eOP"))
                (2 (if (> mod 1) (format "\e[1;%dQ" mod) "\eOQ"))
                (3 (if (> mod 1) (format "\e[1;%dR" mod) "\eOR"))
                (4 (if (> mod 1) (format "\e[1;%dS" mod) "\eOS"))
                (5 (if (> mod 1) (format "\e[15;%d~" mod) "\e[15~"))
                (6 (if (> mod 1) (format "\e[17;%d~" mod) "\e[17~"))
                (7 (if (> mod 1) (format "\e[18;%d~" mod) "\e[18~"))
                (8 (if (> mod 1) (format "\e[19;%d~" mod) "\e[19~"))
                (9 (if (> mod 1) (format "\e[20;%d~" mod) "\e[20~"))
                (10 (if (> mod 1) (format "\e[21;%d~" mod) "\e[21~"))
                (11 (if (> mod 1) (format "\e[23;%d~" mod) "\e[23~"))
                (12 (if (> mod 1) (format "\e[24;%d~" mod) "\e[24~"))
                (_ nil)))))
     ;; Names of other keys, and of the pseudo-keys of direct mode, are no text.
     ((string-match-p "\\`<.+>\\'" key)
      (setq result nil))
     ;; Single character
     ((= (length key) 1)
      (let ((char (aref key 0)))
        (cond
         ;; Ctrl (and optional Meta) modifier
         (ctrl
          (let ((ctrl-byte
                 (cond
                  ((and (>= char ?a) (<= char ?z)) (- char 96))
                  ((and (>= char ?A) (<= char ?Z)) (- char 64))
                  ((or (= char ?@) (= char ?\s)) 0)
                  ((= char ?\[) 27)
                  ((= char ?\\) 28)
                  ((= char ?\]) 29)
                  ((= char ?^) 30)
                  ((or (= char ?_) (= char ?/)) 31)
                  ((= char ??) 127)
                  (t nil))))
            (setq result
                  (cond ((null ctrl-byte) (format "\e[%d;%du" char (if meta 7 5)))
                        (meta (concat "\e" (string ctrl-byte)))
                        (t (string ctrl-byte))))))
         ;; Meta modifier
         (meta
          (setq result (concat "\e" key)))
         ;; Plain character
         (t
          (setq result key)))))
     ;; Multi-character key name - try to use as-is
     (t
      (setq result key)))
    result))

(defun vtermrs--process-live-p ()
  "Return non-nil if `vtermrs--process' is usable for sending input.
Returns t for live process objects and non-process test mocks, nil for exited processes."
  (and vtermrs--process
       (or (not (processp vtermrs--process))
           (process-live-p vtermrs--process))))

(defun vtermrs--small-letter (char)
  "Return the small letter of CHAR in Unicode, or CHAR if there is no single one."
  (or (and (not (get-char-code-property char 'special-lowercase))
           (get-char-code-property char 'lowercase))
      char))

(defun vtermrs--encode-kitty-key (key shift meta ctrl flags)
  "Encode KEY with modifiers using Kitty CSI-u when FLAGS requires it, or nil."
  (when (and (integerp flags) (> flags 0) (stringp key) (> (length key) 0))
    (let* ((report-all (not (zerop (logand flags 8))))
           (disambiguate (not (zerop (logand flags 1))))
           (is-backtab (member key '("<backtab>" "<iso-lefttab>")))
           (is-upper (and (= (length key) 1)
                          (/= (vtermrs--small-letter (aref key 0)) (aref key 0))))
           (eff-shift (or shift is-backtab is-upper))
           (cp (cond
                ((member key '("RET" "<return>")) 13)
                ((equal key "<kp-enter>") 57414)
                ((member key '("TAB" "<tab>" "<backtab>" "<iso-lefttab>")) 9)
                ((member key '("SPC" "<space>")) 32)
                ((member key '("ESC" "<escape>")) 27)
                ((member key '("DEL" "backspace" "<backspace>")) 127)
                ((= (length key) 1)
                 (let ((ch (if (and ctrl (equal key "@")) ?\s (aref key 0)))) ; C-SPC is also C-@
                   (vtermrs--small-letter ch)))
                (t nil)))
           (mod (+ 1 (if eff-shift 1 0) (if meta 2 0) (if ctrl 4 0))))
      (cond
       ;; Not CSI R, which is also the answer about the cursor.
       ((member key '("<f3>" "f3"))
        (when (or report-all disambiguate)
          (if (= mod 1) "\e[13~" (format "\e[13;%d~" mod))))
       ((not (and cp
                  (or report-all
                      (and disambiguate
                           (or (= cp 27)
                               ctrl
                               meta
                               ;; Space with Shift alone is still text.
                               (and (> mod 1) (memq cp '(9 13 127 57414))))))))
        nil)
       ;; The text of the key, if it writes some.
       ((and report-all (not (zerop (logand flags 16)))
             (not ctrl) (not meta) (not (equal key "<kp-enter>"))
             (not (eq (get-char-code-property cp 'general-category) 'Cc)))
        (format "\e[%d;%s;%du" cp (if (= mod 1) "" mod)
                (if (= (length key) 1) (aref key 0) cp)))
       ((= mod 1) (format "\e[%du" cp))
       (t (format "\e[%d;%du" cp mod))))))

(defun vtermrs-send-composed-text (text)
  "Send TEXT, written in the minibuffer with an input method of Emacs.
Input methods do not work in the terminal itself.  This uses the one of the
buffer, or `default-input-method'."
  (interactive
   (list (let ((method (or current-input-method default-input-method)))
           (minibuffer-with-setup-hook
               (lambda ()
                 (when (and method (not current-input-method))
                   (activate-input-method method)))
             (read-string "Send text: ")))))
  (vtermrs-send-string text))

(defconst vtermrs--key-synonyms
  (append '(("<deletechar>" . "<delete>") ("<kp-decimal>" . ".") ("<kp-separator>" . ",")
            ("<kp-add>" . "+") ("<kp-subtract>" . "-") ("<kp-multiply>" . "*")
            ("<kp-divide>" . "/") ("<kp-equal>" . "=") ("<kp-space>" . "SPC") ("<kp-tab>" . "<tab>")
            ("<kp-page-up>" . "<prior>") ("<kp-page-down>" . "<next>"))
          (mapcar (lambda (n) (cons (format "<kp-%d>" n) (number-to-string n)))
                  (number-sequence 0 9))
          (mapcar (lambda (name) (cons (format "<kp-%s>" name) (format "<%s>" name)))
                  '("up" "down" "left" "right" "home" "end" "prior" "next" "insert" "delete")))
  "Names of keys that do the same as another one.")

(defun vtermrs-send-key (key &optional shift meta ctrl _accept-proc-output)
  "Send KEY to the terminal.
Optional _ACCEPT-PROC-OUTPUT is accepted for `vterm.el' compatibility."
  (interactive "sKey: ")
  (setq key (or (cdr (assoc key vtermrs--key-synonyms)) key))
  (when vtermrs-scroll-to-bottom-on-input
    (vtermrs--scroll-to-bottom))
  (if (bound-and-true-p vtermrs--server-mode)
      ;; Server mode: honor Kitty keyboard protocol flags before legacy key encoding
      (let ((key-bytes (or (vtermrs--encode-kitty-key
                            key shift meta ctrl vtermrs--server-kitty-keyboard-flags)
                           (vtermrs--key-to-bytes key shift meta ctrl))))
        (when key-bytes
          (vtermrs--server-send-input key-bytes)))
    ;; Direct mode: process through local VT backend
    (when vtermrs--term
      (let ((inhibit-read-only t)
            (inhibit-modification-hooks t))
        (let ((output (vtermrs--update vtermrs--term key shift meta ctrl)))
          (when (and output (stringp output) (vtermrs--process-live-p))
            (vtermrs--send-to-process vtermrs--process output)))
        (when (and (processp vtermrs--process) (process-live-p vtermrs--process))
          (accept-process-output vtermrs--process 0 nil t))
        (vtermrs--schedule-render)))))

(defun vtermrs--sanitize-paste-text (text)
  "Strip embedded 7-bit and 8-bit bracketed-paste markers from TEXT to a fixed point.
Prevents nested escape injection such as `ESC[20ESC[201~1~'.
CR LF becomes one line end, and raw bytes, which are no characters, U+FFFD."
  (let ((cur (replace-regexp-in-string
              "\r\n" "\n"
              ;; Bytes can be text in UTF-8.
              (if (multibyte-string-p text) text (decode-coding-string text 'utf-8-unix))
              t t))
        (next nil))
    (while (not (equal cur (setq next (replace-regexp-in-string
                                       "\e\\[20[01]~\\|\u009b20[01]~" "" cur))))
      (setq cur next))
    (if (not (string-match-p "[\x3fff80-\x3fffff]" cur))
        cur
      ;; `replace-regexp-in-string' takes long if there are many.
      (with-temp-buffer
        (insert (substring-no-properties cur))
        (goto-char (point-min))
        (while (re-search-forward "[\x3fff80-\x3fffff]+" nil t)
          (replace-match (make-string (- (match-end 0) (match-beginning 0)) #xfffd) t t))
        (buffer-string)))))

(defun vtermrs--send-to-process (process string)
  "Send STRING to PROCESS, after what is being sent to it already.
Emacs sleeps up to 20 ms whenever the other side has no room, as for each KB of
a paste into a terminal on macOS.  Send pieces that fit, and let the other side
read them; Emacs shows meanwhile what comes back."
  (let ((real (processp process)) (quitting nil))
    (cond
     ;; Output that is handled below can have an answer.
     ((and real (process-get process 'vtermrs-sending))
      (process-put process 'vtermrs-send-queue
                   (cons string (process-get process 'vtermrs-send-queue))))
     ((or (not real)
          (<= (string-bytes string) (vtermrs--send-size process)))
      (process-send-string process string))
     (t
      (process-put process 'vtermrs-sending t)
      (unwind-protect
          (while string
            (if (eq (process-type process) 'network)
                (when (vtermrs--send-message process string)
                  (setq quitting t))
              (vtermrs--send-pieces
               process string (lambda (piece) (process-send-string process piece))))
            (let ((queue (reverse (process-get process 'vtermrs-send-queue))))
              (process-put process 'vtermrs-send-queue (reverse (cdr queue)))
              (setq string (car queue))))
        (process-put process 'vtermrs-sending nil)
        (process-put process 'vtermrs-send-queue nil))
      ;; What waited behind the message, like a new size, is sent by now.
      (when quitting
        (if inhibit-quit
            (setq quit-flag t)
          (signal 'quit nil)))))))

(defun vtermrs--send-size (process)
  "Return how many bytes PROCESS surely has room for."
  (if (eq (process-type process) 'network) 8192 512))

(defun vtermrs--send-pieces (process string send)
  "Call SEND with pieces of STRING for which PROCESS surely has room."
  (let ((start 0)
        (size (max 1 (/ (* (vtermrs--send-size process) (length string))
                        (max 1 (string-bytes string))))))
    (while (and (< start (length string)) (process-live-p process))
      (funcall send (substring string start (min (length string) (+ start size))))
      (setq start (+ start size))
      (accept-process-output process 0.0002 nil t))))

(defconst vtermrs--send-patience 1.0
  "Seconds that a server has for the rest of a message after quitting.")

(defun vtermrs--send-message (process string)
  "Send STRING, a message of the server, to PROCESS as a whole.
Return non-nil if the user quits meanwhile.  Half a message would spoil the next
one, so the rest is sent still.  But close the connection if the server does not
read that within `vtermrs--send-patience' seconds, or if the user quits again."
  (let ((deadline nil) (inhibit-quit t))
    (vtermrs--send-pieces
     process string
     (lambda (piece)
       (when (and quit-flag (not deadline))
         (setq quit-flag nil
               deadline (+ (float-time) vtermrs--send-patience)))
       (condition-case nil
           ;; Emacs waits here for room.  It keeps a piece that is interrupted,
           ;; and sends it before the next one.
           (let ((inhibit-quit nil))
             (if deadline
                 (with-timeout ((max 0.01 (- deadline (float-time)))
                                (delete-process process))
                   (process-send-string process piece))
               (process-send-string process piece)))
         (quit
          (if deadline
              (delete-process process)
            (setq deadline (+ (float-time) vtermrs--send-patience)))))))
    deadline))

(defun vtermrs--send-paste (text)
  "Send TEXT to the program of this terminal as pasted, in the direct mode.
Quitting ends the paste for the program too."
  (vtermrs-send-key "<start_paste>")
  (unwind-protect
      (let ((output (vtermrs--send-string vtermrs--term text)))
        (when (and output (stringp output) (vtermrs--process-live-p))
          (vtermrs--send-to-process vtermrs--process output)))
    ;; Emacs keeps this for a program that does not read now.
    (with-timeout (0.3)
      (vtermrs-send-key "<end_paste>"))))

(defun vtermrs-send-string (string &optional paste-p)
  "Send STRING to the terminal.
When PASTE-P is non-nil (for `vterm.el' compatibility), wrap STRING in
bracketed paste markers and neutralize embedded paste-end escapes."
  (when (stringp string)
    (when vtermrs-scroll-to-bottom-on-input
      (vtermrs--scroll-to-bottom))
    (if paste-p
        (let ((safe-text (vtermrs--sanitize-paste-text string)))
          (cond
           ((bound-and-true-p vtermrs--server-mode)
            (if (bound-and-true-p vtermrs--server-bracketed-paste)
                (vtermrs--server-send-input (concat "\e[200~" safe-text "\e[201~"))
              (vtermrs--server-send-input safe-text)))
           (vtermrs--term
            (vtermrs--send-paste safe-text))))
      (if (bound-and-true-p vtermrs--server-mode)
          (vtermrs--server-send-input string)
        (when (vtermrs--process-live-p)
          (vtermrs--send-to-process vtermrs--process string))))))

(defun vtermrs-send-return ()
  "Send return key."
  (interactive)
  (vtermrs-send-key "RET"))

(defun vtermrs-send-shift-return ()
  "Send Shift+Return (newline in Claude Code, Codex, Agy, Neovim).
Sends CSI u `\\e[13;2u' when Kitty keyboard protocol is active, else `\\e\\r'."
  (interactive)
  (let ((kitty-flags
         (cond
          ((bound-and-true-p vtermrs--server-mode)
           vtermrs--server-kitty-keyboard-flags)
          ((and vtermrs--term (fboundp 'vtermrs--get-kitty-keyboard-flags))
           (ignore-errors (vtermrs--get-kitty-keyboard-flags vtermrs--term)))
          (t 0))))
    (if (and (integerp kitty-flags) (> kitty-flags 0))
        (vtermrs-send-string "\e[13;2u")
      (vtermrs-send-string "\e\r"))))

(defun vtermrs-self-insert ()
  "Send the last input character."
  (interactive)
  (let ((char (this-command-keys)))
    (vtermrs-send-key char)))

;;; ============================================================
;;; Mode Definition
;;; ============================================================

(defun vtermrs--translate-event-to-args (event &optional meta)
  "Translate EVENT as list of args for `vtermrs-send-key'.
Returns a list like: ((\"m\" shift meta ctrl))."
  (let* ((modifiers (event-modifiers event))
         (shift (memq 'shift modifiers))
         (meta (or meta (memq 'meta modifiers)))
         (ctrl (memq 'control modifiers))
         (raw-key (event-basic-type event))
         ;; Emacs has these keys as control characters, with or without Meta.
         (named-key (and (integerp event)
                         (cdr (assq (logand event (lognot ?\M-\0))
                                    '((?\r . "<return>") (?\t . "<tab>") (?\e . "<escape>"))))))
         keys)
    (if named-key
        (list (list named-key nil meta nil))
    (when-let* ((key (key-description (vector raw-key))))
      (when (and (not (symbolp event)) shift (not ctrl))
        (setq key (upcase key)))
      (setq keys (list (list key shift meta ctrl))))
    keys)))

(defun vtermrs--self-insert ()
  "Send invoking key to terminal."
  (interactive)
  (when (or vtermrs--term (bound-and-true-p vtermrs--server-mode))
    (dolist (key (vtermrs--translate-event-to-args last-command-event))
      (apply #'vtermrs-send-key key))))

(defun vtermrs--self-insert-meta ()
  "Send invoking key with meta to terminal."
  (interactive)
  (when (or vtermrs--term (bound-and-true-p vtermrs--server-mode))
    (dolist (key (vtermrs--translate-event-to-args last-command-event :meta))
      (apply #'vtermrs-send-key key))))

(defun vtermrs--exclude-keys (map exceptions)
  "Setup key bindings in MAP, excluding EXCEPTIONS."
  ;; Bind function keys F1-F12
  (dolist (n (number-sequence 1 12))
    (let ((key (format "<f%d>" n)))
      (unless (member key exceptions)
        (define-key map (kbd key) #'vtermrs--self-insert))))
  ;; Bind all printable characters and control sequences
  (let ((esc-map (lookup-key map "\e")))
    (unless esc-map (setq esc-map (make-keymap)))
    (dotimes (i 128)
      (let ((key (make-string 1 i)))
        (unless (member (key-description key) exceptions)
          (define-key map key #'vtermrs--self-insert))
        ;; Avoid O and [ which are used in escape sequences
        (unless (or (eq i ?O) (eq i 91))
          (unless (member (key-description key "\e") exceptions)
            (define-key esc-map key #'vtermrs--self-insert-meta)))))
    (when (char-table-p (nth 1 esc-map))
      (set-char-table-range (nth 1 esc-map) '(#x80 . #x3fff7f) #'vtermrs--self-insert-meta))
    (define-key map "\e" esc-map)))

(defvar vtermrs--excepted-bindings nil
  "Alist of (KEY . COMMAND) removed from `vtermrs-mode-map' by an exception.")

(defun vtermrs--set-keymap-exceptions (symbol value)
  "Set SYMBOL to VALUE and update the bindings of an existing `vtermrs-mode-map'.
Only keys that were added or removed change; prefix keymaps are left alone."
  (let ((old (and (default-boundp symbol) (default-value symbol))))
    (set-default symbol value)
    (when (boundp 'vtermrs-mode-map)
      (dolist (key (append old value))
        (let* ((keys (kbd key))
               (binding (lookup-key vtermrs-mode-map keys)))
          (cond
           ((keymapp binding))
           ((member key value)
            (unless (member key old)
              (setf (alist-get key vtermrs--excepted-bindings nil nil #'equal) binding)
              (define-key vtermrs-mode-map keys nil)))
           ((null binding)
            (define-key vtermrs-mode-map keys
              (or (alist-get key vtermrs--excepted-bindings nil nil #'equal)
                  (if (and (string-prefix-p "M-" key) (integerp (aref keys 0)))
                      #'vtermrs--self-insert-meta
                    #'vtermrs--self-insert))))))))))

(defun vtermrs--bind-modified-special-keys (map exceptions)
  "Bind special keys with Shift, Control and Meta in MAP, excluding EXCEPTIONS.
Without a binding Emacs drops Shift or runs an unrelated global command.
Left out on purpose: S-prior and S-next scroll, S-insert pastes, C-insert copies."
  (dolist (key (append '("up" "down" "left" "right" "home" "end" "insert"
                         "delete" "prior" "next")
                       (mapcar (lambda (n) (format "f%d" n))
                               (number-sequence 1 12))))
    (dolist (mods '("S-" "C-" "M-" "C-S-" "M-S-" "C-M-" "C-M-S-"))
      (let ((name (format "%s<%s>" mods key)))
        (unless (or (member name '("S-<prior>" "S-<next>" "S-<insert>" "C-<insert>"))
                    (member name exceptions))
          (define-key map (kbd name) #'vtermrs--self-insert))))))

(defun vtermrs-send-ctrl-slash ()
  "Send C-/, which is the same byte as C-_ (0x1f) in most programs."
  (interactive)
  (vtermrs-send-key "/" nil nil t))

(defcustom vtermrs-keymap-exceptions
  '("C-c" "C-x" "C-g" "C-h" "C-u" "M-x" "M-o" "C-y" "M-y")
  "Exceptions for keymap bindings.
These keys will not be sent to the terminal."
  :type '(repeat string)
  :set #'vtermrs--set-keymap-exceptions
  :group 'vtermrs)

(defvar vtermrs-mode-map
  (let ((map (make-sparse-keymap)))
    (vtermrs--exclude-keys map vtermrs-keymap-exceptions)
    (vtermrs--bind-modified-special-keys map vtermrs-keymap-exceptions)
    ;; Special keys
    (define-key map [tab]                       #'vtermrs-send-tab)
    (define-key map (kbd "TAB")                 #'vtermrs-send-tab)
    (define-key map [backtab]                   #'vtermrs--self-insert)
    (define-key map [backspace]                 #'vtermrs-send-backspace)
    (define-key map (kbd "DEL")                 #'vtermrs-send-backspace)
    (define-key map [delete]                    #'vtermrs-send-delete)
    (define-key map [deletechar]                #'vtermrs-send-delete)
    (define-key map [M-backspace]               #'vtermrs-send-meta-backspace)
    (define-key map (kbd "M-DEL")               #'vtermrs-send-meta-backspace)
    (define-key map [C-backspace]               #'vtermrs-send-ctrl-backspace)
    (define-key map [return]                    #'vtermrs-send-return)
    (define-key map (kbd "RET")                 #'vtermrs-send-return)
    (define-key map [S-return]                  #'vtermrs-send-shift-return)
    (define-key map (kbd "S-RET")               #'vtermrs-send-shift-return)
    (define-key map [C-return]                  #'vtermrs--self-insert)
    ;; Arrow keys
    (define-key map [left]                      #'vtermrs--self-insert)
    (define-key map [right]                     #'vtermrs--self-insert)
    (define-key map [up]                        #'vtermrs--self-insert)
    (define-key map [down]                      #'vtermrs--self-insert)
    ;; Navigation keys
    (define-key map [prior]                     #'vtermrs--self-insert)
    (define-key map [S-prior]                   #'scroll-down-command)
    (define-key map [next]                      #'vtermrs--self-insert)
    (define-key map [S-next]                    #'scroll-up-command)
    (define-key map [home]                      #'vtermrs--self-insert)
    (define-key map [end]                       #'vtermrs--self-insert)
    (define-key map [insert]                    #'vtermrs--self-insert)
    (define-key map [escape]                    #'vtermrs--self-insert)
    ;; Remap commands
    (define-key map [remap self-insert-command] #'vtermrs--self-insert)
    (define-key map [remap yank]                #'vtermrs-yank)
    (define-key map [remap yank-pop]            #'vtermrs-yank-pop)
    (define-key map [remap xterm-paste]         #'vtermrs-xterm-paste)
    ;; Special control keys
    (define-key map (kbd "C-SPC")               #'vtermrs--self-insert)
    (define-key map (kbd "S-SPC")               #'vtermrs-send-space)
    (define-key map (kbd "C-/")                 #'vtermrs-send-ctrl-slash)
    ;; C-c prefix commands
    (define-key map (kbd "C-c C-c")             #'vtermrs--self-insert)
    (define-key map (kbd "C-c C-y")             #'vtermrs--self-insert)
    (define-key map (kbd "C-c C-g")             #'vtermrs--self-insert)
    (define-key map (kbd "C-c C-u")             #'vtermrs--self-insert)
    (define-key map (kbd "C-c C-t")             #'vtermrs-copy-mode)
    (define-key map (kbd "C-c C-n")             #'vtermrs-next-prompt)
    (define-key map (kbd "C-c C-p")             #'vtermrs-previous-prompt)
    (define-key map (kbd "C-c C-l")             #'vtermrs-clear-scrollback)
    (define-key map (kbd "C-c C-e")             #'vtermrs-send-composed-text)
    (define-key map (kbd "C-c C-b")             #'vtermrs-switch-buffer)
    (define-key map (kbd "C-c >")               #'vtermrs-next-buffer)
    (define-key map (kbd "C-c <")               #'vtermrs-previous-buffer)
    (define-key map (kbd "C-l")                 #'vtermrs-clear)
    ;; Mouse events (single/double/triple click, drag, wheel, and S/C/M modifiers
    ;; for TUI frameworks such as ratatui, htop, btop, tmux, and vim)
    (dolist (mod '("" "S-" "C-" "M-" "C-S-" "M-S-" "C-M-" "C-M-S-"))
      (dolist (btn '("mouse-1" "mouse-2" "mouse-3" "mouse-8" "mouse-9"))
        (define-key map (kbd (format "<%s%s>" mod btn)) #'vtermrs-mouse-down)
        (define-key map (kbd (format "<%sdown-%s>" mod btn)) #'vtermrs-mouse-down)
        (define-key map (kbd (format "<%sdrag-%s>" mod btn)) #'vtermrs-mouse-drag)
        (define-key map (kbd (format "<%sdouble-%s>" mod btn)) #'vtermrs-mouse-down)
        (define-key map (kbd (format "<%sdouble-down-%s>" mod btn)) #'vtermrs-mouse-down)
        (define-key map (kbd (format "<%sdouble-drag-%s>" mod btn)) #'vtermrs-mouse-drag)
        (define-key map (kbd (format "<%striple-%s>" mod btn)) #'vtermrs-mouse-down)
        (define-key map (kbd (format "<%striple-down-%s>" mod btn)) #'vtermrs-mouse-down)
        (define-key map (kbd (format "<%striple-drag-%s>" mod btn)) #'vtermrs-mouse-drag))
      (define-key map (kbd (format "<%swheel-up>" mod)) #'vtermrs-wheel-up)
      (define-key map (kbd (format "<%swheel-down>" mod)) #'vtermrs-wheel-down)
      (define-key map (kbd (format "<%swheel-left>" mod)) #'vtermrs-wheel-left)
      (define-key map (kbd (format "<%swheel-right>" mod)) #'vtermrs-wheel-right)
      (define-key map (kbd (format "<%smouse-4>" mod)) #'vtermrs-wheel-up)
      (define-key map (kbd (format "<%smouse-5>" mod)) #'vtermrs-wheel-down)
      (define-key map (kbd (format "<%smouse-6>" mod)) #'vtermrs-wheel-left)
      (define-key map (kbd (format "<%smouse-7>" mod)) #'vtermrs-wheel-right))
    (define-key map [mouse-movement] #'vtermrs-mouse-movement)
    (define-key map [remap pixel-scroll-precision] #'vtermrs-pixel-scroll)
    map)
  "Keymap for vtermrs-mode.")

(defun vtermrs-send-tab ()
  "Send tab to the terminal."
  (interactive)
  (vtermrs-send-key "<tab>"))

(defun vtermrs-send-backspace ()
  "Send backspace to the terminal."
  (interactive)
  (vtermrs-send-key "<backspace>"))

(defun vtermrs-send-delete ()
  "Send delete to the terminal."
  (interactive)
  (vtermrs-send-key "<delete>"))

(defun vtermrs-send-meta-backspace ()
  "Send M-backspace to the terminal."
  (interactive)
  (vtermrs-send-key "<backspace>" nil t))

(defun vtermrs-send-ctrl-backspace ()
  "Send C-backspace (0x08) to the terminal."
  (interactive)
  (vtermrs-send-key "<backspace>" nil nil t))

(defun vtermrs-send-space ()
  "Send space to the terminal (preserving Shift under Kitty keyboard protocol)."
  (interactive)
  (vtermrs-send-key " " (and (memq 'shift (event-modifiers last-input-event)) t)))

(defun vtermrs-clear-scrollback ()
  "Clear scrollback buffer in both Direct and Server modes."
  (interactive)
  (if (bound-and-true-p vtermrs--server-mode)
      (when (and vtermrs--session-id
                 vtermrs--server-process
                 (process-live-p vtermrs--server-process))
        (vtermrs--send-to-process
         vtermrs--server-process
         (concat (json-encode `((type . "ClearScrollback")
                                (session_id . ,vtermrs--session-id)))
                 "\n")))
    (setq vtermrs--sb-window-start 0
          vtermrs--sb-window-limit 0
          vtermrs--sb-pending-op nil)
    (vtermrs-send-key "<clear_scrollback>")))

(defun vtermrs-clear (&optional arg)
  "Clear the terminal screen.
With prefix ARG, also clear the scrollback buffer."
  (interactive "P")
  (when arg
    (vtermrs-clear-scrollback))
  (vtermrs-send-key "l" nil nil t))

(defun vtermrs-yank (&optional arg)
  "Yank text into the terminal (supports both Direct and Server modes).
With prefix ARG, select the ARG-th kill ring entry (matching `vterm-yank').
Neutralizes embedded bracketed-paste escape sequences (`ESC[200~'/`ESC[201~')
before sending to prevent paste-escape injection."
  (interactive "P")
  (let* ((idx (if arg (1- (prefix-numeric-value arg)) 0))
         (text (condition-case nil (current-kill idx t) (error nil))))
    (when (stringp text)
      (let ((safe-text (vtermrs--sanitize-paste-text text)))
        (cond
         ((bound-and-true-p vtermrs--server-mode)
          (when vtermrs-scroll-to-bottom-on-input
            (vtermrs--scroll-to-bottom))
          (if (bound-and-true-p vtermrs--server-bracketed-paste)
              (vtermrs--server-send-input (concat "\e[200~" safe-text "\e[201~"))
            (vtermrs--server-send-input safe-text)))
         (vtermrs--term
          (vtermrs--send-paste safe-text)))))))

(defun vtermrs-xterm-paste (event)
  "Send the text of xterm-paste EVENT, pasted into the host terminal."
  (interactive "e")
  (when (stringp (nth 1 event))
    (vtermrs-send-string (nth 1 event) t)))

(defun vtermrs-yank-pop ()
  "Paste an earlier kill into the terminal.
A terminal cannot take back text it already received, so unlike `yank-pop'
this adds the chosen kill instead of replacing the last paste."
  (interactive)
  (vtermrs-send-string (if (fboundp 'read-from-kill-ring)
                           (read-from-kill-ring "Paste from kill-ring: ")
                         (current-kill 1))
                       t))

(defvar vtermrs-copy-mode-map
  (let ((map (make-sparse-keymap)))
    (define-key map (kbd "C-c C-t") #'vtermrs-copy-mode)
    (define-key map (kbd "C-c C-n") #'vtermrs-next-prompt)
    (define-key map (kbd "C-c C-p") #'vtermrs-previous-prompt)
    (define-key map (kbd "C-c C-b") #'vtermrs-switch-buffer)
    (define-key map (kbd "C-c >") #'vtermrs-next-buffer)
    (define-key map (kbd "C-c <") #'vtermrs-previous-buffer)
    (define-key map (kbd "RET") #'vtermrs-copy-mode-done)
    (define-key map [return] #'vtermrs-copy-mode-done)
    (define-key map (kbd "q") #'vtermrs-copy-mode)
    map)
  "Keymap for `vtermrs-copy-mode'.")

;;;###autoload
(define-minor-mode vtermrs-copy-mode
  "Toggle `vtermrs-copy-mode' to freeze terminal output for navigation and copying."
  :lighter " VTermRS-Copy"
  :keymap vtermrs-copy-mode-map
  (cond
   ((or vtermrs--term vtermrs--server-mode (derived-mode-p 'vtermrs-mode))
    (vtermrs--set-copy-mode))
   (vtermrs-copy-mode
    (setq vtermrs-copy-mode nil)
    (user-error "This buffer has no terminal"))))

(defun vtermrs--set-copy-mode ()
  "Freeze or release the terminal, as the variable `vtermrs-copy-mode' says."
  (vtermrs--sync-any-event-tracking)
  (if vtermrs-copy-mode
      (progn
        (setq-local cursor-type (or vtermrs--cursor-shape 'box))
        (use-local-map vtermrs-copy-mode-map))
    (use-local-map vtermrs-mode-map)
    (setq-local cursor-type (if vtermrs--cursor-visible vtermrs--cursor-shape nil))
    (vtermrs--scroll-to-bottom)
    ;; When exiting copy-mode on an idle terminal (no new output during copy-mode),
    ;; restore point directly to the last known live cursor position instead of
    ;; leaving it parked at `(point-max)`.
    (when (and vtermrs--cursor-visible
               (integerp vtermrs--last-cursor-point)
               (>= vtermrs--last-cursor-point (point-min))
               (<= vtermrs--last-cursor-point (point-max)))
      (let ((following (cl-remove-if-not #'vtermrs--window-at-bottom-p
                                         (get-buffer-window-list (current-buffer) nil t))))
        (goto-char vtermrs--last-cursor-point)
        (vtermrs--sync-windows-to-cursor vtermrs--last-cursor-point t (or following 'none))))
    (cond
     ((and vtermrs--server-mode (buffer-live-p (current-buffer)))
      (when-let* ((frame (pop vtermrs--server-deferred-frames)))
        (vtermrs--server-render-frame frame nil t))
      (vtermrs--server-request-history)
      (vtermrs--server-finish-exit))
     ((and vtermrs--exit-event (buffer-live-p (current-buffer)))
      (vtermrs--finish-exit vtermrs--exit-event))
     ((and vtermrs--term (buffer-live-p (current-buffer)))
      (setq vtermrs--render-pending t)
      (vtermrs--do-render)
      (vtermrs--fit-to-windows)))))

(defun vtermrs--server-wrapped-lines (beg end)
  "Return the lines from BEG to END that the terminal wrapped in server mode.
Each is (LINE . SPACES), where SPACES of its last spaces belong to the text."
  (save-restriction
    (widen)
    (let ((pos beg) (line (line-number-at-pos beg)) (lines nil) mark)
      ;; Each mark is on the newline that ends a line.
      (while (setq mark (text-property-not-all pos end 'vtermrs-wrapped nil))
        (setq line (+ line (count-lines pos (1+ mark))))
        (push (cons (1- line) (get-text-property mark 'vtermrs-wrapped)) lines)
        (setq pos (1+ mark)))
      (nreverse lines))))

(defun vtermrs--server-mark-wrapped (start wraps)
  "Mark the ends of the rows in WRAPS, counted from the line at START.
Each element of WRAPS is (ROW SPACES)."
  (dolist (wrap (append wraps nil))
    (pcase-let ((`(,row ,spaces) (append wrap nil)))
      (goto-char start)
      (forward-line row)
      (end-of-line)
      (unless (eobp)
        (put-text-property (point) (1+ (point)) 'vtermrs-wrapped spaces)))))

(defun vtermrs--server-mark-prompts (start prompts)
  "Mark the rows in PROMPTS, counted from the line at START.
Each element of PROMPTS is (ROW COLUMN), the place where a prompt ends."
  (dolist (prompt (append prompts nil))
    (pcase-let ((`(,row ,col) (append prompt nil)))
      (goto-char start)
      (when (and (zerop (forward-line row)) (not (eobp)))
        (put-text-property (point) (1+ (point)) 'vtermrs-prompt col)))))

(defun vtermrs--note-line-origin ()
  "Note where the lines of the terminal are in the buffer, just redrawn."
  (when (and (user-ptrp vtermrs--term) (fboundp 'vtermrs--line-origin))
    (setq vtermrs--line-origin (vtermrs--line-origin vtermrs--term))))

(defun vtermrs--prompt-positions ()
  "Return the positions where the prompts of the shell end, in ascending order."
  (save-excursion
    (save-restriction
      (widen)
      (goto-char (point-min))
      (let ((positions nil))
        (if vtermrs--server-mode
            (let ((pos (point-min)))
              (while (setq pos (text-property-not-all pos (point-max) 'vtermrs-prompt nil))
                (goto-char pos)
                (move-to-column (get-text-property pos 'vtermrs-prompt))
                (push (point) positions)
                (setq pos (1+ pos))))
          (when (and vtermrs--line-origin vtermrs--term)
            (let ((line 1))
              (pcase-dolist (`(,number . ,col) (vtermrs--prompts vtermrs--term))
                (let ((prompt-line (+ vtermrs--line-origin number)))
                  ;; Its text may have left the buffer, or not be there yet.
                  (when (and (>= prompt-line line)
                             (zerop (forward-line (- prompt-line line))))
                    (move-to-column col)
                    (push (point) positions)
                    (setq line prompt-line)))))))
        (nreverse positions)))))

(defun vtermrs-next-prompt (&optional n)
  "Move to the end of the Nth prompt of the shell after this line.
The shell has to mark its prompts, with OSC 133 or like for vterm."
  (interactive "p")
  (let* ((n (or n 1))
         (positions (or (vtermrs--prompt-positions)
                        (user-error "The shell marked no prompt here")))
         (pos (if (> n 0)
                  (nth (1- n) (cl-remove-if (lambda (pos) (<= pos (line-end-position)))
                                            positions))
                (nth (- -1 n) (cl-remove-if (lambda (pos) (>= pos (line-beginning-position)))
                                            (reverse positions))))))
    (goto-char (or pos (user-error "No %s prompt" (if (> n 0) "next" "previous"))))))

(defun vtermrs-previous-prompt (&optional n)
  "Move to the end of the Nth prompt of the shell before this line."
  (interactive "p")
  (vtermrs-next-prompt (- (or n 1))))

(defun vtermrs--filter-buffer-substring (beg end &optional delete)
  "Return the text from BEG to END with lines that the terminal wrapped joined.
DELETE is as in `buffer-substring--filter'."
  (let ((text (vtermrs--join-wrapped-lines beg end delete)))
    (when (text-property-not-all 0 (length text) 'vtermrs-placeholder nil text)
      (setq text (vtermrs--without-placeholders text)))
    ;; These are for the display in this buffer.
    (remove-list-of-text-properties 0 (length text) '(display fontified) text)
    text))

(defun vtermrs--without-placeholders (text)
  "Return TEXT with spaces for the cells that show images."
  (with-temp-buffer
    (insert text)
    (let ((pos (point-min)) end)
      (while (setq pos (text-property-not-all pos (point-max) 'vtermrs-placeholder nil))
        (setq end (next-single-property-change pos 'vtermrs-placeholder nil (point-max)))
        (let ((cells (make-string (string-width (buffer-substring-no-properties pos end)) ?\s)))
          (delete-region pos end)
          (goto-char pos)
          (insert cells)
          (setq pos (point)))))
    (buffer-string)))

(defun vtermrs--join-wrapped-lines (beg end delete)
  "Do the work of `vtermrs--filter-buffer-substring' for BEG, END and DELETE."
  (let* ((min (min beg end))
         (max (max beg end))
         (line (line-number-at-pos min t))
         (wrapped (cond (delete nil)
                        (vtermrs--server-mode (vtermrs--server-wrapped-lines min max))
                        ((and (user-ptrp vtermrs--term) (fboundp 'vtermrs--wrapped-lines))
                         (vtermrs--wrapped-lines vtermrs--term line
                                                 (line-number-at-pos max t)))))
         (parts nil))
    (if (not wrapped)
        (buffer-substring--filter beg end delete)
      (save-excursion
        (goto-char min)
        (pcase-dolist (`(,next . ,spaces) wrapped)
          (let* ((from (point))
                 (eol (progn (forward-line (- next line)) (line-end-position))))
            (if (>= eol max)
                (goto-char from)
              ;; The buffer may hold more or fewer of the row's last spaces.
              (skip-chars-forward "^\n")
              (skip-chars-backward " " from)
              (push (buffer-substring--filter from (point)) parts)
              (push (make-string (min spaces (- (+ eol spaces) from)) ?\s) parts)
              (goto-char (1+ eol))
              (setq line (1+ next)))))
        (push (buffer-substring--filter (point) max) parts)
        (apply #'concat (nreverse parts))))))

(defun vtermrs-copy-mode-done (arg)
  "Copy active region (if any) and exit `vtermrs-copy-mode'.
With prefix ARG, keep the region without copying."
  (interactive "P")
  (when (and (use-region-p) (not arg))
    (kill-ring-save (region-beginning) (region-end)))
  (deactivate-mark)
  (vtermrs-copy-mode -1))

(defvar vtermrs--entering-server-mode nil
  "Dynamically bound non-nil when entering `vtermrs-mode' for pure-Elisp server/TRAMP mode.")

(define-derived-mode vtermrs-mode fundamental-mode "VTermRS"
  "Major mode for vtermrs terminal emulator.
This is no command, as it starts no shell: use `vtermrs'."
  :group 'vtermrs
  :interactive nil
  (unless vtermrs--entering-server-mode
    (vtermrs--load-module))
  (vtermrs--sync-theme-palette)
  (vtermrs--note-theme-scheme)
  (font-lock-mode -1)
  (buffer-disable-undo)
  (setq buffer-read-only t)
  (setq-local scroll-conservatively 101)
  (setq-local filter-buffer-substring-function #'vtermrs--filter-buffer-substring)
  (setq-local bookmark-make-record-function #'vtermrs--bookmark-make-record)
  (add-hook 'window-buffer-change-functions #'vtermrs--render-when-shown nil t)
  (add-hook 'display-line-numbers-mode-hook #'vtermrs--fit-to-windows nil t)
  (add-hook 'pre-redisplay-functions #'vtermrs--note-font nil t)
  ;; Emacs 29 leaves out this width when it looks for the text under the mouse.
  (when (and vtermrs-align-wide-characters (>= emacs-major-version 30))
    (jit-lock-register #'vtermrs--align-wide-text))
  (setq-local scroll-margin 0)
  (setq-local hscroll-margin 0)
  (setq-local hscroll-step 1)
  (setq-local truncate-lines t)
  ;; Keep terminal grid strictly left-aligned for Arabic/Hebrew RTL lines and
  ;; prevent BiDi Paired Brackets Algorithm from mirroring TUI box brackets.
  (setq-local bidi-paragraph-direction 'left-to-right)
  (setq-local vtermrs--kitty-images (make-hash-table :test 'equal))
  (setq-local bidi-inhibit-bpa t)
  ;; Disable automatic fontification
  (setq-local font-lock-defaults '(nil t))
  ;; Set display table to show space instead of $ for truncated lines
  (let ((display-table (or buffer-display-table (make-display-table))))
    (set-display-table-slot display-table 'truncation 32)
    (setq buffer-display-table display-table))
  ;; Session management: mode-line indicator
  (setq mode-line-process '(:eval (vtermrs--mode-line-indicator)))
  ;; Virtual scrollback
  (vtermrs--setup-virtual-scrollback)
  ;; Cleanup hooks
  (add-hook 'kill-buffer-query-functions #'vtermrs--query-kill-buffer nil t)
  (add-hook 'kill-buffer-hook #'vtermrs--cleanup nil t)
  (add-hook 'change-major-mode-hook #'vtermrs--cleanup nil t))

;;; ============================================================
;;; Session Management Functions
;;; ============================================================

(defvar-local vtermrs--osc133-seen nil
  "Which OSC 133 shell integration marks this buffer has seen.
nil for none, `prompt' for prompt marks only, t once a command was marked.")

(defun vtermrs--process-running-p ()
  "Check if the shell process is actively running a command.
Uses OSC 133 shell integration when observed; otherwise conservatively
treats a live terminal process as active so quiet long-running commands
are not killed without confirmation."
  (when (or (and vtermrs--process (process-live-p vtermrs--process))
            (and vtermrs--server-mode
                 vtermrs--server-process
                 (process-live-p vtermrs--server-process)))
    (pcase vtermrs--osc133-seen
      ('nil t)
      ('prompt (if vtermrs--server-mode
                   t
                 (condition-case nil
                     (and (process-running-child-p vtermrs--process) t)
                   (error t))))
      (_ (not (null vtermrs--command-start-marker))))))

(declare-function bookmark-prop-get "bookmark" (bookmark-name-or-record prop))

(defun vtermrs--bookmark-make-record ()
  "Return a bookmark for this terminal: its directory and the name of the buffer."
  `(nil (handler . vtermrs-bookmark-handler)
        (thisdir . ,default-directory)
        (buf-name . ,(buffer-name))
        (defaults . nil)))

;;;###autoload
(defun vtermrs-bookmark-handler (bookmark)
  "Go to the terminal of BOOKMARK, or create one in its directory."
  (require 'bookmark)
  (let* ((directory (bookmark-prop-get bookmark 'thisdir))
         (name (bookmark-prop-get bookmark 'buf-name))
         (buffer (get-buffer name)))
    (if (and buffer (with-current-buffer buffer (derived-mode-p 'vtermrs-mode)))
        (set-buffer buffer)
      (unless (or (file-remote-p directory) (file-directory-p directory))
        (user-error "There is no directory %s any more" directory))
      (let* ((default-directory directory)
             (vtermrs-auto-reattach nil)
             (new (vtermrs)))
        (set-buffer new)
        (rename-buffer name t)))))

(defun vtermrs--update-activity-time ()
  "Update last activity timestamp."
  (setq vtermrs--last-activity-time (float-time)))

(defun vtermrs--query-kill-buffer ()
  "Query user before killing buffer with running process.
Returns t to proceed with kill, nil to abort."
  (if (or (buffer-base-buffer)
          (not vtermrs-confirm-kill-processes)
          (not (vtermrs--process-running-p)))
      t  ; No question wanted, or no running process
    (if (and vtermrs-enable-session-management
             (bound-and-true-p vtermrs--server-mode))
        ;; Server mode: closing buffer detaches while session keeps running
        (yes-or-no-p
         (format "Process running in %s. Detach session (keeps running)? "
                 (buffer-name)))
      ;; Direct mode: killing buffer terminates the local PTY process
      (yes-or-no-p
       (format "Process running in %s. Kill anyway? "
               (buffer-name))))))

(defun vtermrs--query-kill-emacs ()
  "Query before exiting Emacs if vtermrs processes are running.
Returns t to proceed, nil to abort exit."
  (let ((running-buffers
         (cl-remove-if-not
          (lambda (buf)
            (with-current-buffer buf
              (and (derived-mode-p 'vtermrs-mode)
                   (vtermrs--process-running-p))))
          (buffer-list))))
    
    (cond
     ((null running-buffers)
      t) ; No running processes
     ((not vtermrs-confirm-kill-processes)
      t) ; Confirmation disabled by user
     (t
      (let ((direct-count
             (cl-count-if
              (lambda (buf)
                (with-current-buffer buf
                  (not (bound-and-true-p vtermrs--server-mode))))
              running-buffers)))
        (if (and vtermrs-enable-session-management (= direct-count 0))
            ;; All running buffers are server-backed: safe to detach
            (yes-or-no-p
             (format "%d vtermrs session(s) running. Detach and exit? "
                     (length running-buffers)))
          ;; At least one Direct-mode buffer will be terminated on exit
          (yes-or-no-p
           (format "%d vtermrs process(es) running (%d local will be killed). Kill and exit? "
                   (length running-buffers) direct-count))))))))

(defun vtermrs--mode-line-indicator ()
  "Return mode-line indicator for session status."
  (cond
   (vtermrs--server-ended
    (propertize (format " [session:%s]" vtermrs--server-ended) 'face 'error))

   ((and vtermrs-enable-session-management vtermrs--session-id)
    (if (vtermrs--process-running-p)
        (propertize " [session:running]" 'face 'success)
      (propertize " [session:idle]" 'face 'warning)))
   
   ((vtermrs--process-running-p)
    (propertize " [running]" 'face 'success))
   
   (t "")))

(defun vtermrs--default-buffer-name (session-info)
  "Generate default buffer name from SESSION-INFO.
SESSION-INFO is a plist with :shell, :cwd, :title."
  (let ((title (plist-get session-info :title))
        (cwd (plist-get session-info :cwd))
        (shell (plist-get session-info :shell)))
    (cond
     ((equal title "") "*vtermrs*")
     (title (format "*vtermrs: %s*" title))
     (cwd (format "*vtermrs:%s*" (file-name-nondirectory
                                  (directory-file-name cwd))))
     (t (format "*vtermrs:%s*" (file-name-nondirectory shell))))))

(defvar-local vtermrs--title nil
  "Latest terminal title received via OSC 0/2.")

(defvar-local vtermrs--keep-buffer-name nil
  "Non-nil when the caller named this buffer, so titles must not rename it.")

(defun vtermrs--update-buffer-name ()
  "Update buffer name with `vtermrs-buffer-name-function'."
  (unless vtermrs--keep-buffer-name
    (let* ((title vtermrs--title)
           (new-name (funcall vtermrs-buffer-name-function
                              (list :title title
                                    :cwd default-directory
                                    :shell vtermrs-shell))))
      (when (and new-name (not (string= (buffer-name) new-name)))
        (rename-buffer new-name t)))))

;;; ============================================================
;;; Session Backend Detection
;;; ============================================================

(defun vtermrs--detect-session-backend ()
  "Detect available session management backend.
Returns one of: `server', `tmux', `zellij', or `none'."
  (cond
   ((and (eq vtermrs-session-backend 'server)
         (vtermrs--session-server-running-p))
    'server)
   ((and (eq vtermrs-session-backend 'tmux)
         (executable-find "tmux"))
    'tmux)
   ((and (eq vtermrs-session-backend 'zellij)
         (executable-find "zellij"))
    'zellij)
   ((eq vtermrs-session-backend 'auto)
    (cond
     ((vtermrs--session-server-running-p) 'server)
     ((executable-find "tmux") 'tmux)
     ((executable-find "zellij") 'zellij)
     (t 'none)))
   (t 'none)))

(defun vtermrs--get-session-backend ()
  "Get current session backend.
Returns the backend symbol or nil if session management is disabled."
  (when vtermrs-enable-session-management
    (vtermrs--detect-session-backend)))

;;; ============================================================
;;; TRAMP Integration
;;; ============================================================

(defun vtermrs--tramp-remote-p ()
  "Check if `default-directory' is a TRAMP remote path."
  (and vtermrs-tramp-enable
       (file-remote-p default-directory)))

(defun vtermrs--tramp-get-host ()
  "Get the remote host from `default-directory'.
Returns nil if not a TRAMP path."
  (when (vtermrs--tramp-remote-p)
    (let ((vec (tramp-dissect-file-name default-directory)))
      (tramp-file-name-host vec))))

(defun vtermrs--tramp-get-user ()
  "Get the remote user from `default-directory'.
Returns nil if not a TRAMP path or no user specified."
  (when (vtermrs--tramp-remote-p)
    (let ((vec (tramp-dissect-file-name default-directory)))
      (tramp-file-name-user vec))))

(defun vtermrs--tramp-get-method ()
  "Get the TRAMP method from `default-directory'.
Returns nil if not a TRAMP path."
  (when (vtermrs--tramp-remote-p)
    (let ((vec (tramp-dissect-file-name default-directory)))
      (tramp-file-name-method vec))))

(defvar vtermrs--tramp-tunnel-sockets nil
  "The sockets that are local ends of tunnels.")

(defun vtermrs--tramp-make-tunnel-socket ()
  "Return a name for the local end of a tunnel, in a new private directory.
On Windows return a port, which every local user can connect to."
  (if (eq system-type 'windows-nt)
      (vtermrs--tramp-find-free-port)
    ;; Names of sockets are short, 103 bytes at most on macOS.
    (let* ((temporary-file-directory (if (> (string-bytes temporary-file-directory) 70)
                                         "/tmp/"
                                       temporary-file-directory))
           (local (expand-file-name "server" (make-temp-file "vtermrs-" t))))
      (push local vtermrs--tramp-tunnel-sockets)
      (add-hook 'kill-emacs-hook #'vtermrs--tramp-delete-tunnel-sockets)
      local)))

(defun vtermrs--tramp-delete-tunnel-socket (local)
  "Delete LOCAL, from `vtermrs--tramp-make-tunnel-socket', with its directory."
  (when (stringp local)
    (setq vtermrs--tramp-tunnel-sockets (delete local vtermrs--tramp-tunnel-sockets))
    (ignore-errors (delete-directory (file-name-directory local) t))))

(defun vtermrs--tramp-delete-tunnel-sockets ()
  "Delete the local ends of all tunnels, as Emacs ends."
  (mapc #'vtermrs--tramp-delete-tunnel-socket vtermrs--tramp-tunnel-sockets))

(defun vtermrs--tramp-make-client (local &rest args)
  "Connect to LOCAL, the local end of a tunnel.
ARGS are more arguments for `make-network-process'."
  (apply #'make-network-process
         (append (if (stringp local)
                     (list :family 'local :service local)
                   (list :family 'ipv4 :host "127.0.0.1" :service local))
                 args)))

(defun vtermrs--tramp-find-free-port ()
  "Find a free local port for SSH tunnel."
  (let ((min-port (car vtermrs-tramp-tunnel-port-range))
        (max-port (cdr vtermrs-tramp-tunnel-port-range)))
    (cl-loop for port from min-port to max-port
             when (condition-case nil
                      (let ((proc (make-network-process
                                   :name "vtermrs-port-test"
                                   :host "127.0.0.1"
                                   :service port
                                   :server t
                                   :family 'ipv4)))
                        (delete-process proc)
                        t)
                    (error nil))
             return port)))

(defun vtermrs--non-empty-string (s)
  "Return S when it is a non-empty string, otherwise nil."
  (and (stringp s) (> (length s) 0) s))

(defun vtermrs--tramp-remote-socket-path ()
  "Get the vtermrs socket path on the remote host.
Matches Rust `get_socket_path()`: respects remote `VTERMRS_SOCKET', then
`VTERMRS_SOCKET_DIR', defaulting to `/tmp/vtermrs-<remote-user>.sock'."
  (let ((user (or (vtermrs--tramp-get-user)
                  (vtermrs--non-empty-string (getenv "USER"))
                  "unknown")))
    (if (vtermrs--tramp-remote-p)
        (let* ((default-directory (file-remote-p default-directory))
               (out (shell-command-to-string
                     "printf '%s\\n%s\\n%s\\n' \"${VTERMRS_SOCKET:-}\" \"${VTERMRS_SOCKET_DIR:-}\" \"$(whoami)\""))
               (lines (split-string out "\n"))
               (remote-sock (vtermrs--non-empty-string (string-trim (or (nth 0 lines) ""))))
               (remote-dir (vtermrs--non-empty-string (string-trim (or (nth 1 lines) ""))))
               (remote-user (or (vtermrs--non-empty-string (string-trim (or (nth 2 lines) "")))
                                user)))
          (or remote-sock
              (format "%s/vtermrs-%s.sock"
                      (directory-file-name (or remote-dir "/tmp"))
                      remote-user)))
      (format "/tmp/vtermrs-%s.sock" user))))

(defun vtermrs--tramp-ssh-args ()
  "Return the arguments with which ssh reaches the host of `default-directory'.
Return nil if TRAMP does not use ssh for all of the way, as for a container: its
name could be that of another host."
  (when (vtermrs--tramp-remote-p)
    (require 'tramp-sh)
    ;; The name of a directory alone does not tell the hops, as buffers get one
    ;; without them.  TRAMP refuses some ways itself.
    (let ((way (ignore-errors
                 (tramp-compute-multi-hops (tramp-dissect-file-name default-directory)))))
      (when (and way
                 (cl-every (lambda (vec)
                             (member (tramp-file-name-method vec)
                                     '("ssh" "sshx" "scp" "scpx" "rsync" "sshfs")))
                           way))
        (let ((host (lambda (vec &optional hop)
                      (let ((user (tramp-file-name-user vec))
                            (name (tramp-file-name-host vec)))
                        (concat user (and user "@")
                                ;; The port of a hop is in the same argument.
                                (if (and hop (string-match-p ":" name))
                                    (format "[%s]" name)
                                  name)))))
              (hops (butlast way))
              (vec (car (last way))))
          (append (and hops
                       (list "-J" (mapconcat
                                   (lambda (hop)
                                     (concat (funcall host hop t)
                                             (and (tramp-file-name-port hop)
                                                  (format ":%s" (tramp-file-name-port hop)))))
                                   hops ",")))
                  (and (tramp-file-name-port vec)
                       (list "-p" (format "%s" (tramp-file-name-port vec))))
                  (list (funcall host vec))))))))

(defun vtermrs--tramp-check-remote-server ()
  "Check if vtermrs server is running on the remote host, and ssh leads there.
Returns t if the server socket exists on the remote host and belongs to the
user there, as in `vtermrs--own-socket-p'."
  (when (vtermrs--tramp-ssh-args)
    (let ((socket (shell-quote-argument (vtermrs--tramp-remote-socket-path)))
          (default-directory (file-remote-p default-directory)))
      (string-match-p
       "vtermrs-own"
       (shell-command-to-string
        ;; find looks at a link itself, and test -O at what it leads to.
        (format "test -O %s && test -n \"$(find %s -prune -user \"$(id -u)\")\" && echo vtermrs-own"
                socket socket))))))

(defun vtermrs--tramp-start-tunnel (&optional return-handle)
  "Start SSH tunnel to remote vtermrs server.
When RETURN-HANDLE is non-nil, return (LOCAL-PORT . PROC) without mutating
buffer-local tunnel variables in the caller buffer (R14-H03).
Otherwise store them in the current buffer and return LOCAL-PORT."
  (let ((ssh-target (vtermrs--tramp-ssh-args)))
    (when ssh-target
      (let* ((remote-socket (vtermrs--tramp-remote-socket-path))
             (local-port (vtermrs--tramp-make-tunnel-socket)))
        (when local-port
          (let* ((ssh-args (append (butlast ssh-target)
                                   (list "-N" "-L" (format "%s:%s" local-port remote-socket) "--")
                                   (last ssh-target)))
                 (proc (condition-case err
                           (apply #'start-process "vtermrs-ssh-tunnel" nil "ssh" ssh-args)
                         (error
                          (vtermrs--tramp-delete-tunnel-socket local-port)
                          (signal (car err) (cdr err))))))
            (when (processp proc)
              (set-process-sentinel proc (lambda (proc _event)
                                           (unless (process-live-p proc)
                                             (vtermrs--tramp-delete-tunnel-socket local-port)))))
            (when (process-live-p proc)
              (set-process-query-on-exit-flag proc nil)
              ;; Poll local forwarded port readiness instead of fixed sleep (M24).
              ;; Clean up the ssh child process via `unwind-protect' if interrupted (C-g).
              (let ((deadline (+ (float-time) 3.0))
                    (ready nil)
                    (success nil))
                (unwind-protect
                    (progn
                      (while (and (not ready)
                                  (process-live-p proc)
                                  (< (float-time) deadline))
                        (let ((probe (ignore-errors
                                       (vtermrs--tramp-make-client
                                        local-port
                                        :name "vtermrs-ssh-tunnel-probe"
                                        :buffer nil
                                        :nowait nil))))
                          (if probe
                              (progn
                                (delete-process probe)
                                (setq ready t))
                            (sleep-for 0.05))))
                      (when (and ready (process-live-p proc))
                        (setq success t)
                        (if return-handle
                            (cons local-port proc)
                          (setq vtermrs--tramp-tunnel-process proc)
                          (setq vtermrs--tramp-tunnel-port local-port)
                          local-port)))
                  (unless success
                    (when (process-live-p proc)
                      (ignore-errors (delete-process proc)))))))))))))

(defun vtermrs--tramp-stop-tunnel ()
  "Stop the SSH tunnel for remote vtermrs server."
  (when (and vtermrs--tramp-tunnel-process
             (process-live-p vtermrs--tramp-tunnel-process))
    (delete-process vtermrs--tramp-tunnel-process))
  (setq vtermrs--tramp-tunnel-process nil)
  (setq vtermrs--tramp-tunnel-port nil))

(defun vtermrs--tramp-tunnel-socket-path ()
  "Get the local socket path for the SSH tunnel.
On Windows this is localhost:port."
  (if (integerp vtermrs--tramp-tunnel-port)
      (format "127.0.0.1:%d" vtermrs--tramp-tunnel-port)
    vtermrs--tramp-tunnel-port))

(defun vtermrs--tramp-server-send-message (message)
  "Send MESSAGE to remote vtermrs server via SSH tunnel.
Returns parsed JSON response or nil on error."
  (let ((port vtermrs--tramp-tunnel-port))
    (unless port
      (error "SSH tunnel not established"))
    (with-temp-buffer
      (let ((proc (vtermrs--tramp-make-client
                   port
                   :name "vtermrs-tramp-client"
                   :buffer (current-buffer)
                   :coding 'utf-8-unix
                   :sentinel #'ignore)))
        (unwind-protect
            (let ((deadline (+ (float-time) 5.0)))
              (process-send-string proc (concat (json-encode message) "\n"))
              (while (and (process-live-p proc)
                          (< (float-time) deadline)
                          (save-excursion
                            (goto-char (point-min))
                            (not (search-forward "\n" nil t))))
                (accept-process-output proc 0.1 nil 1))
              (goto-char (point-min))
              (when (> (buffer-size) 0)
                (condition-case nil
                    (let ((json-object-type 'alist)
                          (json-array-type 'list)
                          (json-key-type 'symbol))
                      (json-read))
                  (error nil))))
          (when (process-live-p proc)
            (delete-process proc)))))))

;;; ============================================================
;;; tmux Integration
;;; ============================================================

(defvar-local vtermrs--attached-session nil
  "Name of the session of tmux or Zellij this terminal attached to last.")

(defun vtermrs--tmux-running-p ()
  "Check if tmux is available."
  (executable-find "tmux"))

(defun vtermrs--tmux (&rest args)
  "Run tmux with ARGS and return what it prints, or nil if it fails."
  (let ((environment process-environment)
        (path exec-path))
    (with-temp-buffer
      ;; The buffer of the caller can have its own ones.
      (let ((process-environment environment)
            (exec-path path)
            (coding-system-for-read 'utf-8-unix)
            (coding-system-for-write 'utf-8-unix))
        ;; Without "-u", names are cut down to ASCII in some locales.
        (when (eq 0 (condition-case nil
                        (apply #'process-file "tmux" nil '(t nil) nil "-u" args)
                      (file-error nil)))
          (buffer-string))))))

(defun vtermrs--tmux-list-sessions ()
  "List tmux sessions.
Returns a list of plists with session information."
  (when (vtermrs--tmux-running-p)
    (let* ((output (vtermrs--tmux "list-sessions" "-F" "#{session_id}|#{session_attached}|#{session_created}|#{session_last_attached}|#{session_name}\t#{session_path}"))
           (lines (split-string (or output "") "\n" t)))
      (delq
       nil
       (mapcar
        (lambda (line)
          ;; The name is the one before the tab, as it can have a "|" in it, and
          ;; the directory behind it can have one too.
          (when (string-match "\\`\\([^|]*\\)|\\([^|]*\\)|\\([^|]*\\)|\\([^|]*\\)|\\([^\t]*\\)\t\\(.*\\)\\'" line)
            (let ((name (match-string 5 line))
                  (created (match-string 3 line))
                  (last-attached (match-string 4 line))
                  (cwd (match-string 6 line)))
              (list :id name
                    :tmux-id (match-string 1 line)
                    :shell "tmux"
                    :cwd (if (string-empty-p cwd)
                            ""
                          (file-name-as-directory cwd))
                    :title name
                    :alive t
                    :attached-clients (string-to-number (match-string 2 line))
                    :created created
                    :last-attached (if (string-empty-p last-attached)
                                       created
                                     last-attached)))))
        lines)))))

(defvar vtermrs--session-name-counter 0
  "Monotonic counter for generating unique tmux/Zellij session names.")

(defun vtermrs--tmux-session-name ()
  "Generate unique tmux session name."
  (setq vtermrs--session-name-counter (1+ vtermrs--session-name-counter))
  (format "%s-%d-%d" vtermrs-tmux-session-prefix (emacs-pid) vtermrs--session-name-counter))

(defun vtermrs--tmux-create-session (session-name)
  "Create a new tmux session with SESSION-NAME.
Return the name that tmux gave it, as it can change some characters,
or nil if there is no new session."
  (let ((output (vtermrs--tmux "new-session" "-d" "-P" "-F" "#{session_name}"
                               "-s" session-name)))
    (and output (string-remove-suffix "\n" output))))

(defun vtermrs--tmux-target (session-name)
  "Return what means SESSION-NAME for tmux, and no longer name.
Return nil if it is known that there is no such session."
  (if (string-match-p "[.:]\\|\\`\\$" session-name)
      ;; tmux reads such a name as one of a window, a pane or an id.
      (plist-get (cl-find session-name (vtermrs--tmux-list-sessions)
                          :key (lambda (session) (plist-get session :id))
                          :test #'equal)
                 :tmux-id)
    (concat "=" session-name)))

(defun vtermrs--tmux-attach-session (session-name)
  "Attach to tmux session SESSION-NAME in current vtermrs buffer."
  (when vtermrs--process
    (let ((target (or (vtermrs--tmux-target session-name)
                      (error "No tmux session is named %s" session-name))))
      (setq-local vtermrs--attached-session session-name)
      (vtermrs-send-string (format "tmux attach-session -t %s\n"
                                   (shell-quote-argument target))))))

(defun vtermrs--tmux-kill-session (session-name)
  "Kill tmux session SESSION-NAME. Returns non-nil on success."
  (let ((target (vtermrs--tmux-target session-name)))
    (and target (vtermrs--tmux "kill-session" "-t" target) t)))

(defun vtermrs--tmux-has-session-p (session-name)
  "Check if tmux session SESSION-NAME exists."
  (let ((target (vtermrs--tmux-target session-name)))
    (and target (vtermrs--tmux "has-session" "-t" target) t)))

;;; ============================================================
;;; Zellij Integration
;;; ============================================================

(defun vtermrs--zellij-running-p ()
  "Check if Zellij is available."
  (executable-find "zellij"))

(defun vtermrs--zellij-list-sessions ()
  "List Zellij sessions.
Returns a list of plists with session information."
  (when (vtermrs--zellij-running-p)
    (let* ((output (shell-command-to-string
                    ;; Zellij before 0.39 has no such option, and no colors.
                    (concat "zellij list-sessions --no-formatting 2>/dev/null"
                            " || zellij list-sessions 2>/dev/null")))
           (lines (split-string output "\n" t)))
      (cl-remove-if-not
       #'identity
       (mapcar
        (lambda (line)
          (when (or (string-match "\\`\\([^ ].*?\\) \\[Created" line)
                    (string-match "\\`\\([^ ]+\\)" line))
            (let ((name (match-string 1 line)))
              (list :id name
                    :shell "zellij"
                    :cwd ""
                    :title name
                    :alive (not (string-match-p "(EXITED" line (match-end 0)))
                    :attached-clients 0))))
        lines)))))

(defun vtermrs--zellij-session-name ()
  "Generate unique Zellij session name."
  (setq vtermrs--session-name-counter (1+ vtermrs--session-name-counter))
  (format "%s-%d-%d" vtermrs-zellij-session-prefix (emacs-pid) vtermrs--session-name-counter))

(defun vtermrs--zellij-create-session (_session-name)
  "Mark Zellij session for creation on attach (`zellij attach --create') inside a live PTY."
  t)

(defun vtermrs--zellij-attach-session (session-name)
  "Attach to or create Zellij session SESSION-NAME in current vtermrs buffer."
  (when vtermrs--process
    (setq-local vtermrs--attached-session session-name)
    (let ((cmd (format "zellij attach --create %s\n" (shell-quote-argument session-name))))
      (vtermrs-send-string cmd))))

(defun vtermrs--zellij-kill-session (session-name)
  "Kill Zellij session SESSION-NAME. Returns non-nil on success."
  (let* ((name (shell-quote-argument session-name))
         (listed-p (lambda ()
                     (cl-find session-name (vtermrs--zellij-list-sessions)
                              :key (lambda (session) (plist-get session :id))
                              :test #'equal)))
         (was-listed (funcall listed-p)))
    ;; Zellij before 0.39 has only kill-session.
    (or (= 0 (shell-command (format "zellij delete-session --force %s || zellij kill-session %s"
                                    name name)))
        ;; Zellij can end the session and fail to delete what it saved of it.
        (and was-listed (not (funcall listed-p))))))

;;; ============================================================
;;; vtermrs Server Communication

(defun vtermrs--session-socket-path ()
  "Get IPC socket/endpoint path for vtermrs server.
Matches Rust `get_socket_path()`: respects non-empty `VTERMRS_SOCKET', then
non-empty `VTERMRS_SOCKET_DIR', defaulting to `/tmp/vtermrs-<user>.sock' on Unix
or `<temp-dir>/vtermrs-<user>.sock' on Windows."
  (or (vtermrs--non-empty-string (getenv "VTERMRS_SOCKET"))
      (let ((username (or (vtermrs--non-empty-string (getenv "USER"))
                          (vtermrs--non-empty-string (getenv "USERNAME"))
                          "unknown"))
            (dir (or (vtermrs--non-empty-string (getenv "VTERMRS_SOCKET_DIR"))
                     (if (eq system-type 'windows-nt)
                         (or (vtermrs--non-empty-string (getenv "TEMP"))
                             (vtermrs--non-empty-string (getenv "TMP"))
                             temporary-file-directory)
                       "/tmp"))))
        (expand-file-name (format "vtermrs-%s.sock" username) dir))))

(defun vtermrs--own-socket-p (socket-path)
  "Return non-nil unless SOCKET-PATH belongs to another user.
Anyone can create it in /tmp, and would get what is typed.  The same is true
of a symbolic link to it, which its owner can change at any time."
  (or (eq system-type 'windows-nt)
      (let ((owner (lambda (file)
                     (file-attribute-user-id (file-attributes file 'integer)))))
        (and (memql (funcall owner socket-path) (list nil 0 (user-uid)))
             (memql (funcall owner (file-truename socket-path)) (list nil (user-uid)))))))

(defun vtermrs--make-local-server-process (name buffer socket-path &optional filter sentinel)
  "Create a network process connected to local vtermrs server at SOCKET-PATH.
On Unix, connects via a local Unix domain socket.
On Windows, reads the `host:port' loopback endpoint written into SOCKET-PATH."
  (if (eq system-type 'windows-nt)
      (let* ((raw (string-trim
                   (with-temp-buffer
                     (insert-file-contents socket-path)
                     (buffer-string))))
             (parts (split-string raw ":"))
             (host (car parts))
             (port (and (cadr parts) (string-to-number (cadr parts)))))
        (unless (and (stringp host) (not (string-empty-p host))
                     (integerp port) (> port 0))
          (error "Invalid vtermrs Windows server endpoint in %s: %S" socket-path raw))
        (apply #'make-network-process
               (append (list :name name
                             :buffer buffer
                             :family 'ipv4
                             :host host
                             :service port
                             :coding 'utf-8-unix)
                       (when filter (list :filter filter))
                       (when sentinel (list :sentinel sentinel)))))
    (unless (vtermrs--own-socket-p socket-path)
      (error "The vtermrs server at %s belongs to another user" socket-path))
    (apply #'make-network-process
           (append (list :name name
                         :buffer buffer
                         :family 'local
                         :service socket-path
                         :coding 'utf-8-unix)
                   (when filter (list :filter filter))
                   (when sentinel (list :sentinel sentinel))))))

(defun vtermrs--session-server-send-message (message)
  "Send MESSAGE to vtermrs server and return response.
MESSAGE should be a JSON-encodable alist.
Returns parsed JSON response or nil on error."
  (let ((socket-path (vtermrs--session-socket-path)))
    (unless (file-exists-p socket-path)
      (error "vtermrs server not running (socket not found: %s)" socket-path))
    
    (with-temp-buffer
      (let ((proc (vtermrs--make-local-server-process
                   "vtermrs-session-client"
                   (current-buffer)
                   socket-path
                   nil
                   #'ignore)))
        (unwind-protect
            (progn
              (process-send-string proc (concat (json-encode message) "\n"))
              (let ((deadline (+ (float-time) 5.0))
                    (done nil))
                (while (and (not done)
                            (< (float-time) deadline))
                  (goto-char (point-min))
                  (if (search-forward "\n" nil t)
                      (setq done t)
                    (if (process-live-p proc)
                        (accept-process-output proc 0.1 nil 1)
                      (setq done t)))))
              (goto-char (point-min))
              (when (> (buffer-size) 0)
                (condition-case nil
                    (let ((json-object-type 'alist)
                          (json-array-type 'list)
                          (json-key-type 'symbol))
                      (json-read))
                  (error nil))))
          (when (process-live-p proc)
            (delete-process proc)))))))

(defalias 'vtermrs--session-send 'vtermrs--session-server-send-message)

(defun vtermrs--session-server-running-p ()
  "Check if vtermrs server is running.
Returns t if the Unix socket exists and is not one of another user."
  (let ((socket-path (vtermrs--session-socket-path)))
    (and (file-exists-p socket-path)
         (vtermrs--own-socket-p socket-path))))

(defun vtermrs--session-server-list-sessions ()
  "List available sessions from vtermrs server."
  (condition-case err
      (let* ((response (vtermrs--session-server-send-message '((type . "List"))))
             (sessions (cdr (assoc 'sessions response))))
        (mapcar (lambda (session)
                  (list :id (or (cdr (assoc 'id session)) "")
                        :shell (or (cdr (assoc 'shell session)) "")
                        :cwd (or (cdr (assoc 'cwd session)) "")
                        :title (or (cdr (assoc 'title session))
                                   (cdr (assoc 'name session))
                                   "")
                        :attached-clients (or (cdr (assoc 'attached_clients session)) 0)
                        :last-attached (cdr (assoc 'last_attached session))
                        :alive (eq (cdr (assoc 'alive session)) t)
                        :command (cdr (assoc 'command session))
                        :exit-code (cdr (assoc 'exit_code session))
                        :started-at (cdr (assoc 'started_at session))
                        :ended-at (cdr (assoc 'ended_at session))
                        :log-file (cdr (assoc 'log_file session))))
                sessions))
    (error
     (message "vtermrs: Failed to list sessions: %s" (error-message-string err))
     nil)))

;; Alias for backward compatibility
(defalias 'vtermrs--session-list-sessions 'vtermrs--session-server-list-sessions)

(defun vtermrs--session-server-kill-session (session-id)
  "Kill session SESSION-ID on vtermrs server."
  (condition-case err
      (let ((response (vtermrs--session-server-send-message
                       `((type . "Kill")
                         (session_id . ,session-id)))))
        (if (equal (cdr (assoc 'type response)) "Ok")
            t
          (error "Server returned error: %s" (cdr (assoc 'message response)))))
    (error
     (message "vtermrs: Failed to kill session: %s" (error-message-string err))
     nil)))

(defun vtermrs--theme-rgb-triple (face attr fallback)
  "Return active Emacs theme color for FACE ATTR as a 3-element RGB vector [R G B].
Falls back to hex string FALLBACK when Emacs is headless or face has no color."
  (let* ((hex (or (vtermrs--color-to-hex (face-attribute face attr nil t))
                  fallback))
         (rgb (or (when (and (stringp hex)
                             (string-match "^#\\([0-9a-fA-F]\\{2\\}\\)\\([0-9a-fA-F]\\{2\\}\\)\\([0-9a-fA-F]\\{2\\}\\)$" hex))
                    (vector (string-to-number (match-string 1 hex) 16)
                            (string-to-number (match-string 2 hex) 16)
                            (string-to-number (match-string 3 hex) 16)))
                  (when-let* ((vals (and (stringp hex) (color-values hex))))
                    (vector (ash (nth 0 vals) -8)
                            (ash (nth 1 vals) -8)
                            (ash (nth 2 vals) -8))))))
    rgb))

(defun vtermrs--server-exit-policy-alist ()
  "Return the Create fields for `vtermrs-session-on-shell-exit'."
  `((on_exit . ,(pcase vtermrs-session-on-shell-exit
                  ('destroy "destroy")
                  ('keep-until-detach "until-detach")
                  (_ "review")))
    (review_secs . ,(max 0 (truncate vtermrs-session-review-timeout)))))

(defun vtermrs--server-backend-alist ()
  "Return the Create field for `vtermrs-backend', if the server can have it."
  (when (memq vtermrs-backend '(libvtermrs wezterm ghostty alacritty))
    `((backend . ,(symbol-name vtermrs-backend)))))

(defun vtermrs--server-request-session (send fields)
  "Create a session by the function SEND with the message FIELDS.
Return its id.  An older server refuses a backend that it lacks, so that it is
asked again to use its own."
  (let* ((backend (vtermrs--server-backend-alist))
         (ask (lambda (more)
                (funcall send (append '((type . "Create")) fields more
                                      (vtermrs--server-theme-color-alist)
                                      (vtermrs--server-exit-policy-alist)))))
         (response (funcall ask backend)))
    (when (and backend
               (equal (cdr (assoc 'type response)) "Error")
               (string-match-p "unknown variant" (or (cdr (assoc 'message response)) "")))
      (setq response (funcall ask nil)))
    (if (equal (cdr (assoc 'type response)) "Created")
        (cdr (assoc 'session_id response))
      (error "Server returned error: %s" (cdr (assoc 'message response))))))

(defun vtermrs--server-theme-color-alist ()
  "Return an alist of the colors of the theme for the server.
It needs them to answer programs that ask for a color."
  (let ((fg (vtermrs--theme-rgb-triple 'default :foreground "#C5C8C6"))
        (bg (vtermrs--theme-rgb-triple 'default :background "#1D1F21"))
        (cur (vtermrs--theme-rgb-triple 'cursor :background "#C5C8C6"))
        (res nil))
    (when fg (push `(fg_color . ,fg) res))
    (when bg (push `(bg_color . ,bg) res))
    (when cur (push `(cursor_color . ,cur) res))
    ;; Without them the server takes the other colors.
    (when (vtermrs--color-to-hex (face-background 'region nil t))
      (push `(selection_bg_color . ,(vtermrs--theme-rgb-triple 'region :background "#C5C8C6")) res))
    (when (vtermrs--color-to-hex (face-foreground 'region nil t))
      (push `(selection_fg_color . ,(vtermrs--theme-rgb-triple 'region :foreground "#1D1F21")) res))
    (vtermrs--sync-theme-palette)
    (let ((vtermrs--custom-palette nil)
          (rgb (lambda (index)
                 (let ((hex (vtermrs--indexed-color-to-hex index)))
                   (vconcat (mapcar (lambda (i) (string-to-number (substring hex i (+ i 2)) 16))
                                    '(1 3 5)))))))
      (push `(ansi_colors . ,(vconcat (mapcar rgb (number-sequence 0 15)))) res))
    res))

(defun vtermrs--session-server-create-session (shell args cwd env rows cols)
  "Create a new session on vtermrs server.
SHELL is the shell to run.
ARGS is a list of arguments (can be nil for empty).
CWD is the working directory.
ENV is a hash table of environment variables (can be nil for empty).
ROWS and COLS are the terminal dimensions."
  (condition-case err
      (vtermrs--server-request-session
       #'vtermrs--session-server-send-message
       `((shell . ,shell)
         (args . ,(or (vconcat args) []))
         (cwd . ,cwd)
         (env . ,(or env (make-hash-table)))
         (rows . ,rows)
         (cols . ,cols)))
    (error
     (message "vtermrs: Failed to create session: %s" (error-message-string err))
     nil)))

(defun vtermrs--attach-to-session (session-id)
  "Attach to existing session SESSION-ID."
  (condition-case err
      (let ((response (vtermrs--session-server-send-message
                       (append
                        `((type . "Attach")
                          (session_id . ,session-id)
                          (force . :json-false))
                        (vtermrs--server-theme-color-alist)))))
        (if (equal (cdr (assoc 'type response)) "Attached")
            response
          (error "Server returned error: %s" (cdr (assoc 'message response)))))
    (error
     (message "vtermrs: Failed to attach to session: %s" (error-message-string err))
     nil)))

(defun vtermrs--detach-session (session-id)
  "Detach from session SESSION-ID without killing it."
  (condition-case err
      (let ((response (vtermrs--session-server-send-message
                       `((type . "Detach")
                         (session_id . ,session-id)))))
        (if (equal (cdr (assoc 'type response)) "Ok")
            t
          (error "Server returned error: %s" (cdr (assoc 'message response)))))
    (error
     (message "vtermrs: Failed to detach from session: %s" (error-message-string err))
     nil)))

;;; ============================================================
;;; Unified Session Management API
;;; ============================================================

(defun vtermrs-list-all-sessions ()
  "List all sessions from current backend.
Returns a list of plists with session information."
  (let ((backend (vtermrs--get-session-backend)))
    (pcase backend
      ('server (vtermrs--session-server-list-sessions))
      ('tmux (vtermrs--tmux-list-sessions))
      ('zellij (vtermrs--zellij-list-sessions))
      (_ nil))))

(defun vtermrs--split-shell (shell)
  "Split command line SHELL into (PROGRAM . ARGS)."
  (or (split-string-and-unquote (or shell ""))
      (list (vtermrs--default-shell))))

(defun vtermrs--server-session-env ()
  "Return the environment to set in new server sessions."
  (let ((env (make-hash-table :test 'equal)))
    (puthash "TERM" vtermrs-term-environment-variable env)
    (when-let* ((answer (vtermrs--identity-answer)))
      (puthash "VTERMRS_TERMINAL_NAME" answer env))
    (dolist (variable (append (vtermrs--identity-environment) (reverse vtermrs-environment)))
      (when (string-match "=" variable)
        (puthash (substring variable 0 (match-beginning 0))
                 (substring variable (match-end 0)) env)))
    env))

(defun vtermrs--server-create-session ()
  "Create a new session on vtermrs server with default settings.
Returns the session ID on success, nil on failure."
  (let* ((shell (vtermrs--split-shell vtermrs-shell))
         (cwd (file-local-name (expand-file-name (or default-directory "~"))))
         (rows (max 24 (window-body-height)))
         (cols (max 80 (window-body-width))))
    (vtermrs--session-server-create-session
     (car shell) (cdr shell) cwd (vtermrs--server-session-env) rows cols)))

(defun vtermrs-create-session (&optional session-name)
  "Create a new session with optional SESSION-NAME.
Uses the configured session backend."
  (interactive)
  (let ((backend (vtermrs--get-session-backend)))
    (pcase backend
      ('server
       (let ((session-id (vtermrs--server-create-session)))
         (if session-id
             (progn
               (message "Created vtermrs server session: %s" session-id)
               session-id)
           (error "Failed to create vtermrs server session"))))
      ('tmux
       (let ((name (vtermrs--tmux-create-session
                    (or session-name (vtermrs--tmux-session-name)))))
         (if name
             (progn
               (message "Created tmux session: %s" name)
               name)
           (error "Failed to create tmux session"))))
      ('zellij
       (let ((name (or session-name (vtermrs--zellij-session-name))))
         (if (vtermrs--zellij-create-session name)
             (progn
               (message "Created Zellij session: %s" name)
               name)
           (error "Failed to create Zellij session"))))
      (_ 
       (error "No session backend available")))))

(defun vtermrs-attach-session (session-id)
  "Attach to session SESSION-ID.
Uses the configured session backend."
  (interactive
   (list (completing-read "Session: "
                          (mapcar (lambda (s) (plist-get s :id))
                                  (vtermrs-list-all-sessions)))))
  (let ((backend (vtermrs--get-session-backend)))
    (pcase backend
      ('server (vtermrs--server-mode-create session-id))
      ((or 'tmux 'zellij)
       (unless (and (derived-mode-p 'vtermrs-mode)
                    vtermrs--process
                    (process-live-p vtermrs--process))
         (vtermrs-direct))
       (if (eq backend 'tmux)
           (vtermrs--tmux-attach-session session-id)
         (vtermrs--zellij-attach-session session-id)))
      (_ (error "No session backend available")))))

(defun vtermrs-kill-session (session-id)
  "Kill session SESSION-ID.
Uses the configured session backend."
  (interactive
   (list (completing-read "Kill session: "
                          (mapcar (lambda (s) (plist-get s :id))
                                  (vtermrs-list-all-sessions)))))
  (when (yes-or-no-p (format "Kill session %s? " session-id))
    (let* ((backend (vtermrs--get-session-backend))
           (ok (pcase backend
                 ('server (vtermrs--session-server-kill-session session-id))
                 ('tmux (vtermrs--tmux-kill-session session-id))
                 ('zellij (vtermrs--zellij-kill-session session-id))
                 (_ (error "No session backend available")))))
      (if ok
          (message "Killed session: %s" session-id)
        (message "vtermrs: Failed to kill session: %s" session-id)))))

;;; ============================================================
;;; High-level Session Commands
;;; ============================================================

(defun vtermrs--last-free-session (sessions)
  "Return the id of the first of SESSIONS that no terminal of this Emacs shows."
  (let ((shown (cl-loop for buf in (buffer-list)
                        when (process-live-p
                              (buffer-local-value 'vtermrs--server-process buf))
                        collect (buffer-local-value 'vtermrs--session-id buf)
                        when (process-live-p
                              (buffer-local-value 'vtermrs--process buf))
                        collect (buffer-local-value 'vtermrs--attached-session buf))))
    (cl-loop for session in sessions
             for id = (plist-get session :id)
             unless (and (member id shown)
                         ;; tmux tells when the terminal left its session.
                         (not (and (plist-get session :tmux-id)
                                   (eq 0 (plist-get session :attached-clients)))))
             return id)))

(defun vtermrs--filter-interactive-sessions (sessions)
  "Filter SESSIONS to live interactive sessions (excluding exited/detached)
sorted by most recently attached or started."
  (let ((live (cl-remove-if-not
               (lambda (s)
                 (and (eq (plist-get s :alive) t)
                      (not (plist-get s :command))))
               sessions)))
    (let ((to-epoch
           (lambda (v)
             (cond
              ((numberp v) (float v))
              ((and (stringp v) (> (length v) 0))
               (if (string-match-p "\\`[0-9]+\\(?:\\.[0-9]+\\)?\\'" v)
                   (float (string-to-number v))
                 (or (ignore-errors
                       (require 'parse-time nil t)
                       (when (fboundp 'parse-iso8601-time-string)
                         (let ((parsed (parse-iso8601-time-string v)))
                           (and parsed (float-time parsed)))))
                     0.0)))
              (t 0.0)))))
      (sort (copy-sequence live)
            (lambda (a b)
              (let ((ta (or (plist-get a :last-attached)
                            (plist-get a :last_attached)
                            (plist-get a :started-at)
                            (plist-get a :started_at)
                            0))
                    (tb (or (plist-get b :last-attached)
                            (plist-get b :last_attached)
                            (plist-get b :started-at)
                            (plist-get b :started_at)
                            0)))
                (> (funcall to-epoch ta) (funcall to-epoch tb))))))))

(defun vtermrs-with-session (&optional session-name)
  "Start vtermrs with session management.
If SESSION-NAME is provided, attach to or create that session.
Otherwise, auto-detect and attach to existing session or create new one."
  (interactive)
  (let ((backend (vtermrs--get-session-backend)))
    (if (or (null backend) (eq backend 'none))
        (progn
          (message "No session backend available, starting regular vtermrs")
          (vtermrs-direct))
      (pcase backend
        ('server
         ;; Server mode: Create session on server, then connect with Server mode buffer
         (let* ((sessions (vtermrs--filter-interactive-sessions (vtermrs-list-all-sessions)))
                (session-id (or session-name
                               (and sessions
                                    (eq vtermrs-auto-reattach 'last)
                                    (vtermrs--last-free-session sessions))
                               (and sessions
                                    (eq vtermrs-auto-reattach 'ask)
                                    (let ((choice (completing-read "Session (empty for new): "
                                                                   (mapcar (lambda (s) (plist-get s :id))
                                                                          sessions)
                                                                   nil nil nil nil "")))
                                      (if (string-empty-p choice) nil choice)))
                               ;; Create new session on server
                               (vtermrs--server-create-session))))
           (when session-id
             (vtermrs--server-mode-create session-id))))
        (_
         ;; tmux/zellij: Use Direct mode terminal + attach
         (let* ((sessions (vtermrs-list-all-sessions))
                (session-id (or (and session-name
                                    (if (and (eq backend 'tmux)
                                             (not (vtermrs--tmux-has-session-p session-name)))
                                        (condition-case err
                                            (vtermrs-create-session session-name)
                                          (error
                                           ;; tmux before 3.7 changes these characters,
                                           ;; so the session can be there already.
                                           (let ((changed (replace-regexp-in-string
                                                           "[.:]" "_" session-name)))
                                             (if (vtermrs--tmux-has-session-p changed)
                                                 changed
                                               (signal (car err) (cdr err))))))
                                      session-name))
                               (and (eq vtermrs-auto-reattach 'last)
                                    (vtermrs--last-free-session
                                     (vtermrs--filter-interactive-sessions sessions)))
                               (and sessions
                                    (eq vtermrs-auto-reattach 'ask)
                                    (let ((choice (completing-read "Session (empty for new): "
                                                                   (mapcar (lambda (s) (plist-get s :id))
                                                                           sessions)
                                                                   nil nil nil nil "")))
                                      (if (string-empty-p choice) nil choice)))
                               (vtermrs-create-session))))
           (vtermrs-direct)
           (vtermrs-attach-session session-id)))))))

(defun vtermrs-tmux ()
  "Start vtermrs with tmux session management."
  (interactive)
  (let ((vtermrs-session-backend 'tmux)
        (vtermrs-enable-session-management t))
    (vtermrs-with-session)))

(defun vtermrs-zellij ()
  "Start vtermrs with Zellij session management."
  (interactive)
  (let ((vtermrs-session-backend 'zellij)
        (vtermrs-enable-session-management t))
    (vtermrs-with-session)))

(defun vtermrs-session-server ()
  "Start vtermrs with vtermrs server session management."
  (interactive)
  (let ((vtermrs-session-backend 'server)
        (vtermrs-enable-session-management t))
    (vtermrs-with-session)))

(defun vtermrs-remote ()
  "Start vtermrs on a remote host via TRAMP.
If a vtermrs server is running on the remote host, connect to it.
Otherwise, fall back to Direct mode if `vtermrs-tramp-fallback-to-direct' is non-nil."
  (interactive)
  (unless (vtermrs--tramp-remote-p)
    (user-error "Not in a TRAMP remote directory"))
  (if (vtermrs--tramp-check-remote-server)
      ;; Remote server is running, connect via SSH tunnel
      (vtermrs--tramp-with-session)
    ;; No remote server
    (if vtermrs-tramp-fallback-to-direct
        (progn
          (message "Remote vtermrs server not running, using Direct mode")
          (vtermrs-direct))
      (user-error "Remote vtermrs server not running on %s"
                  (vtermrs--tramp-get-host)))))

(defun vtermrs--tramp-with-session (&optional session-name)
  "Start vtermrs connected to remote server via SSH tunnel.
SESSION-NAME optionally specifies which session to attach to.
Keeps the new tunnel handle independent of the caller buffer so opening a new
remote session from inside an existing remote buffer never overwrites or leaks
the existing buffer's tunnel (R14-H03)."
  (let* ((handle (vtermrs--tramp-start-tunnel t))
         (local-port (if (consp handle) (car handle) handle))
         (tunnel-proc (and (consp handle) (cdr handle)))
         (transferred nil))
    (unless local-port
      (error "Failed to establish SSH tunnel to remote vtermrs server"))
    (unwind-protect
        (let ((session-id
               (let* ((vtermrs--tramp-tunnel-port local-port)
                      (sessions (vtermrs--filter-interactive-sessions (vtermrs--tramp-list-sessions))))
                 (or session-name
                     (and sessions
                          (eq vtermrs-auto-reattach 'last)
                          (vtermrs--last-free-session sessions))
                     (and sessions
                          (eq vtermrs-auto-reattach 'ask)
                          (let ((choice (completing-read "Remote session (empty for new): "
                                                         (mapcar (lambda (s) (plist-get s :id))
                                                                 sessions)
                                                         nil nil nil nil "")))
                            (if (string-empty-p choice) nil choice)))
                     ;; Create new session on remote server
                     (vtermrs--tramp-create-session)))))
          (when session-id
            (prog1 (vtermrs--tramp-mode-create session-id local-port tunnel-proc)
              (setq transferred t))))
      ;; Stop ONLY the newly started tunnel if cancelled or failed (never caller's tunnel)
      (unless transferred
        (if (and tunnel-proc (process-live-p tunnel-proc))
            (ignore-errors (delete-process tunnel-proc))
          (unless (consp handle)
            (vtermrs--tramp-stop-tunnel)))))))

(defun vtermrs--tramp-list-sessions ()
  "List sessions on remote vtermrs server."
  (condition-case err
      (let* ((response (vtermrs--tramp-server-send-message '((type . "List"))))
             (sessions (cdr (assoc 'sessions response))))
        (mapcar (lambda (session)
                  (list :id (or (cdr (assoc 'id session)) "")
                        :shell (or (cdr (assoc 'shell session)) "")
                        :cwd (or (cdr (assoc 'cwd session)) "")
                        :title (or (cdr (assoc 'title session))
                                   (cdr (assoc 'name session))
                                   "")
                        :attached-clients (or (cdr (assoc 'attached_clients session)) 0)
                        :last-attached (cdr (assoc 'last_attached session))
                        :alive (eq (cdr (assoc 'alive session)) t)
                        :command (cdr (assoc 'command session))
                        :exit-code (cdr (assoc 'exit_code session))
                        :started-at (cdr (assoc 'started_at session))
                        :ended-at (cdr (assoc 'ended_at session))
                        :log-file (cdr (assoc 'log_file session))))
                sessions))
    (error
     (message "vtermrs: Failed to list remote sessions: %s" (error-message-string err))
     nil)))

(defun vtermrs--tramp-create-session ()
  "Create a new session on remote vtermrs server."
  (let* ((local-shell vtermrs-shell)
         ;; Avoid sending local Windows or macOS-Homebrew paths to remote Unix servers
         (shell (if (and (stringp local-shell)
                         (not (string-empty-p local-shell))
                         (not (string-match-p "\\`[A-Za-z]:\\|cmd\\(\\.exe\\)?\\'\\|\\`/opt/homebrew/" local-shell)))
                    local-shell
                  "/bin/sh"))
         (command (vtermrs--split-shell shell))
         (cwd (or (file-remote-p default-directory 'localname)
                  (expand-file-name "~")))
         (rows (max 24 (window-body-height)))
         (cols (max 80 (window-body-width))))
    (condition-case err
        (vtermrs--server-request-session
         #'vtermrs--tramp-server-send-message
         `((shell . ,(car command))
           (args . ,(vconcat (cdr command)))
           (cwd . ,cwd)
           (env . ,(vtermrs--server-session-env))
           (rows . ,rows)
           (cols . ,cols)))
      (error
       (message "vtermrs: Failed to create remote session: %s" (error-message-string err))
       (signal (car err) (cdr err))))))

(defun vtermrs--cleanup-existing-server-connection (&optional keep-tunnel-proc)
  "Clean up any existing server socket or SSH tunnel in the current buffer
before re-initializing `vtermrs-mode' (H-08).
When KEEP-TUNNEL-PROC is non-nil, do not delete a tunnel process `eq' to it."
  (vtermrs--server-clear-input-queues)
  (vtermrs--server-release-ended-session)
  (let ((old-proc vtermrs--server-process))
    (setq vtermrs--server-process nil)
    (when (and old-proc (process-live-p old-proc))
      (ignore-errors (set-process-filter old-proc #'ignore))
      (ignore-errors (set-process-sentinel old-proc #'ignore))
      (ignore-errors (delete-process old-proc))))
  (when (and vtermrs--tramp-tunnel-process
             (not (eq vtermrs--tramp-tunnel-process keep-tunnel-proc))
             (process-live-p vtermrs--tramp-tunnel-process))
    (ignore-errors (delete-process vtermrs--tramp-tunnel-process)))
  (unless (eq vtermrs--tramp-tunnel-process keep-tunnel-proc)
    (setq vtermrs--tramp-tunnel-process nil
          vtermrs--tramp-tunnel-port nil)))

(defun vtermrs--tramp-mode-create (session-id &optional explicit-port explicit-proc)
  "Create a TRAMP Server mode terminal buffer connected to remote SESSION-ID.
When EXPLICIT-PORT / EXPLICIT-PROC are provided, transfer them directly without
touching caller buffer-local tunnel state (R14-H03)."
  (let* ((host (vtermrs--tramp-get-host))
         (from-caller (and (null explicit-port) (null explicit-proc)))
         ;; Capture buffer-local tunnel state from caller buffer BEFORE switching to `buf'
         (tunnel-port (or explicit-port vtermrs--tramp-tunnel-port))
         (tunnel-proc (or explicit-proc vtermrs--tramp-tunnel-process))
         (buf-name (format "*vtermrs-remote:%s@%s*" session-id host))
         (buf (get-buffer-create buf-name)))
    (with-current-buffer buf
      (vtermrs--cleanup-existing-server-connection tunnel-proc)
      (let ((vtermrs--entering-server-mode t))
        (vtermrs-mode))
      (setq vtermrs--server-mode t)
      (setq vtermrs--session-id session-id)
      (setq vtermrs--term nil)
      ;; Store transferred tunnel info
      (setq vtermrs--tramp-tunnel-port tunnel-port)
      (setq vtermrs--tramp-tunnel-process tunnel-proc)
      (setq vtermrs--server-remote-directory default-directory)
      ;; Connect to remote server via tunnel; if this errors, caller still owns
      ;; the tunnel so its unwind-protect cleanly stops it.
      (vtermrs--tramp-connect session-id))
    ;; Transfer ownership out of caller buffer only when taken from caller AND connect succeeds
    (when from-caller
      (setq vtermrs--tramp-tunnel-port nil
            vtermrs--tramp-tunnel-process nil))
    (switch-to-buffer buf)
    buf))

(defun vtermrs--tramp-connect (session-id)
  "Connect to remote vtermrs server for SESSION-ID via SSH tunnel."
  (unless vtermrs--tramp-tunnel-port
    (error "SSH tunnel not established"))
  (let ((proc (vtermrs--tramp-make-client
               vtermrs--tramp-tunnel-port
               :name (format "vtermrs-tramp-%s" session-id)
               :buffer (current-buffer)
               :coding 'utf-8-unix
               :filter #'vtermrs--server-filter
               :sentinel #'vtermrs--tramp-sentinel)))
    (set-process-query-on-exit-flag proc nil)
    (setq vtermrs--server-process proc)
    (process-send-string proc
                         (concat (json-encode
                                  (append
                                   `((type . "Attach")
                                     (session_id . ,session-id)
                                     (force . :json-false))
                                   (vtermrs--server-theme-color-alist)))
                                 "\n"))))

(defun vtermrs--tramp-sentinel (proc event)
  "Sentinel for TRAMP server connection.
PROC is the network process, EVENT describes what happened."
  (when-let* ((buf (process-buffer proc)))
    (when (buffer-live-p buf)
      (with-current-buffer buf
        (when (eq proc vtermrs--server-process)
          (ignore-errors (set-process-filter proc nil))
          ;; Clean up SSH tunnel
          (vtermrs--tramp-stop-tunnel)
          (vtermrs--server-connection-lost
           (format "Remote server connection %s" (string-trim event))))))))



;;; ============================================================
;;; Server Mode Implementation
;;; ============================================================

(defun vtermrs--server-mode-create (session-id)
  "Create a Server mode terminal buffer connected to SESSION-ID.
In Server mode, VT parsing happens on the server, so we don't need
a local Rust term handle. The buffer receives pre-rendered Frame data."
  (let* ((buf-name (format "*vtermrs-server:%s*" session-id))
         (buf (get-buffer-create buf-name)))
    ;; A session kept until detach ends with its connection, so leave it alone.
    (unless (process-live-p (buffer-local-value 'vtermrs--server-ended-process buf))
      (with-current-buffer buf
        (vtermrs--cleanup-existing-server-connection)
        (let ((vtermrs--entering-server-mode t))
          (vtermrs-mode))
        (setq vtermrs--server-mode t)
        (setq vtermrs--session-id session-id)
        ;; Server mode doesn't need a local term handle - VT parsing is on server
        (setq vtermrs--term nil)
        (vtermrs--server-connect session-id)))
    (switch-to-buffer buf)
    buf))

(defun vtermrs-server-reconnect ()
  "Attach this buffer again to its session after the connection was lost."
  (interactive)
  (unless (equal vtermrs--server-ended "disconnected")
    (user-error "This buffer has not lost a vtermrs server connection"))
  (vtermrs--cleanup-existing-server-connection)
  (if (not vtermrs--server-remote-directory)
      (vtermrs--server-connect vtermrs--session-id)
    (let ((tunnel (let ((default-directory vtermrs--server-remote-directory))
                    (vtermrs--tramp-start-tunnel t))))
      (unless (car-safe tunnel)
        (error "Failed to establish SSH tunnel to remote vtermrs server"))
      (setq vtermrs--tramp-tunnel-port (car tunnel)
            vtermrs--tramp-tunnel-process (cdr tunnel))
      (condition-case err
          (vtermrs--tramp-connect vtermrs--session-id)
        (error
         (vtermrs--tramp-stop-tunnel)
         (signal (car err) (cdr err)))))))

(defun vtermrs--server-connect (session-id)
  "Connect to vtermrs server for SESSION-ID and start receiving frames."
  (let ((socket-path (vtermrs--session-socket-path)))
    (unless (file-exists-p socket-path)
      (error "vtermrs server not running"))
    (let ((proc (vtermrs--make-local-server-process
                 (format "vtermrs-server-%s" session-id)
                 (current-buffer)
                 socket-path
                 #'vtermrs--server-filter
                 #'vtermrs--server-sentinel)))
      (set-process-query-on-exit-flag proc nil)
      (setq vtermrs--server-process proc
            vtermrs--server-history-range nil
            vtermrs--server-history-requested nil
            vtermrs--server-exit-message nil)
      (process-send-string proc
                           (concat (json-encode
                                    (append
                                     `((type . "Attach")
                                       (session_id . ,session-id)
                                       (force . :json-false))
                                     (vtermrs--server-theme-color-alist)))
                                   "\n")))))

(defvar-local vtermrs--server-pending-output ""
  "Legacy incomplete line buffer (kept for compatibility).")

(defvar-local vtermrs--server-pending-chunks nil
  "Reversed list of partial socket chunks awaiting newline delimiter (O(1) push).")

(defvar-local vtermrs--server-pending-bytes 0
  "Total accumulated byte length of `vtermrs--server-pending-chunks'.")

(defvar-local vtermrs--server-discarding-line nil
  "Non-nil while discarding the remainder of an oversized server JSON line (R12-H05).")

(defvar-local vtermrs--server-attached nil
  "Non-nil once the server accepted the attach of this buffer.")

(defvar-local vtermrs--server-ended nil
  "Why the server session takes no more input: \"exited\" or \"disconnected\".")

(defvar-local vtermrs--server-remote-directory nil
  "TRAMP directory whose host runs the session, or nil for a local session.")

(defvar-local vtermrs--server-ended-process nil
  "Connection held after the shell exited, for `keep-until-detach'.
The server keeps the session until this connection closes.")

(defun vtermrs--server-release-ended-session ()
  "Close `vtermrs--server-ended-process', letting the server drop the session."
  (when vtermrs--server-ended-process
    (delete-process vtermrs--server-ended-process)
    (setq vtermrs--server-ended-process nil)))

(defun vtermrs--server-request-resync ()
  "Ask the server for a full frame, and tell it the colors of the theme.
This is for lost messages and for new themes."
  (when (and vtermrs--server-process
             (process-live-p vtermrs--server-process)
             vtermrs--session-id)
    ;; The lost message may have been the answer.
    (setq vtermrs--server-history-requested nil)
    (let ((colors (ignore-errors (vtermrs--server-theme-color-alist))))
      (ignore-errors
        (vtermrs--send-to-process
         vtermrs--server-process
         (concat (json-encode (append `((type . "Resync")
                                        (session_id . ,vtermrs--session-id))
                                      colors))
                 "\n"))))))

(defun vtermrs--server-parse-json (line)
  "Parse server message LINE into alists and lists.
JSON null reads as nil and false as `:json-false'.  The module makes strings of
the rows, see `vtermrs--server-render-row'.  Without a module that does so, the
native parser is about ten times faster on full frames than that in Lisp; Emacs 27
can be built without it."
  (cond
   ((fboundp 'vtermrs--server-read-message)
    (vtermrs--server-read-message line))
   ((fboundp 'json-parse-string)
    (json-parse-string line :object-type 'alist :array-type 'list
                       :null-object nil :false-object :json-false))
   (t
    (let ((json-object-type 'alist)
          (json-array-type 'list)
          (json-key-type 'symbol)
          (json-false :json-false))
      (json-read-from-string line)))))

(defun vtermrs--server-filter (proc output)
  "Process filter for server connection.
PROC is the network process, OUTPUT is the received data.
Buffers partial socket reads in O(1) chunks so split JSON lines never incur O(N^2) concat."
  (when-let* ((buf (process-buffer proc)))
    (when (buffer-live-p buf)
      (with-current-buffer buf
        (when (or (null vtermrs--server-process)
                  (eq proc vtermrs--server-process))
          (let ((limit (* 32 1024 1024)))
            ;; If discarding the remainder of an oversized line, drop bytes up to
            ;; the next newline and then request a full-frame resync (R12-H05).
            (when vtermrs--server-discarding-line
              (let ((nl (string-match-p "\n" output)))
                (if (not nl)
                    (setq output "")
                  (setq vtermrs--server-discarding-line nil
                        output (substring output (1+ nl)))
                  (vtermrs--server-request-resync))))
            (when (> (length output) 0)
              (if (not (string-match-p "\n" output))
                  (let ((new-total (+ vtermrs--server-pending-bytes (length output))))
                    (if (> new-total limit)
                        (progn
                          (setq vtermrs--server-pending-chunks nil
                                vtermrs--server-pending-bytes 0
                                vtermrs--server-pending-output ""
                                vtermrs--server-discarding-line t)
                          (message "vtermrs: Discarded oversized incomplete server frame (>32MB); requesting resync"))
                      (push output vtermrs--server-pending-chunks)
                      (setq vtermrs--server-pending-bytes new-total)))
                (let* ((prefix (if vtermrs--server-pending-chunks
                                   (apply #'concat (nreverse vtermrs--server-pending-chunks))
                                 ""))
                       (combined (concat prefix (or vtermrs--server-pending-output "") output))
                       (parts (split-string combined "\n"))
                       (complete-lines (butlast parts))
                       (tail (car (last parts)))
                       (need-resync nil))
                  (setq vtermrs--server-pending-chunks nil
                        vtermrs--server-pending-bytes 0
                        vtermrs--server-pending-output "")
                  (when (> (length tail) 0)
                    (if (> (length tail) limit)
                        (progn
                          (setq vtermrs--server-discarding-line t)
                          (message "vtermrs: Discarded oversized incomplete server frame (>32MB); requesting resync"))
                      (setq vtermrs--server-pending-chunks (list tail)
                            vtermrs--server-pending-bytes (length tail))))
                  (dolist (line complete-lines)
                    (when (and (buffer-live-p buf) (> (length line) 0))
                      (condition-case err
                          (with-current-buffer buf
                            (vtermrs--server-handle-message
                             (vtermrs--server-parse-json line)))
                        (error
                         (setq need-resync t)
                         (message "vtermrs: Failed to parse server message: %s"
                                  (error-message-string err))))))
                  (when (and need-resync (buffer-live-p buf))
                    (with-current-buffer buf
                      (vtermrs--server-request-resync))))))))))))

(defun vtermrs--server-handle-message (msg)
  "Handle a message MSG from the vtermrs server."
  (let ((type (cdr (assoc 'type msg))))
    (pcase type
      ("Attached"
       (let ((actual-id (cdr (assoc 'session_id msg))))
         (setq vtermrs--server-attached t
               vtermrs--server-ended nil
               vtermrs--server-history-requested nil
               vtermrs--server-exit-message nil)
         (when (and (stringp actual-id) (not (string-empty-p actual-id)))
           (setq vtermrs--session-id actual-id))
         (message "vtermrs: Attached to session %s" actual-id)
         ;; An earlier size may not have reached the session.
         (setq vtermrs--last-size nil)
         (vtermrs--fit-to-windows)))
      ("Output"
       (let ((data (cdr (assoc 'data msg))))
         (when (and vtermrs--term data)
           (let ((bytes (if (vectorp data)
                            (let* ((len (length data))
                                   (s (make-string len 0)))
                              (dotimes (i len)
                                (aset s i (logand (aref data i) #xff)))
                              s)
                          (apply #'unibyte-string data))))
             (vtermrs--write-input vtermrs--term bytes)
             (let ((inhibit-read-only t)
                   (inhibit-modification-hooks t))
               (vtermrs--update vtermrs--term nil))
             (vtermrs--schedule-render)))))
      ("Frame"
       (vtermrs--server-render-frame (cdr (assoc 'frame msg))
                                     (cdr (assoc 'events msg))))
      ("SessionExit"
       (let ((msg-sid (cdr (assoc 'session_id msg))))
         ;; Ignore stale SessionExit events belonging to a previously attached session (R14-H02)
         (when (and (or (null msg-sid)
                        (null vtermrs--session-id)
                        (equal msg-sid vtermrs--session-id))
                    (not (equal vtermrs--server-ended "exited")))
           (setq vtermrs--server-exit-message msg)
           (vtermrs--server-finish-exit))))
      ("History" (vtermrs--server-handle-history msg))
      ("InputAck"
       (let ((seq (cdr (assoc 'seq msg))))
         (setq vtermrs--server-retry-attempts 0)
         (when (integerp seq)
           (setq vtermrs--server-in-flight-inputs
                 (assq-delete-all seq vtermrs--server-in-flight-inputs)))
         (when vtermrs--server-retry-inputs
           (vtermrs--server-flush-input-retries))))
      ("InputRejected"
       (let* ((code (cdr (assoc 'code msg)))
              (message-str (cdr (assoc 'message msg)))
              (seq (cdr (assoc 'seq msg)))
              (entry (and (integerp seq)
                          (assq seq vtermrs--server-in-flight-inputs))))
         (when (integerp seq)
           (setq vtermrs--server-in-flight-inputs
                 (assq-delete-all seq vtermrs--server-in-flight-inputs)))
         (if (and (equal code "PTY_BUSY") entry)
             (progn
               ;; Requeue rejected chunk in ascending seq order and retry shortly (R27-H04)
               (setq vtermrs--server-retry-inputs
                     (sort (cons entry vtermrs--server-retry-inputs)
                           (lambda (a b) (< (car a) (car b)))))
               (vtermrs--server-schedule-input-retry))
           (message "vtermrs: Server input rejected [%s]: %s" code message-str))))
      ("Error"
       ;; The request for lines may be what the server rejects.
       (setq vtermrs--server-history-requested nil)
       (message "vtermrs: Server error [%s]: %s"
                (cdr (assoc 'code msg))
                (cdr (assoc 'message msg)))
       (when (and vtermrs--server-exit-message (not vtermrs-copy-mode))
         ;; Nothing more will come.
         (setq vtermrs--server-history-range nil)
         (vtermrs--server-finish-exit))
       ;; The attach itself failed.  Without an earlier screen, nothing will
       ;; ever be shown here.
       (when-let* ((proc (and (or vtermrs--server-ended (not vtermrs--server-attached))
                              vtermrs--server-process)))
         (setq vtermrs--server-process nil)
         (when (processp proc)
           (set-process-sentinel proc #'ignore)
           (delete-process proc))
         (vtermrs--tramp-stop-tunnel)
         (unless vtermrs--server-attached
           (kill-buffer))))
      (_
       nil))))

(defun vtermrs--server-color-to-face-spec (color type)
  "Convert server COLOR to Emacs face spec.
TYPE is either :foreground or :background.
Handles both old format (type/Rgb/Indexed) and new compact format (t/R/I)."
  (when (listp color)
    (let ((color-type (or (cdr (assoc 't color)) (cdr (assoc 'type color)))))
      (pcase color-type
        ((or "Rgb" "R")
         (let ((r (cdr (assoc 'r color)))
               (g (cdr (assoc 'g color)))
               (b (cdr (assoc 'b color))))
           (when (and (integerp r) (integerp g) (integerp b))
             (list type (format "#%02x%02x%02x"
                                (min 255 (max 0 r))
                                (min 255 (max 0 g))
                                (min 255 (max 0 b)))))))
        ((or "Indexed" "I")
         (let* ((index (or (cdr (assoc 'i color)) (cdr (assoc 'index color))))
                (hex (vtermrs--indexed-color-to-hex index)))
           (when hex
             (list type hex))))
        (_ nil)))))

(defcustom vtermrs-server-use-theme-palette t
  "Non-nil means that the first 16 colors in server mode are those of the theme.
Direct mode always uses these.  Otherwise they are the colors of xterm."
  :type 'boolean
  :group 'vtermrs)

(defun vtermrs--indexed-color-to-hex (index)
  "Convert terminal color INDEX (0..255) to hex color string, or nil if out of range.
Honors buffer-local OSC 4 overrides (`vtermrs--custom-palette') first,
optionally `vtermrs--theme-palette' when `vtermrs-server-use-theme-palette' is
non-nil, otherwise falls back to the standard xterm 256-color palette."
  (when (and (integerp index) (>= index 0) (< index 256))
    (or (and (vectorp vtermrs--custom-palette)
             (< index (length vtermrs--custom-palette))
             (aref vtermrs--custom-palette index))
        (and vtermrs-server-use-theme-palette
             (< index 16)
             (vectorp vtermrs--theme-palette)
             (= (length vtermrs--theme-palette) 16)
             (aref vtermrs--theme-palette index))
        (cond
         ;; Standard 16 colors
         ((< index 8)
          (nth index '("#000000" "#cd0000" "#00cd00" "#cdcd00"
                       "#0000ee" "#cd00cd" "#00cdcd" "#e5e5e5")))
         ((< index 16)
          (nth (- index 8) '("#7f7f7f" "#ff0000" "#00ff00" "#ffff00"
                             "#5c5cff" "#ff00ff" "#00ffff" "#ffffff")))
         ;; 216 color cube (16-231)
         ((< index 232)
          (let* ((n (- index 16))
                 (b (% n 6))
                 (g (% (/ n 6) 6))
                 (r (/ n 36)))
            (format "#%02x%02x%02x"
                    (if (= r 0) 0 (+ 55 (* r 40)))
                    (if (= g 0) 0 (+ 55 (* g 40)))
                    (if (= b 0) 0 (+ 55 (* b 40))))))
         ;; Grayscale (232-255)
         (t
          (let ((gray (+ 8 (* (- index 232) 10))))
            (format "#%02x%02x%02x" gray gray gray)))))))

(defun vtermrs--dim-hex-color (hex)
  "Return the color #RRGGBB HEX with 2/3 of its brightness, for faint text."
  (when (and (stringp hex)
             (= (length hex) 7)
             (eq (aref hex 0) ?#))
    (let ((r (string-to-number (substring hex 1 3) 16))
          (g (string-to-number (substring hex 3 5) 16))
          (b (string-to-number (substring hex 5 7) 16)))
      (format "#%02x%02x%02x" (/ (* r 2) 3) (/ (* g 2) 3) (/ (* b 2) 3)))))

(defun vtermrs--server-cell-to-face (cell)
  "Convert server CELL to Emacs face properties.
Handles both old format (fg/bg/attrs) and new compact format (f/b/a)."
  (when (listp cell)
    (let* ((fg (or (cdr (assoc 'f cell)) (cdr (assoc 'fg cell))))
           (bg (or (cdr (assoc 'b cell)) (cdr (assoc 'bg cell))))
           (raw-attrs (or (cdr (assoc 'a cell)) (cdr (assoc 'attrs cell))))
           (attrs (when (listp raw-attrs) raw-attrs))
           (is-bold (eq (or (cdr (assoc 'B attrs)) (cdr (assoc 'bold attrs))) t))
           ;; Hidden reversed text is a block of the full color.
           (is-dim (and (eq (or (cdr (assoc 'D attrs)) (cdr (assoc 'dim attrs))) t)
                        (not (and (eq (or (cdr (assoc 'H attrs)) (cdr (assoc 'hidden attrs))) t)
                                  (eq (or (cdr (assoc 'R attrs)) (cdr (assoc 'reverse attrs))) t)))))
           (face-props nil))
      (when-let* ((fg-spec (vtermrs--server-color-to-face-spec fg :foreground)))
        (if is-dim
            (let ((dimmed (vtermrs--dim-hex-color (cadr fg-spec))))
              (push (list :foreground (or dimmed (cadr fg-spec))) face-props))
          (push fg-spec face-props)))
      (when-let* ((bg-spec (vtermrs--server-color-to-face-spec bg :background)))
        (push bg-spec face-props))
    (cond
     ((and is-bold is-dim)
      (unless (cl-some (lambda (p) (eq (car p) :foreground)) face-props)
        (push '(:foreground "#808080") face-props))
      (push '(:weight bold) face-props))
     (is-bold
      (push '(:weight bold) face-props))
     (is-dim
      (unless (cl-some (lambda (p) (eq (car p) :foreground)) face-props)
        (push '(:foreground "#808080") face-props))
      (push '(:weight light) face-props)))
    (when (eq (or (cdr (assoc 'I attrs)) (cdr (assoc 'italic attrs))) t)
      (push '(:slant italic) face-props))
    (let ((ul (eq (or (cdr (assoc 'U attrs)) (cdr (assoc 'underline attrs))) t))
          (ul-style (or (cdr (assoc 'US attrs)) (cdr (assoc 'underline_style attrs)) 0))
          (ul-color (or (cdr (assoc 'UC attrs)) (cdr (assoc 'underline_color attrs)))))
      (when (or ul (and (integerp ul-style) (> ul-style 0)))
        (let* ((style-sym (pcase ul-style
                            (2 'double-line)
                            (3 'wave)
                            (4 'dots)
                            (5 'dashes)
                            (_ 'line)))
               (color-hex (when ul-color
                            (cadr (vtermrs--server-color-to-face-spec ul-color :foreground)))))
          (if (or (not (eq style-sym 'line)) color-hex)
              (push `(:underline ,(append (list :style style-sym)
                                          (when color-hex (list :color color-hex))))
                    face-props)
            (push '(:underline t) face-props)))))
    (when (eq (or (cdr (assoc 'S attrs)) (cdr (assoc 'strikethrough attrs))) t)
      (push '(:strike-through t) face-props))
    (when (eq (cdr (assoc 'O attrs)) t)
      (push '(:overline t) face-props))
    (let ((is-hidden (eq (or (cdr (assoc 'H attrs)) (cdr (assoc 'hidden attrs))) t))
          (is-reverse (eq (or (cdr (assoc 'R attrs)) (cdr (assoc 'reverse attrs))) t)))
      (when is-reverse
        (let ((has-fg (cl-some (lambda (p) (eq (car p) :foreground)) face-props))
              (has-bg (cl-some (lambda (p) (eq (car p) :background)) face-props)))
          (if (and has-fg has-bg)
              (let ((new-props nil))
                (dolist (prop face-props)
                  (cond
                   ((eq (car prop) :foreground)
                    (push (cons :background (cdr prop)) new-props))
                   ((eq (car prop) :background)
                    (push (cons :foreground (cdr prop)) new-props))
                   (t (push prop new-props))))
                (setq face-props new-props))
            (unless is-hidden
              (push '(:inverse-video t) face-props)))))
      (when is-hidden
        ;; SGR 8 (conceal): match foreground to the effective rendered background
        ;; so concealed text stays invisible even when combined with SGR 7 (reverse).
        (let* ((bg-entry (cl-find-if (lambda (p) (eq (car p) :background)) face-props))
               (fg-entry (cl-find-if (lambda (p) (eq (car p) :foreground)) face-props))
               (conceal-color
                (cond
                 ;; Both colors are swapped already.
                 ((and is-reverse bg-entry fg-entry) (cadr bg-entry))
                 (is-reverse (or (cadr fg-entry) (vtermrs--default-fg-color)))
                 (t (or (cadr bg-entry) (vtermrs--default-bg-color))))))
          (setq face-props
                (cl-remove-if (lambda (p) (memq (car p) '(:foreground :background)))
                              face-props))
          (when (or is-reverse bg-entry)
            (push (list :background conceal-color) face-props))
          (push (list :foreground conceal-color) face-props))))
      (apply #'append face-props))))

(defun vtermrs--server-render-row (row-cells)
  "Render ROW-CELLS (vector or list) to a propertized string in O(N) time.
A string is what the module already made of them.
Handles both old format (char) and new compact format (c), skipping width-0
continuation cells and normalizing empty cell strings to space."
  (if (stringp row-cells)
      row-cells
    (vtermrs--server-render-cells row-cells)))

(defun vtermrs--server-render-cells (row-cells)
  "Return a string with faces for ROW-CELLS, a vector or list."
  (let ((segments nil)
        (current-chars nil)
        (current-face nil)
        ;; Most cells have the colors of the cell before: do not work them out again.
        (style 'none)
        (face nil)
        (cells-list (cond
                     ((vectorp row-cells) (append row-cells nil))
                     ((listp row-cells) row-cells)
                     (t nil))))
    (dolist (cell cells-list)
      (when (listp cell)
        (let* ((raw-w (or (cdr (assq 'w cell)) (cdr (assq 'width cell)) 1))
               (width (if (integerp raw-w) raw-w 1))
               (raw-char (or (cdr (assq 'c cell)) (cdr (assq 'char cell))))
               (first-ch (and (stringp raw-char) (> (length raw-char) 0) (aref raw-char 0)))
               (is-jamo (and first-ch
                             (or (<= #x1100 first-ch #x11FF)
                                 (<= #xA960 first-ch #xA97F)
                                 (<= #xD7B0 first-ch #xD7FF)))))
          (unless (and (= width 0) (not is-jamo))
            (let ((char (cond ((null first-ch) " ")
                              ((and (= (length raw-char) 1) (>= first-ch ?\s)) raw-char)
                              (t (replace-regexp-in-string "[\r\n\0]" " " raw-char))))
                  (cell-style (list (or (assq 'f cell) (assq 'fg cell))
                                    (or (assq 'b cell) (assq 'bg cell))
                                    (or (assq 'a cell) (assq 'attrs cell)))))
              (unless (equal cell-style style)
                (setq style cell-style
                      face (vtermrs--server-cell-to-face cell)))
              (when (and current-chars (not (eq face current-face))
                         (not (equal face current-face)))
                (let ((run (apply #'concat (nreverse current-chars))))
                  (push (if current-face (propertize run 'face current-face) run)
                        segments))
                (setq current-chars nil))
              (push char current-chars)
              (setq current-face face))))))
    (when current-chars
      (let ((run (apply #'concat (nreverse current-chars))))
        (push (if current-face (propertize run 'face current-face) run)
              segments)))
    (apply #'concat (nreverse segments))))

(defvar-local vtermrs--server-row-cache nil
  "Cache of rendered rows for diff-based updates.")

(defvar-local vtermrs--server-mouse-modes nil
  "Active DEC mouse tracking modes (1000/1002/1003) reported by server.")

(defvar-local vtermrs--server-mouse-sgr nil
  "Non-nil when DEC Mode 1006 (SGR extended mouse) is enabled in server mode.")

(defvar-local vtermrs--server-mouse-urxvt nil
  "Non-nil when DEC Mode 1015 (URXVT extended mouse) is enabled in server mode.")

(defvar-local vtermrs--server-mouse-utf8 nil
  "Non-nil when DEC Mode 1005 (UTF-8 extended mouse) is enabled in server mode.")

(defvar-local vtermrs--server-mouse-pixel nil
  "Non-nil when DEC Mode 1016 (SGR-Pixels mouse) is enabled in server mode.")

(defvar-local vtermrs--last-mouse-move-pos nil
  "Last `(col . row)' sent for DEC 1003 buttonless mouse motion.")

(defvar-local vtermrs--focus-events-enabled nil
  "Non-nil when DEC Mode 1004 (focus reporting) is enabled.")

(defvar-local vtermrs--focused nil
  "Whether the program knows this terminal as the one with the focus.")

(defvar-local vtermrs--server-bracketed-paste nil
  "Non-nil when DEC Mode 2004 (bracketed paste) is enabled in server mode.")

(defvar-local vtermrs--program-status nil
  "Latest OSC 7501 Program Status plist for this buffer, or nil when cleared.
Keys: `:state', `:kind', `:progress', `:id', `:app', `:title', `:msg'.")

(defvar-local vtermrs--program-status-map nil
  "Alist of active OSC 7501 Program Status entries keyed by ID (string or nil).")

(defcustom vtermrs-program-status-hook nil
  "Hook run when an OSC 7501 Program Status report is received.
Each function is called with one argument: the status plist, or nil on clear."
  :type 'hook
  :group 'vtermrs)

(defvar-local vtermrs--server-deferred-frames nil
  "The merged server frames received during `vtermrs-copy-mode', as a list of one.")

(defvar-local vtermrs--server-padded-row nil
  "Row index padded with trailing spaces by `move-to-column' in server mode.")

(defun vtermrs--server-rows-full-p (is-full-frame rows)
  "Return non-nil if server ROWS represent a full frame (list or vector JSON)."
  (or (eq is-full-frame t)
      (and (not (eq is-full-frame :json-false))
           (let ((first-row (cond
                             ((and (vectorp rows) (> (length rows) 0)) (aref rows 0))
                             ((consp rows) (car rows))
                             (t nil))))
             (and first-row
                  (or (vectorp first-row)
                      (and (listp first-row)
                           (not (assoc 'i first-row)))))))))

(defun vtermrs--server-merge-frames (old new)
  "Return a frame that updates the screen like frame OLD followed by NEW.
Its size is bounded by the number of rows, however many frames are merged."
  (cl-flet ((rows (frame) (append (or (alist-get 'r frame) (alist-get 'rows frame)) nil)))
    (let* ((new-rows (rows new))
           (old-rows (rows old))
           (full (vtermrs--server-rows-full-p (alist-get 'full old) old-rows)))
      (if (or (null old)
              (vtermrs--server-rows-full-p (alist-get 'full new) new-rows))
          new
        (let ((table (make-hash-table)) (merged nil))
          (cl-loop for row in old-rows for i from 0
                   do (cond (full (puthash i row table))
                            ((listp row) (puthash (alist-get 'i row) row table))))
          (dolist (row new-rows)
            (when (listp row) (puthash (alist-get 'i row) row table)))
          (if full
              (setq merged (cl-loop for i below (length old-rows) collect (gethash i table)))
            (maphash (lambda (_ row) (push row merged)) table))
          `((r . ,merged)
            (full . ,(if full t :json-false))
            ,@(cl-remove-if (lambda (field) (memq (car-safe field) '(r rows full))) new)))))))

;; Defined below, with the code for direct mode.
(defvar vtermrs--image-anchor)
(defvar vtermrs--image-screen)
(defvar vtermrs--images)

(defconst vtermrs--server-image-bytes (* 32 1024 1024)
  "Limit for the image data that waits while copy mode is on.")

(defvar-local vtermrs--server-image-events nil
  "Image events that arrived in copy mode, newest first.")

(defvar-local vtermrs--server-image-places nil
  "Places of the images as (NUMBER LINE COL ALT), from the last server frame.")

(defun vtermrs--server-image-event-p (event)
  "Return non-nil if EVENT from the server is about images."
  (and (consp event)
       (member (cdr (assoc 'event_type event)) '("InlineImage" "SixelImage" "KittyImage"))))

(defun vtermrs--server-image-event-place (event)
  "Return the place of the image of EVENT as (NUMBER LINE COL ALT), or nil."
  (pcase (append (cdr (assoc 'place event)) nil)
    (`(,number ,line ,col ,alt) (list number line col (eq alt t)))))

(defun vtermrs--server-image-events (events)
  "Return the EVENTS to handle now, with the image events kept in copy mode.
In copy mode the buffer does not follow the screen, so image events wait."
  (let ((events (append events nil)) (bytes 0))
    (if (not vtermrs-copy-mode)
        (prog1 (nconc (nreverse vtermrs--server-image-events) events)
          (setq vtermrs--server-image-events nil))
      (dolist (event events)
        (when (vtermrs--server-image-event-p event)
          (push event vtermrs--server-image-events)))
      ;; An image that is gone need not wait, unless it can be shown again.
      (setq vtermrs--server-image-events
            (cl-loop for event in vtermrs--server-image-events
                     for place = (vtermrs--server-image-event-place event)
                     do (cl-incf bytes (length (cdr (or (assoc 'source_data event)
                                                        (assoc 'data event)))))
                     while (< bytes vtermrs--server-image-bytes)
                     when (or (null place)
                              (assq (car place) vtermrs--server-image-places)
                              (equal (cdr (assoc 'event_type event)) "KittyImage"))
                     collect event))
      (cl-remove-if #'vtermrs--server-image-event-p events))))

(defun vtermrs--server-note-images (frame)
  "Remember where the images are in FRAME, which need not be shown yet."
  (when-let* ((images (append (cdr (assoc 'im frame)) nil)))
    (setq vtermrs--server-image-places
          (mapcar (lambda (place)
                    (pcase-let ((`(,number ,line ,col ,alt) (append place nil)))
                      (list number line col (eq alt t))))
                  (nth 2 images)))))

;; In server mode the buffer holds lines of the server's scrollback, then the screen.
;; A frame says which lines the server has, and the missing ones are asked for.

(defvar-local vtermrs--server-screen-start nil
  "Marker at the start of the screen, after the scrollback, or nil without one.")

(defvar-local vtermrs--server-history nil
  "The scrollback in the buffer as (EPOCH START END), or nil.
It holds the lines from START up to END, which the server numbers.")

(defvar-local vtermrs--server-history-range nil
  "The scrollback of the server as (EPOCH KEPT START END ALT), from the last frame.
Lines before KEPT are the same as in the epoch before.")

(defvar-local vtermrs--server-history-hidden nil
  "The text of the scrollback while the alternate screen is shown.")

(defvar-local vtermrs--server-history-stale nil
  "Non-nil if the buffer still shows a scrollback that new lines will replace.
A number is that of the line after it, if the new lines only differ in colors.")

(defvar-local vtermrs--server-history-recolored nil
  "The epoch of the scrollback whose lines are asked for again in new colors.")

(defvar-local vtermrs--server-history-places nil
  "Where the text was read that new lines with other wraps will replace.
Each element is (WINDOW START POINT), whose places are from
`vtermrs--server-text-place'.  WINDOW can also be `buffer', with the mark in
place of START.  It is `none' if nobody reads it.")

(defvar-local vtermrs--server-history-parts nil
  "The new lines that arrived while the old ones are shown, last part first.
Each part is (ROWS LINKS WRAPS PROMPTS).  They are shown together, when all are here.")

(defvar-local vtermrs--server-history-requested nil
  "The `vtermrs--server-history-range' of the request that waits for an answer.")

(defvar-local vtermrs--server-exit-message nil
  "A SessionExit message that waits for the last lines of the scrollback.")

(defun vtermrs--server-screen-top ()
  "Return the position where the screen starts."
  (or (and vtermrs--server-screen-start
           (marker-position vtermrs--server-screen-start))
      (point-min)))

(defun vtermrs--server-history-length ()
  "Return the number of scrollback lines in the buffer."
  (count-lines (point-min) (vtermrs--server-screen-top)))

(defun vtermrs--server-change-history (function &optional from-start more)
  "Call FUNCTION, which edits the buffer before the screen.
FROM-START means that it deletes the first lines.
Positions on the screen, of point and windows too, stay on their text.  Those
in the scrollback stay as many lines above the screen if their text goes, or
MORE lines, if that many come after them.  So does the mark."
  (let* ((top (vtermrs--server-screen-top))
         (place (lambda (pos)
                  (cond ((not (integerp pos)) nil)
                        ((>= pos top) (- pos top))
                        (t (let ((line (save-excursion (goto-char pos) (line-beginning-position))))
                             (list (copy-marker pos) (count-lines line top) (- pos line)))))))
         (point (funcall place (point)))
         (cursor (funcall place vtermrs--last-cursor-point))
         (mark (funcall place (mark t)))
         (windows (mapcar (lambda (win)
                            (list win (funcall place (window-start win))
                                  (funcall place (window-point win))))
                          (get-buffer-window-list (current-buffer) nil t)))
         (inhibit-read-only t)
         (inhibit-modification-hooks t))
    (with-silent-modifications
      (save-restriction
        (widen)
        (save-excursion (funcall function))))
    (setq top (vtermrs--server-screen-top))
    (cl-flet ((position (place)
                (pcase place
                  ((pred integerp) (+ top place))
                  (`(,marker ,lines ,column)
                   (prog1 (if (and (< marker top)
                                   (not (and from-start (= marker (point-min)))))
                              (marker-position marker)
                            (save-excursion
                              (goto-char top)
                              (forward-line (- (+ lines (or more 0))))
                              (min (line-end-position) (+ (point) column))))
                     (set-marker marker nil))))))
      (goto-char (position point))
      (when cursor (setq vtermrs--last-cursor-point (position cursor)))
      (when mark (set-marker (mark-marker) (position mark)))
      (pcase-dolist (`(,win ,start ,point) windows)
        (set-window-start win (position start) t)
        (set-window-point win (position point))))))

(defun vtermrs--server-line-starts ()
  "Return a vector of the positions where the lines of the text start.
Rows that the terminal wrapped are one line.  Blank lines at the end are left out."
  (save-excursion
    (goto-char (point-max))
    (skip-chars-backward " \n")
    (let ((end (point))
          (starts (list (point-min))))
      (goto-char (point-min))
      (while (search-forward "\n" end t)
        (unless (get-text-property (1- (point)) 'vtermrs-wrapped)
          (push (point) starts)))
      (vconcat (nreverse starts)))))

(defun vtermrs--server-line-text (starts index)
  "Return the start of the line INDEX of STARTS, without its blanks.
These depend on where the terminal wraps the line."
  (let ((start (aref starts index)))
    (replace-regexp-in-string
     "[ \n]+" ""
     (buffer-substring-no-properties
      start (min (+ start 1000)
                 (if (< (1+ index) (length starts))
                     (aref starts (1+ index))
                   (point-max)))))))

(defun vtermrs--server-text-place (pos starts)
  "Return the place of POS in the text whose lines have STARTS.
It is (MARKER BACK OFFSET TEXT): the line BACK lines before the last one,
which starts with TEXT, and the characters before POS in it, without blanks."
  (let ((index (1- (or (cl-position-if (lambda (start) (> start pos)) starts)
                       (length starts)))))
    (list (copy-marker pos)
          (- (length starts) 1 index)
          (- pos (aref starts index)
             (save-excursion
               (goto-char (aref starts index))
               (let ((blanks 0))
                 (while (< (point) pos)
                   (skip-chars-forward "^ \n" pos)
                   (cl-incf blanks (skip-chars-forward " \n" pos)))
                 blanks)))
          (vtermrs--server-line-text starts index))))

(defun vtermrs--server-find-place (place starts)
  "Return the position of PLACE in the text whose lines have STARTS now."
  (pcase-let* ((`(,_ ,back ,offset ,text) place)
               (count (length starts))
               (guess (max 0 (- count 1 back)))
               ;; Output moves the line up, and a prompt can be drawn anew.
               (index (or (cl-loop for distance from 0 below count
                                   thereis (cl-find-if
                                            (lambda (index)
                                              (and (< -1 index count)
                                                   (equal (vtermrs--server-line-text starts index)
                                                          text)))
                                            (list (- guess distance) (+ guess distance))))
                          guess)))
    (save-excursion
      (goto-char (aref starts index))
      (while (and (> offset 0) (not (eobp)))
        (skip-chars-forward " \n")
        (cl-decf offset (skip-chars-forward "^ \n" (min (point-max) (+ (point) offset)))))
      (when (eolp)
        ;; The rest of the line is in the next row.
        (when (and (not (eobp)) (get-text-property (point) 'vtermrs-wrapped))
          (forward-char)))
      (point))))

(defun vtermrs--server-readers ()
  "Return the windows that show this buffer and do not follow its end."
  (cl-remove-if #'vtermrs--window-at-bottom-p
                (get-buffer-window-list (current-buffer) nil t)))

(defun vtermrs--server-read-p (count)
  "Return non-nil if someone reads the last COUNT lines of the scrollback."
  (and (> count 0)
       (when-let* ((readers (vtermrs--server-readers)))
         (let* ((top (vtermrs--server-screen-top))
                (from (save-excursion
                        (goto-char top)
                        (forward-line (- count))
                        (point))))
           (cl-some (lambda (win)
                      (cl-some (lambda (pos) (and (<= from pos) (< pos top)))
                               (list (window-start win) (window-point win))))
                    readers)))))

(defun vtermrs--server-note-places ()
  "Note where the scrollback is read, before the screen and the wraps change."
  (let ((top (vtermrs--server-screen-top))
        (starts nil))
    (cl-flet ((place (pos)
                (and (integerp pos) (< pos top)
                     (vtermrs--server-text-place
                      pos (or starts (setq starts (vtermrs--server-line-starts)))))))
      (setq vtermrs--server-history-places
            (or (cl-loop for (key start point)
                         in (cons (list 'buffer (mark t) (point))
                                  (mapcar (lambda (win)
                                            (list win (window-start win) (window-point win)))
                                          (vtermrs--server-readers)))
                         for places = (list (place start) (place point))
                         when (or (car places) (cadr places))
                         collect (cons key places))
                'none)))))

(defun vtermrs--server-take-places ()
  "Return the noted places of those who did not move since, and forget them all."
  (let ((places (prog1 vtermrs--server-history-places
                  (setq vtermrs--server-history-places nil))))
    (cl-flet ((still (place pos)
                (and place (eql (marker-position (car place)) pos) place)))
      (unless (eq places 'none)
        (cl-loop for (key start point) in places
                 if (eq key 'buffer)
                 collect (list key (still start (mark t)) (still point (point)))
                 else if (and (window-live-p key)
                              (eq (window-buffer key) (current-buffer)))
                 collect (list key (still start (window-start key))
                               (still point (window-point key))))))))

(defun vtermrs--server-return-to-places (places)
  "Go to PLACES in the new text."
  (when places
    (let ((starts (vtermrs--server-line-starts)))
      (cl-flet ((find (place) (and place (vtermrs--server-find-place place starts))))
        (pcase-dolist (`(,key ,start ,point) places)
          (let ((start (find start))
                (point (find point)))
            (cond
             ((eq key 'buffer)
              (when start (set-marker (mark-marker) start))
              (when point (goto-char point)))
             (t
              (when start
                (set-window-start key (save-excursion (goto-char start)
                                                      (line-beginning-position))
                                  t))
              (when point (set-window-point key point))))))))))

(defun vtermrs--server-append-history (text)
  "Insert TEXT, whole lines, between the scrollback and the screen."
  (unless vtermrs--server-screen-start
    (setq vtermrs--server-screen-start (copy-marker (point-min))))
  (goto-char vtermrs--server-screen-start)
  (insert text)
  (set-marker vtermrs--server-screen-start (point)))

(defun vtermrs--server-forget-history ()
  "Remove the scrollback from the buffer, so that it is asked for again."
  (when vtermrs--server-history
    (vtermrs--server-change-history
     (lambda () (delete-region (point-min) (vtermrs--server-screen-top))) t))
  (vtermrs--server-reset-history))

(defun vtermrs--server-reset-history ()
  "Forget what the buffer has of the scrollback, without a change to its text."
  (setq vtermrs--server-history nil
        vtermrs--server-history-hidden nil
        vtermrs--server-history-stale nil
        vtermrs--server-history-recolored nil
        vtermrs--server-history-places nil
        vtermrs--server-history-parts nil
        vtermrs--server-history-readers nil))

(defun vtermrs--server-show-hidden-history ()
  "Put the scrollback back that was hidden."
  (when-let* ((text vtermrs--server-history-hidden))
    (vtermrs--server-change-history
     (lambda () (vtermrs--server-append-history text)))
    (setq vtermrs--server-history-hidden nil)))

(defun vtermrs--server-return-readers ()
  "Show the lines again that windows showed before the scrollback was hidden.
Return the windows."
  (unless vtermrs--server-history-hidden
    (cl-flet ((line (number)
                (save-excursion
                  (goto-char (point-min))
                  (forward-line (- number (nth 1 vtermrs--server-history) 1))
                  (point))))
      (cl-loop for (win start point) in (prog1 vtermrs--server-history-readers
                                          (setq vtermrs--server-history-readers nil))
               when (and (window-live-p win) (eq (window-buffer win) (current-buffer)))
               do (set-window-start win (line start) t)
               (set-window-point win (line point))
               (when (eq win (selected-window))
                 (goto-char (line point)))
               and collect win))))

(defun vtermrs--server-update-history ()
  "Remove the lines from the buffer that the scrollback of the server lacks.
Hide them all while the alternate screen is shown."
  (pcase-let ((`(,epoch ,kept ,first ,end ,alt) vtermrs--server-history-range))
    (cond
     ((and alt vtermrs--server-history (not vtermrs--server-history-hidden))
      (setq vtermrs--server-history-readers
            (cl-loop for win in (get-buffer-window-list (current-buffer) nil t)
                     when (< (window-start win) (vtermrs--server-screen-top))
                     collect (cons win (mapcar (lambda (pos)
                                                 (+ (nth 1 vtermrs--server-history)
                                                    (line-number-at-pos pos)))
                                               (list (window-start win)
                                                     (window-point win))))))
      (vtermrs--server-change-history
       (lambda ()
         (setq vtermrs--server-history-hidden
               (delete-and-extract-region (point-min) (vtermrs--server-screen-top))))))
     ((not alt)
      (vtermrs--server-show-hidden-history)
      (pcase-let* ((from (max first (- end vtermrs-max-scrollback)))
                   (`(,old-epoch ,old-start ,old-end) vtermrs--server-history)
                   (valid (cond ((eql old-epoch epoch) end)
                                ((eql old-epoch (1- epoch)) (min end kept))))
                   (new-end (and valid (min old-end valid)))
                   (new-start (and valid (max old-start from))))
        (cond
         ;; New lines arrive and need no change yet.
         ((and vtermrs--server-history-stale (eql old-epoch epoch) (<= from old-end end)))
         ((or vtermrs--server-history-stale
              (not (and valid (< new-start new-end)))
              (vtermrs--server-read-p (- old-end new-end)))
          (if (and (< from end) (< (point-min) (vtermrs--server-screen-top)))
              ;; Someone may read the old lines until the new ones are here.
              (setq vtermrs--server-history-stale
                    (cond ((not (eql vtermrs--server-history-recolored epoch)) t)
                          (vtermrs--server-history-stale)
                          (t old-end))
                    vtermrs--server-history-parts nil)
            (vtermrs--server-forget-history))
          (setq vtermrs--server-history (list epoch from from)))
         (t
          (when (or (> new-start old-start) (< new-end old-end))
            (vtermrs--server-change-history
             (lambda ()
               (goto-char (vtermrs--server-screen-top))
               (forward-line (- new-end old-end))
               (delete-region (point) (vtermrs--server-screen-top))
               (goto-char (point-min))
               (forward-line (- new-start old-start))
               (delete-region (point-min) (point)))
             (> new-start old-start)))
          (setq vtermrs--server-history (list epoch new-start new-end)))))))))

(defun vtermrs--server-history-missing-p ()
  "Return non-nil if the server has lines that the buffer lacks."
  (pcase vtermrs--server-history-range
    (`(,epoch ,_ ,first ,end ,alt)
     (and (not alt) (< first end) (> vtermrs-max-scrollback 0)
          (not (and (eql epoch (car vtermrs--server-history))
                    (>= (nth 2 vtermrs--server-history) end)))))))

(defun vtermrs--server-request-history ()
  "Ask the server for the lines that the buffer lacks, unless it was asked."
  (when (and (not vtermrs--server-history-requested)
             (not vtermrs-copy-mode)
             ;; After a change of the theme, the next frame comes first.
             (eql (car vtermrs--server-history) (car vtermrs--server-history-range))
             (vtermrs--server-history-missing-p)
             (process-live-p vtermrs--server-process))
    (setq vtermrs--server-history-requested
          vtermrs--server-history-range)
    (vtermrs--send-to-process
     vtermrs--server-process
     (concat (json-encode `((type . "GetHistory")
                            (session_id . ,vtermrs--session-id)
                            (epoch . ,(car vtermrs--server-history))
                            (start . ,(nth 2 vtermrs--server-history))
                            (end . ,(nth 3 vtermrs--server-history-range))))
             "\n"))))

(defun vtermrs--server-insert-history (start rows links wraps prompts)
  "Take ROWS, the scrollback from line START on, with LINKS, WRAPS and PROMPTS."
  (pcase-let ((`(,epoch ,_ ,end) vtermrs--server-history))
    (when (> start end)
      ;; The server has no longer what comes before.
      (setq vtermrs--server-history-stale (or vtermrs--server-history-stale t)
            vtermrs--server-history-parts nil
            vtermrs--server-history (list epoch start start))))
  (push (list rows links wraps prompts) vtermrs--server-history-parts)
  (cl-incf (nth 2 vtermrs--server-history) (length rows))
  (unless (and vtermrs--server-history-stale (vtermrs--server-history-missing-p))
    (vtermrs--server-show-new-history)))

(defun vtermrs--server-show-new-history ()
  "Show the lines of `vtermrs--server-history-parts', in place of old ones."
  (when vtermrs--server-history-parts
    (let ((parts (nreverse vtermrs--server-history-parts))
          (replace vtermrs--server-history-stale)
          (places (vtermrs--server-take-places)))
      (setq vtermrs--server-history-parts nil
            vtermrs--server-history-stale nil)
      (vtermrs--server-change-history
       (lambda ()
         (when replace
           (delete-region (point-min) (vtermrs--server-screen-top)))
         (pcase-dolist (`(,rows ,links ,wraps ,prompts) parts)
           (let ((beg (copy-marker (vtermrs--server-screen-top))))
             (vtermrs--server-append-history
              (mapconcat (lambda (row) (concat (vtermrs--server-render-row row) "\n"))
                         rows ""))
             (dolist (link links)
               (pcase-let ((`(,row ,col ,text ,uri) (append link nil)))
                 (goto-char beg)
                 (forward-line row)
                 (vtermrs--apply-hyperlink col text uri)))
             (vtermrs--server-mark-wrapped beg wraps)
             (vtermrs--server-mark-prompts beg prompts)
             (set-marker beg nil))))
       replace
       (and (integerp replace)
            (- (nth 2 vtermrs--server-history) replace)))
      (when (eq replace t)
        (vtermrs--server-return-to-places places)))
    (vtermrs--server-update-history)
    (vtermrs--server-note-image-screen)))

(defun vtermrs--server-handle-history (msg)
  "Show the lines of the scrollback in MSG, and ask for the next ones."
  (save-restriction
    (widen)
    (vtermrs--server-handle-history-widened msg)))

(defun vtermrs--server-handle-history-widened (msg)
  "Handle the History message MSG in the whole buffer."
  (let ((rows (append (cdr (assoc 'rows msg)) nil))
        (start (cdr (assoc 'start msg)))
        (asked-for (prog1 vtermrs--server-history-requested
                     (setq vtermrs--server-history-requested nil))))
    ;; The buffer does not change in copy mode, and is asked for again after it.
    (unless vtermrs-copy-mode
      (when (and rows
                 (eql (cdr (assoc 'epoch msg)) (car vtermrs--server-history))
                 (not vtermrs--server-history-hidden)
                 ;; The buffer may have changed since.
                 (eql (cdr (assoc 'asked msg)) (nth 2 vtermrs--server-history)))
        (vtermrs--server-insert-history start rows (append (cdr (assoc 'links msg)) nil)
                                       (cdr (assoc 'wraps msg))
                                       (cdr (assoc 'prompts msg)))
        (when vtermrs--images
          (vtermrs--server-sync-images))
        (vtermrs--show-placeholders))
      ;; Without an answer, a newer frame says what to ask for.
      (cond ((or rows (not (equal asked-for vtermrs--server-history-range)))
             (vtermrs--server-request-history))
            ;; The session is gone.
            (vtermrs--server-exit-message
             (vtermrs--server-show-new-history)
             (setq vtermrs--server-history-range nil)))
      (vtermrs--server-finish-exit))))

(defun vtermrs--server-exit-waits-p ()
  "Return non-nil if something is still to be shown before the exit is handled."
  (or vtermrs-copy-mode
      (and (vtermrs--server-history-missing-p)
           (process-live-p vtermrs--server-process))))

(defun vtermrs--server-handle-exit (msg)
  "Handle the SessionExit message MSG, after everything is shown."
  (let ((code (cdr (assoc 'exit_code msg))))
    (if (integerp code)
        (message "vtermrs: Session exited (exit %d)" code)
      (message "vtermrs: Session exited"))
    (setq vtermrs--server-ended "exited")
    (when-let* ((proc vtermrs--server-process))
      (setq vtermrs--server-process nil)
      (ignore-errors (set-process-filter proc #'ignore))
      (ignore-errors (set-process-sentinel proc #'ignore))
      (if (eq vtermrs-session-on-shell-exit 'keep-until-detach)
          (setq vtermrs--server-ended-process proc)
        (when (process-live-p proc)
          (ignore-errors (delete-process proc)))))
    (vtermrs--server-clear-input-queues)
    (unless vtermrs--server-ended-process
      (vtermrs--tramp-stop-tunnel))
    (when (fboundp 'vtermrs-detached-sync-server-sessions)
      (ignore-errors (vtermrs-detached-sync-server-sessions)))
    (vtermrs--cleanup-exit-status-and-cursor)
    (when (buffer-live-p (current-buffer))
      (vtermrs--run-exit-functions
       (if (integerp code)
           (format "exited with code %d" code)
         "exited")))))

(defun vtermrs--server-finish-exit ()
  "Handle the exit of the session, or ask for the lines it has to wait for."
  (when vtermrs--server-exit-message
    ;; The alternate screen ended with its program.  After a change of the theme
    ;; there may be no frame any more.
    (when (and vtermrs--server-history-range
               (not vtermrs-copy-mode)
               (or (nth 4 vtermrs--server-history-range)
                   (not (eql (car vtermrs--server-history)
                             (car vtermrs--server-history-range)))))
      (setq vtermrs--server-history-range
            (append (cl-subseq vtermrs--server-history-range 0 4) '(nil)))
      (save-restriction
        (widen)
        (vtermrs--server-update-history)
        (vtermrs--server-return-readers)))
    (if (vtermrs--server-exit-waits-p)
        (vtermrs--server-request-history)
      (vtermrs--server-handle-exit (prog1 vtermrs--server-exit-message
                                     (setq vtermrs--server-exit-message nil))))))

(defvar-local vtermrs--server-image-screen nil
  "The line of the first screen row and whether the alternate screen is shown.")

(defun vtermrs--server-note-image-screen ()
  "Note which lines the buffer shows, for the images."
  (pcase-let ((`(,first ,alt) vtermrs--server-image-screen))
    (when first
      (let ((history (vtermrs--server-history-length)))
        (setq vtermrs--image-screen
              (list (- (1+ history) first) (line-number-at-pos (point-max))
                    (1+ history) alt))))))

(defun vtermrs--server-place-links (frame)
  "Set the links of FRAME, just rendered, and note which lines it shows."
  (when-let* ((field (assoc 'l frame)))
    (let ((inhibit-read-only t)
          (inhibit-modification-hooks t))
      (with-silent-modifications
        (save-excursion
          (remove-text-properties
           (vtermrs--server-screen-top) (point-max)
           '(vtermrs-hyperlink nil help-echo nil mouse-face nil follow-link nil keymap nil))
          (dolist (link (append (cdr field) nil))
            (pcase-let ((`(,row ,col ,text ,uri) (append link nil)))
              (goto-char (vtermrs--server-screen-top))
              (when (zerop (forward-line row))
                (vtermrs--apply-hyperlink col text uri))))))))
  (when-let* ((images (append (cdr (assoc 'im frame)) nil)))
    (setq vtermrs--server-image-screen (list (car images) (eq (cadr images) t))))
  (vtermrs--server-note-image-screen))

(defun vtermrs--server-handle-image-event (event)
  "Show the image of EVENT, or do what else it says."
  (cl-flet ((field (name) (cdr (assoc name event))))
    (let* ((place (vtermrs--server-image-event-place event))
           ;; An image that is gone again already is not shown, and one that is
           ;; here, as after a reconnect, not twice.
           (gone (and place
                      (or (not (assq (car place) vtermrs--server-image-places))
                          (cl-some (lambda (image)
                                     (eql (overlay-get (car image) 'vtermrs-server-image)
                                          (car place)))
                                   vtermrs--images))))
           (vtermrs--image-anchor
            (cdr (assq (car place) vtermrs--server-image-places)))
           (last-image (car (last vtermrs--images))))
      (pcase (field 'event_type)
        ((and (or "InlineImage" "SixelImage") (guard gone)) nil)
        ("InlineImage"
         (vtermrs--handle-inline-image
          (field 'name) (field 'source_type) (field 'source_data)
          (field 'width) (field 'height) (eq (field 'preserve_aspect_ratio) t)))
        ("SixelImage"
         (vtermrs--handle-sixel-image (field 'width) (field 'height) (field 'data)))
        ("KittyImage"
         (vtermrs--handle-kitty-image
          (if gone
              ;; Its data can be shown later.
              (if (equal (field 'action) "TransmitAndDisplay") "Transmit" "")
            (field 'action))
          (field 'format) (field 'source_type) (field 'source_data)
          (field 'width) (field 'height) (field 'id) (field 'columns) (field 'rows)
          (field 'placement) (append (field 'source_area) nil)
          (eq (field 'given_id) t) (field 'z))))
      (let ((image (car (last vtermrs--images))))
        (when (and place image (not (eq image last-image)))
          (overlay-put (car image) 'vtermrs-server-image (car place)))))))

(defun vtermrs--server-sync-images ()
  "Put each image where the last frame says, and delete those that are gone."
  (dolist (image vtermrs--images)
    (let ((ov (car image)))
      (pcase (assq (overlay-get ov 'vtermrs-server-image) vtermrs--server-image-places)
        (`(,_ ,line ,col ,alt)
         (setcdr image (list line col alt nil))
         (if-let* ((pos (and (or alt
                                 (>= line (car vtermrs--server-image-screen))
                                 ;; The buffer may lack lines above the screen yet.
                                 (pcase vtermrs--server-history
                                   (`(,_ ,start ,end)
                                    (and (not vtermrs--server-history-stale) (<= start line) (< line end)
                                         (= end (car vtermrs--server-image-screen))))))
                             (vtermrs--image-position line alt))))
             (move-overlay ov pos pos (current-buffer))
           (delete-overlay ov)))
        (_ (vtermrs--delete-image image))))))

(defvar-local vtermrs--server-frame-title nil
  "Title carried by the last rendered server frame.")

(defvar-local vtermrs--server-frame-directory nil
  "Directory carried by the last rendered server frame.")

(defun vtermrs--server-show-screen (windows)
  "Show the whole screen, and no scrollback, in those of WINDOWS where it fits."
  (let* ((top (vtermrs--server-screen-top))
         (lines (count-lines top (point-max))))
    (dolist (win windows)
      (when (and (window-live-p win)
                 (/= (window-start win) top)
                 (>= (window-body-height win) lines))
        (set-window-start win top t)))))

(defun vtermrs--server-render-frame (frame events &optional replay)
  "Render FRAME and handle EVENTS, also while the buffer is narrowed.
REPLAY is as in `vtermrs--server-render-frame-widened'."
  (save-restriction
    (widen)
    (vtermrs--server-render-frame-widened frame events replay)))

(defun vtermrs--server-render-frame-widened (frame events replay)
  "Render FRAME data and process EVENTS from server.
Supports diff-based updates: only changed rows are sent.
When `vtermrs-copy-mode' is active, freezes the buffer and queues FRAME
for replay on exit while still applying non-buffer-mutating metadata.
When REPLAY is non-nil, skips re-invoking title/directory hooks that
already fired when FRAME first arrived."
  (when frame
    (let* ((rows (or (cdr (assoc 'r frame)) (cdr (assoc 'rows frame))))
           (cursor-row (or (cdr (assoc 'cr frame)) (cdr (assoc 'cursor_row frame))))
           (cursor-col (or (cdr (assoc 'cc frame)) (cdr (assoc 'cursor_col frame))))
           (cursor-visible (or (cdr (assoc 'cv frame)) (cdr (assoc 'cursor_visible frame))))
           (title (or (cdr (assoc 't frame)) (cdr (assoc 'title frame))))
           (directory (or (cdr (assoc 'd frame)) (cdr (assoc 'directory frame))))
           (num-rows (or (cdr (assoc 'nr frame)) (cdr (assoc 'num_rows frame))))
           (num-cols (or (cdr (assoc 'nc frame)) (cdr (assoc 'num_cols frame))))
           (is-full-frame (cdr (assoc 'full frame)))
           (has-cv (or (assoc 'cv frame) (assoc 'cursor_visible frame)))
           (visible-p (if has-cv
                          (and cursor-visible (not (eq cursor-visible :json-false)))
                        vtermrs--cursor-visible)))
      (when-let* ((history (append (cdr (assoc 'h frame)) nil)))
        (setq vtermrs--server-history-range
              (append (cl-subseq history 0 4) (list (eq (nth 4 history) t)))))
      ;; Every frame repeats the title and directory.  Apply them only on change
      ;; so they do not undo `rename-buffer' or `cd' done by the user.
      (unless replay
        (when (and title (not (equal title vtermrs--server-frame-title)))
          (setq vtermrs--server-frame-title title)
          (condition-case err
              (vtermrs--handle-window-title-changed title)
            (error (message "vtermrs: Title hook error: %s" (error-message-string err)))))
        (when (and (buffer-live-p (current-buffer))
                   directory (stringp directory) (> (length directory) 0)
                   (not (equal directory vtermrs--server-frame-directory)))
          (setq vtermrs--server-frame-directory directory)
          (condition-case err
              (vtermrs--handle-directory-changed directory t)
            (error (message "vtermrs: Directory hook error: %s" (error-message-string err))))))
      (when (buffer-live-p (current-buffer))
        (when has-cv
          (vtermrs--handle-cursor-visibility visible-p))
        (if vtermrs-copy-mode
            (setq vtermrs--server-deferred-frames
                  (list (vtermrs--server-merge-frames
                         (car vtermrs--server-deferred-frames) frame)))
          (let* ((selected-win (let ((w (selected-window)))
                                 (and (window-live-p w)
                                      (eq (window-buffer w) (current-buffer))
                                      w)))
                 (selected-was-at-bottom (and selected-win
                                              (vtermrs--window-at-bottom-p selected-win)))
                 (at-bottom-wins (cl-remove-if-not #'vtermrs--window-at-bottom-p
                                                   (get-buffer-window-list (current-buffer) nil t)))
                 (show-screen (or selected-was-at-bottom vtermrs--scroll-to-bottom-pending))
                 (inhibit-read-only t)
                 (inhibit-modification-hooks t)
                 saved-pt reading)
            (when (= (point-min) (point-max))
              (vtermrs--server-reset-history))
            (when vtermrs--server-history-range
              (vtermrs--server-update-history))
            (dolist (win (vtermrs--server-return-readers))
              (setq at-bottom-wins (delq win at-bottom-wins))
              (when (eq win selected-win)
                (setq selected-was-at-bottom nil
                      show-screen nil)))
            (when (and (eq vtermrs--server-history-stale t)
                       (not vtermrs--server-history-places))
              (vtermrs--server-note-places))
            ;; Someone who reads the scrollback stays there.
            (setq saved-pt (point)
                  reading (and selected-win (not show-screen)
                               (< (min saved-pt (window-start selected-win))
                                  (vtermrs--server-screen-top))))
            (save-restriction
              (narrow-to-region (vtermrs--server-screen-top) (point-max))
              (when rows
                (unless vtermrs--server-row-cache
                  (setq vtermrs--server-row-cache (make-hash-table :test 'eql)))
                (if (vtermrs--server-rows-full-p is-full-frame rows)
                    (progn
                      (clrhash vtermrs--server-row-cache)
                      (setq vtermrs--server-padded-row nil)
                      (remove-overlays (point-min) (point-max) 'vtermrs t)
                      (delete-region (point-min) (point-max))
                      (let ((total-rows (length rows)))
                        (dotimes (i total-rows)
                          (let* ((row-data (if (vectorp rows) (aref rows i) (nth i rows)))
                                 (cells (if (and (listp row-data) (assoc 'c row-data))
                                            (cdr (assoc 'c row-data))
                                          row-data))
                                 (rendered (vtermrs--server-render-row cells)))
                            (puthash i rendered vtermrs--server-row-cache)
                            (insert rendered)
                            (when (< i (1- total-rows))
                              (insert "\n"))))))
                  (let ((total-rows (max 0 (min 500 (if (integerp num-rows) num-rows 24))))
                        (safe-cols (max 0 (min 1000 (if (integerp num-cols) num-cols 80)))))
                    (cond
                     ((= (hash-table-count vtermrs--server-row-cache) 0)
                      (setq vtermrs--server-padded-row nil)
                      (remove-overlays (point-min) (point-max) 'vtermrs t)
                      (delete-region (point-min) (point-max))
                      (dotimes (i total-rows)
                        (puthash i (make-string safe-cols ?\s) vtermrs--server-row-cache)
                        (insert (make-string safe-cols ?\s))
                        (when (< i (1- total-rows))
                          (insert "\n"))))
                     ;; Recover full screen from cache if buffer was externally erased
                     ((= (point-min) (point-max))
                      (dotimes (i total-rows)
                        (insert (or (gethash i vtermrs--server-row-cache)
                                    (make-string safe-cols ?\s)))
                        (when (< i (1- total-rows))
                          (insert "\n")))))
                    ;; Trim ghost rows & stale cache keys when terminal height shrinks
                    (let ((stale-keys nil))
                      (maphash (lambda (k _v)
                                 (when (and (integerp k) (>= k total-rows))
                                   (push k stale-keys)))
                               vtermrs--server-row-cache)
                      (dolist (k stale-keys)
                        (remhash k vtermrs--server-row-cache)))
                    (save-excursion
                      (goto-char (point-min))
                      (when (and (> total-rows 0)
                                 (= (forward-line (1- total-rows)) 0)
                                 (bolp))
                        (let ((trim-start (line-end-position)))
                          (when (< trim-start (point-max))
                            (remove-overlays trim-start (point-max) 'vtermrs t)
                            (delete-region trim-start (point-max))))))
                    ;; Ensure buffer has at least total-rows lines when terminal height grows
                    (when (> total-rows 0)
                      (save-excursion
                        (goto-char (point-min))
                        (let* ((rem (forward-line (1- total-rows)))
                               (missing (if (and (eobp) (not (bolp))) (1+ rem) rem)))
                          (when (> missing 0)
                            (goto-char (point-max))
                            (insert (make-string missing ?\n))))))
                    (let ((rows-list (if (vectorp rows) (append rows nil) rows)))
                      (dolist (row-data rows-list)
                        (when (listp row-data)
                          (let* ((row-idx (cdr (assoc 'i row-data)))
                                 (cells (cdr (assoc 'c row-data)))
                                 (rendered (vtermrs--server-render-row cells)))
                            (when (and (integerp row-idx) (>= row-idx 0) (< row-idx total-rows))
                              (puthash row-idx rendered vtermrs--server-row-cache)
                              (save-excursion
                                (goto-char (point-min))
                                (let* ((rem (forward-line row-idx))
                                       (missing (if (and (eobp) (not (bolp))) (1+ rem) rem)))
                                  (when (> missing 0)
                                    (goto-char (point-max))
                                    (insert (make-string missing ?\n))))
                                (let ((line-start (point))
                                      (line-end (line-end-position)))
                                  (remove-overlays line-start line-end 'vtermrs t)
                                  (delete-region line-start line-end)
                                  (insert rendered)))))))))))
              ;; Always restore any previously cursor-padded row before cursor positioning
              ;; so moving left on the same row never leaves stale trailing spaces.
              (when (integerp vtermrs--server-padded-row)
                (let ((cached (and vtermrs--server-row-cache
                                   (gethash vtermrs--server-padded-row vtermrs--server-row-cache))))
                  (when (stringp cached)
                    (save-excursion
                      (goto-char (point-min))
                      (when (and (= (forward-line vtermrs--server-padded-row) 0)
                                 (bolp))
                        (let ((ls (point))
                              (le (line-end-position)))
                          (remove-overlays ls le 'vtermrs t)
                          (delete-region ls le)
                          (insert cached))))))
                (setq vtermrs--server-padded-row nil)))
            (cond
             ((and visible-p
                   (integerp cursor-row) (integerp cursor-col)
                   (>= cursor-row 0) (>= cursor-col 0))
              (let ((max-col (max 0 (min 1000 (if (integerp num-cols) num-cols 1000)))))
                (goto-char (vtermrs--server-screen-top))
                (when (and (= (forward-line cursor-row) 0) (bolp))
                  (let ((old-end (line-end-position)))
                    (move-to-column (min cursor-col max-col) t)
                    (when (> (line-end-position) old-end)
                      (setq vtermrs--server-padded-row cursor-row))))
                (setq vtermrs--server-cursor-point (point))
                (vtermrs--sync-windows-to-cursor (point) selected-was-at-bottom (or at-bottom-wins 'none))))
             ((not visible-p)
              ;; Cursor hidden: keep stationary at saved-pt across consecutive hidden frames
              ;; (e.g. vim mid-redraw ?25l), or stay at the top of the screen when there (htop).
              (let ((park-pt (min (max saved-pt (vtermrs--server-screen-top)) (point-max))))
                (goto-char park-pt)
                (vtermrs--sync-windows-to-cursor park-pt selected-was-at-bottom (or at-bottom-wins 'none)))))
            (when reading
              (goto-char (min saved-pt (point-max))))
            (vtermrs--server-show-screen
             (if show-screen (cl-adjoin selected-win at-bottom-wins) at-bottom-wins)))))))
  (when (and frame (buffer-live-p (current-buffer)) (not vtermrs-copy-mode))
    (vtermrs--server-place-links frame)
    (with-silent-modifications
      (save-excursion
        (remove-text-properties (vtermrs--server-screen-top) (point-max)
                                '(vtermrs-wrapped nil vtermrs-prompt nil))
        (vtermrs--server-mark-wrapped (vtermrs--server-screen-top) (cdr (assoc 'w frame)))
        (vtermrs--server-mark-prompts (vtermrs--server-screen-top) (cdr (assoc 'p frame))))))
  (when (and frame (buffer-live-p (current-buffer)) (not replay))
    (vtermrs--server-note-images frame))
  (when (and frame (buffer-live-p (current-buffer)))
    (vtermrs--server-request-history))
  (when (buffer-live-p (current-buffer))
    ;; A new image can be where another one was before this frame.
    (when (and vtermrs--images vtermrs--image-screen (not vtermrs-copy-mode))
      (vtermrs--server-sync-images))
    (let ((rang-bell nil)
          ;; A command of the shell or a hook may switch to another buffer.
          (buf (current-buffer)))
      (dolist (event (vtermrs--server-image-events events))
        (when (and (listp event) (buffer-live-p buf))
          (condition-case err
              (with-current-buffer buf
                (pcase (cdr (assoc 'event_type event))
                  ((guard (vtermrs--server-image-event-p event))
                   (vtermrs--server-handle-image-event event))
                  ("Bell"
                   (unless rang-bell
                     (setq rang-bell t)
                     (when vtermrs-enable-bell
                       (ding))))
                  ("TitleChanged"
                   (vtermrs--handle-window-title-changed (cdr (assoc 'title event))))
                  ("DirectoryChanged"
                   (vtermrs--handle-directory-changed (cdr (assoc 'path event)) t))
                  ("ClipboardSet"
                   (let* ((sel-raw (cdr (assoc 'selection event)))
                          (sel (cond
                                ((member sel-raw '("p" "primary")) 'primary)
                                ((member sel-raw '("cp" "pc" "both")) 'both)
                                ((member sel-raw '("c" "clipboard")) 'clipboard)
                                (t (or (bound-and-true-p vtermrs-osc52-clipboard-selection)
                                       'clipboard)))))
                     (vtermrs--handle-clipboard-set sel (cdr (assoc 'data event)))))
                  ("MouseModeChanged"
                   (let* ((mode (cdr (assoc 'mode event)))
                          (enabled (cdr (assoc 'enabled event)))
                          (active (and enabled (not (eq enabled :json-false)))))
                     (cond
                      ((memq mode '(1000 1002 1003))
                       (if active
                           (cl-pushnew mode vtermrs--server-mouse-modes)
                         (setq vtermrs--server-mouse-modes
                               (delq mode vtermrs--server-mouse-modes)))
                       (setq vtermrs--server-mouse-enabled
                             (not (null vtermrs--server-mouse-modes)))
                       (vtermrs--sync-any-event-tracking))
                      ((eq mode 1005)
                       (setq vtermrs--server-mouse-utf8 active))
                      ((eq mode 1006)
                       (setq vtermrs--server-mouse-sgr active))
                      ((eq mode 1015)
                       (setq vtermrs--server-mouse-urxvt active))
                      ((eq mode 1016)
                       (setq vtermrs--server-mouse-pixel active)))))
                  ("ProgramStatus"
                   (vtermrs--handle-program-status
                    (cdr (assoc 'state event))
                    (cdr (assoc 'kind event))
                    (cdr (assoc 'progress event))
                    (cdr (assoc 'id event))
                    (cdr (assoc 'app event))
                    (cdr (assoc 'title event))
                    (cdr (assoc 'msg event))))
                  ("FocusEventsChanged"
                   (let ((en (cdr (assoc 'enabled event))))
                     (vtermrs--set-focus-events
                      (and en (not (eq en :json-false))))))
                  ("BracketedPasteChanged"
                   (let ((en (cdr (assoc 'enabled event))))
                     (setq vtermrs--server-bracketed-paste
                           (and en (not (eq en :json-false))))))
                  ("ApplicationCursorKeysChanged"
                   (let ((en (cdr (assoc 'enabled event))))
                     (setq vtermrs--server-app-cursor
                           (and en (not (eq en :json-false))))))
                  ("KittyKeyboardFlagsChanged"
                   (let ((fl (cdr (assoc 'flags event))))
                     (setq vtermrs--server-kitty-keyboard-flags
                           (if (integerp fl) fl 0))))
                  ("Notification"
                   (vtermrs--handle-notification (cdr (assoc 'title event))
                                                 (cdr (assoc 'body event))))
                  ("EmacsShellCommand"
                   (vtermrs--handle-emacs-shell-command
                    (cdr (assoc 'command event)) (append (cdr (assoc 'args event)) nil)))
                  ("UserVarChanged"
                   (vtermrs--handle-user-var-changed (cdr (assoc 'name event))
                                                     (cdr (assoc 'value event))))
                  ("IconNameChanged"
                   (vtermrs--handle-icon-name-changed (cdr (assoc 'name event))))
                  ("AttentionRequest"
                   (vtermrs--handle-attention-request (eq (cdr (assoc 'urgent event)) t)))
                  ("Progress"
                   (vtermrs--handle-progress (intern (cdr (assoc 'state event)))
                                             (cdr (assoc 'percent event))))
                  ("ShellIntegration"
                   (vtermrs--note-shell-mark (intern (cdr (assoc 'mark event)))
                                             (cdr (assoc 'exit_code event))))
                  ("BadgeChanged"
                   (vtermrs--handle-badge-changed (cdr (assoc 'badge event))))
                  ("ColorChanged"
                   (pcase (cdr (assoc 'target event))
                     ((and target (or "foreground" "background" "cursor"))
                      (vtermrs--handle-color-changed (intern target) nil
                                                     (cdr (assoc 'color event))))))
                  ("CursorShapeChanged"
                   (let ((shape (cdr (assoc 'shape event))))
                     (when (stringp shape)
                       (vtermrs--handle-cursor-shape-changed (intern shape)))))
                  ("ClipboardQuery"
                   (when vtermrs-enable-osc52-clipboard-read
                     (let* ((sel-raw (cdr (assoc 'selection event)))
                            (sel (cond
                                  ((equal sel-raw "primary") "p")
                                  ((equal sel-raw "clipboard") "c")
                                  ((equal sel-raw "both") "cp")
                                  ((and (stringp sel-raw)
                                        (string-match-p "\\`[cps0-7]+\\'" sel-raw))
                                   sel-raw)
                                  (t "c")))
                            (text (or (when (display-graphic-p)
                                        (ignore-errors
                                          (cond
                                           ((equal sel "p")
                                            (gui-get-selection 'PRIMARY 'UTF8_STRING))
                                           ((equal sel "cp")
                                            (or (gui-get-selection 'CLIPBOARD 'UTF8_STRING)
                                                (gui-get-selection 'PRIMARY 'UTF8_STRING)))
                                           (t
                                            (gui-get-selection 'CLIPBOARD 'UTF8_STRING)))))
                                      (ignore-errors (current-kill 0 t))))
                            (b64 (if (stringp text)
                                     (base64-encode-string
                                      (encode-coding-string text 'utf-8) t)
                                   "")))
                       (vtermrs--server-send-input
                        (format "\e]52;%s;%s\e\\" sel b64)))))))
            (error
             (message "vtermrs: Server event handler error: %s"
                      (error-message-string err))))))))
  (when (and vtermrs--images vtermrs--image-screen (not vtermrs-copy-mode))
    (vtermrs--server-sync-images))
  (vtermrs--show-placeholders))

(defun vtermrs--server-sentinel (proc event)
  "Sentinel for server connection.
PROC is the network process, EVENT describes what happened."
  (when-let* ((buf (process-buffer proc)))
    (when (buffer-live-p buf)
      (with-current-buffer buf
        (when (eq proc vtermrs--server-process)
          (ignore-errors (set-process-filter proc nil))
          (vtermrs--server-connection-lost
           (format "Server connection %s" (string-trim event))))))))

(defun vtermrs--server-connection-lost (message)
  "Handle the end of the connection, which MESSAGE tells the user.
An exit of the session that waits needs no connection."
  (setq vtermrs--server-process nil)
  (if vtermrs--server-exit-message
      (vtermrs--server-finish-exit)
    (message "vtermrs: %s" message)
    (setq vtermrs--server-ended "disconnected")
    (force-mode-line-update)
    (vtermrs--server-clear-input-queues)
    (vtermrs--cleanup-exit-status-and-cursor)))

(defvar-local vtermrs--server-input-seq 0
  "Monotonic sequence counter for server-mode Input messages.")

(defvar-local vtermrs--server-in-flight-inputs nil
  "Alist of (SEQ . BYTES-VEC) for unacknowledged server-mode Input messages.")

(defconst vtermrs--server-max-retry-inputs 256
  "Maximum queued server-mode input packets retained for PTY_BUSY retry.")

(defconst vtermrs--server-max-retry-attempts 400
  "Maximum consecutive 25ms retry ticks without progress (~10s) before dropping stuck inputs.")

(defvar-local vtermrs--server-retry-inputs nil
  "Ascending-SEQ alist of (SEQ . BYTES-VEC) waiting for retry after PTY_BUSY.")

(defvar-local vtermrs--server-retry-timer nil
  "Timer scheduled to retry server-mode inputs after PTY_BUSY.")

(defvar-local vtermrs--server-retry-attempts 0
  "Consecutive retry ticks without progress for `vtermrs--server-retry-inputs'.")

(defun vtermrs--server-clear-input-queues ()
  "Cancel pending server-mode input retry timer and clear in-flight queues."
  (when (timerp vtermrs--server-retry-timer)
    (cancel-timer vtermrs--server-retry-timer))
  (setq vtermrs--server-retry-timer nil
        vtermrs--server-in-flight-inputs nil
        vtermrs--server-retry-inputs nil
        vtermrs--server-retry-attempts 0))

(defun vtermrs--server-input-line (seq bytes)
  "Return the Input message with SEQ and BYTES, a string or a vector, for the server.
The module does this without an object for each byte."
  (or (and (stringp bytes)
           (fboundp 'vtermrs--server-input-message)
           ;; It refuses bytes that are no UTF-8.
           (ignore-errors
             (vtermrs--server-input-message vtermrs--session-id seq bytes)))
      (let ((msg `((type . "Input")
                   (session_id . ,vtermrs--session-id)
                   (data . ,(if (stringp bytes)
                                (vconcat (encode-coding-string bytes 'utf-8))
                              bytes))
                   (seq . ,seq))))
        ;; `json-encode' takes about 0.1 s for a full packet.
        (concat (if (fboundp 'json-serialize) (json-serialize msg) (json-encode msg))
                "\n"))))

(defun vtermrs--server-send-input-packet (seq bytes)
  "Transmit a single Input packet with SEQ and BYTES, a string or a vector."
  (when (and vtermrs--server-process
             (or (not (processp vtermrs--server-process))
                 (process-live-p vtermrs--server-process))
             vtermrs--session-id)
    (push (cons seq bytes) vtermrs--server-in-flight-inputs)
    (vtermrs--send-to-process vtermrs--server-process
                              (vtermrs--server-input-line seq bytes))))

(defun vtermrs--server-flush-input-retries ()
  "Flush queued server-mode retry inputs in ascending sequence order."
  (when (timerp vtermrs--server-retry-timer)
    (cancel-timer vtermrs--server-retry-timer)
    (setq vtermrs--server-retry-timer nil))
  (let ((connected (and vtermrs--server-process
                        (or (not (processp vtermrs--server-process))
                            (process-live-p vtermrs--server-process))
                        vtermrs--session-id))
        (sent nil))
    (if (not connected)
        (vtermrs--server-clear-input-queues)
      (while (and vtermrs--server-retry-inputs
                  (< (length vtermrs--server-in-flight-inputs) 64))
        (let ((next (pop vtermrs--server-retry-inputs)))
          (vtermrs--server-send-input-packet (car next) (cdr next))
          (setq sent t)))
      (cond
       ((null vtermrs--server-retry-inputs)
        (setq vtermrs--server-retry-attempts 0))
       (sent
        (setq vtermrs--server-retry-attempts 0)
        (vtermrs--server-schedule-input-retry))
       (t
        (setq vtermrs--server-retry-attempts (1+ vtermrs--server-retry-attempts))
        (if (>= vtermrs--server-retry-attempts vtermrs--server-max-retry-attempts)
            (progn
              (message "vtermrs: Dropping %d stalled server input packet(s) after retry timeout"
                       (length vtermrs--server-retry-inputs))
              ;; The server accepts nothing else before the packet it rejected
              ;; first, so the next input has to take its number.
              (setq vtermrs--server-input-seq (1- (caar vtermrs--server-retry-inputs)))
              (vtermrs--server-clear-input-queues))
          (vtermrs--server-schedule-input-retry)))))))

(defun vtermrs--server-schedule-input-retry ()
  "Schedule a short timer to retry queued server-mode inputs."
  (unless (timerp vtermrs--server-retry-timer)
    (let ((buf (current-buffer)))
      (setq vtermrs--server-retry-timer
            (run-at-time 0.025 nil
                         (lambda ()
                           (when (buffer-live-p buf)
                             (with-current-buffer buf
                               (setq vtermrs--server-retry-timer nil)
                               (vtermrs--server-flush-input-retries)))))))))

(defconst vtermrs--server-input-chunk-bytes 65536
  "Maximum raw byte count per server-mode Input JSON message.
Keeps serialized JSON well below the server's 16 MiB line limit (R29-M01).")

(defun vtermrs--server-send-input (data)
  "Send input DATA to the server with chunking, backpressure, and lossless retry.
DATA can be a string or a list of bytes.  Input that does not fit in the queue
is refused as a whole."
  (if (not (and vtermrs--server-process
                (or (not (processp vtermrs--server-process))
                    (process-live-p vtermrs--server-process))
                vtermrs--session-id))
      (when vtermrs--server-ended
        (message "vtermrs: Session %s; input ignored%s" vtermrs--server-ended
                 (if (equal vtermrs--server-ended "disconnected")
                     " (M-x vtermrs-server-reconnect)"
                   ""))
        nil)
    (let* ((bytes (if (stringp data) data (vconcat data)))
           (total (length bytes))
           (size (if (stringp data) (string-bytes data) total))
           ;; How many elements surely make a packet of about that size.
           (step (max 1 (/ (* vtermrs--server-input-chunk-bytes total) (max 1 size))))
           (queued (length vtermrs--server-retry-inputs))
           (room (+ (if (> queued 0)
                        0
                      (max 0 (- 64 (length vtermrs--server-in-flight-inputs))))
                    (max 0 (- vtermrs--server-max-retry-inputs queued))))
           (offset 0))
      (when (> total (* room step))
        (message "vtermrs: Input of %d bytes does not fit in the queue; nothing sent" size)
        (setq offset total))
      (while (< offset total)
        (let* ((end (min total (+ offset step)))
               (chunk (if (and (= offset 0) (= end total))
                          bytes
                        (substring bytes offset end)))
               (seq (setq vtermrs--server-input-seq (1+ vtermrs--server-input-seq))))
          (setq offset end)
          (if (or vtermrs--server-retry-inputs
                  (>= (length vtermrs--server-in-flight-inputs) 64))
              (progn
                (setq vtermrs--server-retry-inputs
                      (append vtermrs--server-retry-inputs (list (cons seq chunk))))
                (vtermrs--server-schedule-input-retry))
            (condition-case nil
                (vtermrs--server-send-input-packet seq chunk)
              (quit
               ;; The program must not take what comes next for a part of the paste.
               (when (and (< offset total) (stringp data)
                          (string-suffix-p "\e[201~" data)
                          (process-live-p vtermrs--server-process))
                 (setq vtermrs--server-input-seq (1+ vtermrs--server-input-seq))
                 (vtermrs--server-send-input-packet vtermrs--server-input-seq "\e[201~"))
               (signal 'quit nil)))))))))

(defun vtermrs--server-send-resize (rows cols)
  "Send resize request to server with ROWS and COLS."
  (when (and vtermrs--server-process
             (or (not (processp vtermrs--server-process))
                 (process-live-p vtermrs--server-process))
             vtermrs--session-id)
    (vtermrs--send-to-process
     vtermrs--server-process
     (concat (json-encode `((type . "Resize")
                            (session_id . ,vtermrs--session-id)
                            (rows . ,rows)
                            (cols . ,cols)))
             "\n"))))

;;; ============================================================
;;; Session List UI & Command Bar
;;; ============================================================

(defface vtermrs-command-bar-face
  '((t :inherit header-line :extend t))
  "Face for the top command bar in vtermrs list buffers."
  :group 'vtermrs)

(defface vtermrs-command-bar-key-face
  '((t :inherit (font-lock-keyword-face vtermrs-command-bar-face) :weight bold))
  "Face for key hints inside the vtermrs top command bar."
  :group 'vtermrs)

(defvar-local vtermrs--command-bar-overlay nil
  "Overlay displaying the top command bar in vtermrs list buffers.")

(defvar-local vtermrs--command-bar-reinstaller nil
  "Zero-arg function called after `tabulated-list-print' to preserve the command bar.")

(defun vtermrs--after-tabulated-list-print (&rest _args)
  "Reinstall top command bar overlay after `tabulated-list-print' erases the buffer."
  (when (functionp vtermrs--command-bar-reinstaller)
    (funcall vtermrs--command-bar-reinstaller)))

(advice-add 'tabulated-list-print :after #'vtermrs--after-tabulated-list-print)

(defun vtermrs--make-command-bar-string (items &optional prefix-text)
  "Build a propertized clickable command bar string from ITEMS.
Each element of ITEMS is (KEY LABEL COMMAND).
Optional PREFIX-TEXT is displayed before the items."
  (let* ((parts
          (mapcar
           (lambda (item)
             (pcase-let ((`(,key ,label ,cmd) item))
               (let ((map (make-sparse-keymap)))
                 (define-key map [mouse-1]
                   (lambda (event)
                     (interactive "e")
                     (when (mouse-event-p event)
                       (select-window (posn-window (event-start event))))
                     (call-interactively cmd)))
                 (propertize
                  (concat
                   (propertize (format "[%s]" key) 'face 'vtermrs-command-bar-key-face)
                   (propertize (format " %s" label) 'face 'vtermrs-command-bar-face))
                  'mouse-face 'highlight
                  'keymap map
                  'help-echo (format "mouse-1 / %s: %s" key cmd)))))
           items))
         (body (mapconcat #'identity parts (propertize "  " 'face 'vtermrs-command-bar-face)))
         (prefix (if (and (stringp prefix-text) (not (string-empty-p prefix-text)))
                     (propertize (concat " " prefix-text " │ ") 'face 'vtermrs-command-bar-face)
                   (propertize " " 'face 'vtermrs-command-bar-face)))
         (sep (propertize (concat (make-string 78 ?─) "\n") 'face 'shadow)))
    (concat prefix body (propertize "\n" 'face 'vtermrs-command-bar-face) sep)))

(defun vtermrs--install-command-bar (items &optional prefix-text)
  "Install or refresh the top command bar overlay in the current buffer.
ITEMS is a list of (KEY LABEL COMMAND) entries."
  (when (overlayp vtermrs--command-bar-overlay)
    (delete-overlay vtermrs--command-bar-overlay))
  (let ((ov (make-overlay (point-min) (point-min) (current-buffer) nil nil)))
    (overlay-put ov 'vtermrs-command-bar t)
    (overlay-put ov 'before-string
                 (vtermrs--make-command-bar-string items prefix-text))
    (setq vtermrs--command-bar-overlay ov)
    ov))

(defun vtermrs--session-list-command-bar-items ()
  "Return top command bar items for `vtermrs-session-list-mode'."
  '(("RET" "Attach" vtermrs-session-attach)
    ("n" "New" vtermrs-session-new)
    ("!" "Detached Cmd" vtermrs-session-detached-command)
    ("D" "Detached List" vtermrs-session-detached-list)
    ("d" "Kill" vtermrs-session-kill)
    ("g" "Refresh" vtermrs-list-sessions)
    ("q" "Quit" quit-window)))

(declare-function vtermrs-detached-shell-command "vtermrs-detached")
(declare-function vtermrs-detached-list-sessions "vtermrs-detached")
(declare-function vtermrs-detached-sync-server-sessions "vtermrs-detached")

(defun vtermrs-session-detached-command ()
  "Run a detached command from the vtermrs session list."
  (interactive)
  (require 'vtermrs-detached)
  (call-interactively #'vtermrs-detached-shell-command))

(defun vtermrs-session-detached-list ()
  "Open the detached session list from the vtermrs session list."
  (interactive)
  (require 'vtermrs-detached)
  (call-interactively #'vtermrs-detached-list-sessions))

(defvar-local vtermrs--session-list-backend nil
  "Session backend (`server', `tmux', or `zellij') that populated the current `*vtermrs-sessions*' buffer.")

;;;###autoload
(defun vtermrs-list-sessions ()
  "Show available sessions in a buffer."
  (interactive)
  (if (and (not vtermrs-enable-session-management)
           (not (vtermrs--session-server-running-p)))
      (user-error "Session management not enabled and no vtermrs server running")
    (let* ((detected (vtermrs--get-session-backend))
           (resolved-backend nil)
           (sessions (cond
                      ((memq vtermrs-session-backend '(tmux zellij))
                       (setq resolved-backend vtermrs-session-backend)
                       (let ((vtermrs-enable-session-management t))
                         (vtermrs-list-all-sessions)))
                      ((eq detected 'server)
                       (setq resolved-backend 'server)
                       (vtermrs--session-server-list-sessions))
                      (t
                       (let ((srv (let ((inhibit-message t))
                                    (vtermrs--session-server-list-sessions))))
                         (if srv
                             (progn
                               (setq resolved-backend 'server)
                               srv)
                           (when (memq detected '(tmux zellij))
                             (setq resolved-backend detected)
                             (let ((vtermrs-enable-session-management t)
                                   (vtermrs-session-backend detected))
                               (vtermrs-list-all-sessions)))))))))
      (with-current-buffer (get-buffer-create "*vtermrs-sessions*")
        (vtermrs-session-list-mode)
        (setq vtermrs--session-list-backend (or resolved-backend detected 'server))
        (setq tabulated-list-entries
              (mapcar #'vtermrs--session-to-entry sessions))
        (setq vtermrs--command-bar-reinstaller
              (lambda ()
                (vtermrs--install-command-bar
                 (vtermrs--session-list-command-bar-items)
                 (format "Sessions (%d)" (length tabulated-list-entries)))))
        (tabulated-list-print t)
        (switch-to-buffer (current-buffer)))
      (when (null sessions)
        (message "No sessions available")))))

(defun vtermrs--session-to-entry (session)
  "Convert SESSION plist to tabulated-list entry."
  (let* ((id (or (plist-get session :id) ""))
         (cmd (plist-get session :command))
         (title (or (plist-get session :title) ""))
         (display-title (cond
                         ((and (stringp title) (not (string-empty-p title))) title)
                         ((and (stringp cmd) (not (string-empty-p cmd)))
                          (format "[detached] %s" cmd))
                         (t "")))
         (alive (plist-get session :alive))
         (exit-code (plist-get session :exit-code))
         (status-str (cond
                      (alive "alive")
                      ((integerp exit-code) (format "exit:%d" exit-code))
                      (t "dead"))))
    (list id
          (vector
           id
           (or (plist-get session :shell) "")
           (or (plist-get session :cwd) "")
           display-title
           status-str
           (number-to-string (or (plist-get session :attached-clients) 0))))))

(defun vtermrs-session-attach ()
  "Attach to session at point."
  (interactive)
  (let ((session-id (tabulated-list-get-id))
        (backend (or vtermrs--session-list-backend (vtermrs--get-session-backend))))
    (when session-id
      (let ((vtermrs-enable-session-management t)
            (vtermrs-session-backend backend))
        (pcase backend
          ((or 'tmux 'zellij)
           (when (and (eq backend 'tmux)
                      (not (vtermrs--tmux-has-session-p session-id)))
             (user-error "Session %s has ended" session-id))
           (vtermrs-with-session session-id))
          (_
           (vtermrs--server-mode-create session-id)))))))

(defun vtermrs-session-new ()
  "Explicitly create a brand-new session using the active session backend."
  (interactive)
  (let* ((backend (or vtermrs--session-list-backend (vtermrs--get-session-backend)))
         (vtermrs-enable-session-management t)
         (vtermrs-session-backend backend))
    (pcase backend
      ('server
       (let ((session-id (vtermrs--server-create-session)))
         (when session-id
           (vtermrs--server-mode-create session-id))))
      ((or 'tmux 'zellij)
       (let ((session-id (vtermrs-create-session)))
         (when session-id
           (vtermrs-direct)
           (vtermrs-attach-session session-id))))
      (_
       (if (vtermrs--session-server-running-p)
           (let ((session-id (vtermrs--server-create-session)))
             (when session-id
               (vtermrs--server-mode-create session-id)))
         (vtermrs-direct))))))

(defun vtermrs-session-kill ()
  "Kill session at point using the backend that populated this list."
  (interactive)
  (let ((session-id (tabulated-list-get-id))
        (backend (or vtermrs--session-list-backend (vtermrs--get-session-backend))))
    (when (and session-id
               (yes-or-no-p (format "Kill session %s? " session-id)))
      (let ((ok (pcase backend
                  ('tmux (vtermrs--tmux-kill-session session-id))
                  ('zellij (vtermrs--zellij-kill-session session-id))
                  (_ (vtermrs--session-server-kill-session session-id)))))
        (if ok
            (message "Killed session: %s" session-id)
          (message "vtermrs: Failed to kill session: %s" session-id)))
      (vtermrs-list-sessions))))

(define-derived-mode vtermrs-session-list-mode tabulated-list-mode "VTermRS Sessions"
  "Major mode for listing vtermrs sessions."
  (setq tabulated-list-format
        [("ID" 10 t)
         ("Shell" 15 t)
         ("Directory" 30 t)
         ("Title" 30 t)
         ("Status" 10 t)
         ("Clients" 8 t)])
  (setq tabulated-list-padding 2)
  (setq tabulated-list-sort-key (cons "ID" nil))
  (tabulated-list-init-header)
  
  ;; Keybindings
  (define-key vtermrs-session-list-mode-map (kbd "RET") #'vtermrs-session-attach)
  (define-key vtermrs-session-list-mode-map (kbd "d") #'vtermrs-session-kill)
  (define-key vtermrs-session-list-mode-map (kbd "n") #'vtermrs-session-new)
  (define-key vtermrs-session-list-mode-map (kbd "!") #'vtermrs-session-detached-command)
  (define-key vtermrs-session-list-mode-map (kbd "D") #'vtermrs-session-detached-list)
  (define-key vtermrs-session-list-mode-map (kbd "g") #'vtermrs-list-sessions))

;;; ============================================================
;;; Terminal Creation
;;; ============================================================

(defvar-local vtermrs--pending-pre-events nil
  "Non-query pre-render events queued in `vtermrs--filter' until redraw.")

(defvar-local vtermrs--pending-deferred-events nil
  "Inline image/hyperlink events queued while DEC 2026 sync output is pending.")

(defun vtermrs--cleanup ()
  "Clean up when this buffer is killed.
An indirect buffer, as of `clone-indirect-buffer', only shows the terminal."
  (unless (buffer-base-buffer)
    (vtermrs--cleanup-terminal)))

(defun vtermrs--cleanup-terminal ()
  "Clean up vtermrs resources."
  (setq vtermrs--pending-pre-events nil)
  (dolist (ev vtermrs--pending-deferred-events)
    (vtermrs--cleanup-unhandled-image-event ev))
  (setq vtermrs--pending-deferred-events nil)
  (vtermrs--cancel-render-timer)
  (vtermrs--teardown-virtual-scrollback)
  (vtermrs--cleanup-temp-images)
  (when (markerp vtermrs--prompt-start-marker)
    (set-marker vtermrs--prompt-start-marker nil)
    (setq vtermrs--prompt-start-marker nil))
  (when (markerp vtermrs--command-start-marker)
    (set-marker vtermrs--command-start-marker nil)
    (setq vtermrs--command-start-marker nil))
  (when (stringp vtermrs--saved-cursor-color)
    (ignore-errors (set-cursor-color vtermrs--saved-cursor-color))
    (setq vtermrs--saved-cursor-color nil))
  
  ;; Cancel any pending server input retry timers/queues before closing connection
  (vtermrs--server-clear-input-queues)

  ;; Detach session BEFORE tearing down server socket / SSH tunnel:
  ;; For attached server connections, send Detach directly on the active socket
  ;; so the server matches the attached client writer (works for local and TRAMP).
  (cond
   (vtermrs--server-process
    (let ((proc vtermrs--server-process))
      (when (and vtermrs--session-id (process-live-p proc))
        (ignore-errors
          (process-send-string
           proc
           (concat (json-encode `((type . "Detach")
                                  (session_id . ,vtermrs--session-id)))
                   "\n"))))
      (setq vtermrs--server-process nil)
      (ignore-errors (set-process-filter proc nil))
      (ignore-errors (set-process-sentinel proc nil))
      (when (process-live-p proc)
        (ignore-errors (delete-process proc)))))
   ((and vtermrs-enable-session-management vtermrs--session-id (not vtermrs--server-mode))
    (ignore-errors (vtermrs--detach-session vtermrs--session-id))))

  (vtermrs--server-release-ended-session)

  ;; Close any live TRAMP SSH tunnel process to prevent orphaned ssh processes
  (when (fboundp 'vtermrs--tramp-stop-tunnel)
    (vtermrs--tramp-stop-tunnel))

  (when (and vtermrs--pipe-process (process-live-p vtermrs--pipe-process))
    (delete-process vtermrs--pipe-process))

  (unless (and vtermrs-enable-session-management vtermrs--session-id)
    (when-let* ((proc vtermrs--process))
      (setq vtermrs--process nil)
      (ignore-errors (set-process-filter proc nil))
      (ignore-errors (set-process-sentinel proc nil))
      (when (process-live-p proc)
        (ignore-errors (delete-process proc))))))

(defcustom vtermrs-max-image-cache-bytes (* 128 1024 1024)
  "Maximum total bytes of cached images (owned temp files + Kitty inline store)
retained per vtermrs buffer before FIFO eviction (R19-H02)."
  :type 'integer
  :group 'vtermrs)

(defvar-local vtermrs--owned-temp-images nil
  "Hash table of Rust-owned temporary image file paths -> byte size for this buffer (R17-H01, R19-H02).")

(defvar-local vtermrs--owned-temp-image-order nil
  "FIFO list (oldest-first) of registered owned temp image paths for eviction (R19-H02).")

(defvar-local vtermrs--owned-temp-image-bytes 0
  "Total disk bytes of registered owned temp images in this buffer (R19-H02).")

(defvar-local vtermrs--kitty-image-order nil
  "FIFO list (oldest-first) of Kitty image IDs stored in `vtermrs--kitty-images' (R19-H02).")

(defvar-local vtermrs--kitty-image-bytes 0
  "Total in-memory bytes of inline Kitty images stored in `vtermrs--kitty-images' (R19-H02).")

(defcustom vtermrs-max-owned-temp-images 512
  "Maximum number of tracked Rust-owned temp image entries per buffer before FIFO eviction."
  :type 'integer
  :group 'vtermrs)

(defcustom vtermrs-max-owned-audio-files 64
  "Maximum number of buffer-owned audio files retained in `vtermrs-audio-directory'."
  :type 'integer
  :group 'vtermrs)

(defvar-local vtermrs--owned-audio-files nil
  "FIFO list of expanded audio file paths written by this buffer in `vtermrs-audio-directory'.")

(defvar-local vtermrs--images nil
  "Images of a direct-mode buffer as (OVERLAY LINE COL ALT SETTLED).
LINE counts like the lines of `vtermrs--image-ops'.  SETTLED means that the
overlay is in the scrollback, whose text keeps it in place.")

(defvar-local vtermrs--image-ops nil
  "Operations from the function `vtermrs--image-ops' that wait for their event.")

(defvar-local vtermrs--image-screen nil
  "Last (ORIGIN LAST-LINE SCREEN-START ALT) from `vtermrs--image-ops'.")

(defvar vtermrs--image-anchor nil
  "The (LINE COL ALT) of the image event being handled.")

(defun vtermrs--take-image-ops ()
  "Fetch where images were shown and erased since the last redraw."
  (when-let* ((reply (and (user-ptrp vtermrs--term)
                          (fboundp 'vtermrs--image-ops)
                          (vtermrs--image-ops
                           vtermrs--term
                           (and (or vtermrs--images vtermrs--image-ops) t)))))
    (setq vtermrs--image-screen (cl-subseq reply 0 4)
          vtermrs--image-ops (append vtermrs--image-ops (nthcdr 4 reply)))))

(defun vtermrs--image-event-shown-p (event)
  "Return non-nil if EVENT shows an image, and so has a place operation."
  (or (memq (car-safe event) '(inline-image sixel-image))
      (and (eq (car-safe event) 'kitty-image)
           (member (nth 1 event) '("TransmitAndDisplay" "Display")))))

(defun vtermrs--kitty-image-at-p (image line column z alt)
  "Whether IMAGE, an element of `vtermrs--images', is one of Kitty at a place.
It covers LINE and COLUMN of the screen ALT and has the z-index Z, where nil
stands for any."
  (let* ((cells (overlay-get (car image) 'vtermrs-image-cells))
     (within (lambda (n start length) (or (null n) (< -1 (- n start) length)))))
(and cells
     (eq (nth 3 image) alt)
     (funcall within line (nth 1 image) (cdr cells))
     (funcall within column (nth 2 image) (car cells))
     (or (null z) (= z (overlay-get (car image) 'vtermrs-kitty-z))))))

(defun vtermrs--next-image-anchor ()
  "Apply the pending image operations up to the next image, and return its place."
  (let ((anchor nil))
    (while (and vtermrs--image-ops (not anchor))
      (pcase (pop vtermrs--image-ops)
        (`(place . ,place) (setq anchor place))
        (`(move ,first ,last ,by ,alt)
         (dolist (image vtermrs--images)
           (when (and (eq (nth 3 image) alt) (<= first (nth 1 image) (1- last)))
             (vtermrs--move-image image by)
             (unless (<= first (nth 1 image) (1- last))
               (vtermrs--delete-image image)))))
        (`(reflow . ,moves)
         (dolist (image vtermrs--images)
           (unless (nth 3 image)
             (let ((by 0))
               (cl-loop for (line . n) in moves
                        while (<= line (nth 1 image)) do (setq by n))
               (vtermrs--move-image image by)))))
        (`(delete ,line ,column ,z ,alt)
         (dolist (image vtermrs--images)
           (when (vtermrs--kitty-image-at-p image line column z alt)
             (vtermrs--delete-image image))))
        (`(erase ,line ,alt)
         (dolist (image vtermrs--images)
           (when (and (eq (nth 3 image) alt) (>= (nth 1 image) line))
             (vtermrs--delete-image image))))))
    anchor))

(defun vtermrs--move-image (image lines)
  "Move IMAGE, an element of `vtermrs--images', down by LINES."
  (setf (nth 1 image) (+ (nth 1 image) lines)
        (nth 4 image) nil))

(defun vtermrs--release-image-file (ov)
  "Delete the temporary file of image overlay OV unless it can be shown again."
  (let ((file (overlay-get ov 'vtermrs-image-file)))
    (when (and file (not (overlay-get ov 'vtermrs-kitty-id)))
      (vtermrs--delete-owned-temp-image file))))

(defun vtermrs--delete-image (image)
  "Remove IMAGE, an element of `vtermrs--images', for good."
  (let ((spec (overlay-get (car image) 'vtermrs-image-spec)))
    (when (and (fboundp 'image-flush) (eq (car-safe spec) 'image))
      (ignore-errors (image-flush spec))))
  (vtermrs--release-image-file (car image))
  (delete-overlay (car image))
  (setq vtermrs--images (delq image vtermrs--images)))

(defun vtermrs--delete-kitty-placement (id placement)
  "Remove PLACEMENT, a number, of the Kitty image ID wherever it is."
  (dolist (ov (cl-union (mapcar #'car vtermrs--images)
                        (overlays-in (point-min) (point-max))))
    (when (and (eql (overlay-get ov 'vtermrs-kitty-id) id)
               (eql (overlay-get ov 'vtermrs-kitty-placement) placement))
      (vtermrs--delete-image (or (assq ov vtermrs--images) (list ov))))))

(defun vtermrs--image-position (line alt)
  "Return the buffer position for an image at LINE, or nil if it is not shown.
ALT means that LINE belongs to the alternate screen."
  (pcase-let* ((`(,origin ,last-line ,_ ,alt-shown) vtermrs--image-screen)
               (buffer-line (if alt (1+ line) (+ origin line))))
    (when (and (eq alt alt-shown) (<= 1 buffer-line last-line))
      (save-excursion
        (goto-char (point-max))
        (forward-line (- buffer-line last-line))
        (line-end-position)))))

(defun vtermrs--sync-images ()
  "Put the images back in their lines after a redraw."
  ;; Images whose event was lost are not shown.
  (while vtermrs--image-ops
    (vtermrs--next-image-anchor))
  (dolist (image vtermrs--images)
    (pcase-let* ((`(,ov ,line ,_ ,alt ,settled) image)
                 (`(,origin ,last-line ,screen-start ,alt-shown) vtermrs--image-screen)
                 (buffer-line (if alt (1+ line) (+ origin line))))
      (cond
       ;; The main screen's images wait until the alternate screen ends.
       ((and alt-shown (not alt))
        (delete-overlay ov))
       ((or (not (eq alt alt-shown)) (not (<= 1 buffer-line last-line)))
        (vtermrs--delete-image image))
       ((not (and settled (overlay-buffer ov)))
        (let ((pos (vtermrs--image-position line alt)))
          (unless (and (overlay-buffer ov) (= (overlay-start ov) pos))
            (move-overlay ov pos pos (current-buffer)))
          (setf (nth 4 image) (and (not alt) (< buffer-line screen-start)))))))))

(defun vtermrs--flush-and-remove-image-overlays (beg end &optional prop val)
  "Flush Emacs C image-cache entries for matching overlays in BEG..END, then remove them."
  (let ((prop (or prop 'vtermrs-image))
        (val (if prop val t)))
    (when (fboundp 'image-flush)
      (dolist (ov (overlays-in beg end))
        (when (equal (overlay-get ov prop) val)
          (let ((spec (or (overlay-get ov 'vtermrs-image-spec)
                          (let ((after (overlay-get ov 'after-string)))
                            (and (stringp after)
                                 (> (length after) 1)
                                 (get-text-property 1 'display after))))))
            (when (and (consp spec) (eq (car spec) 'image))
              (ignore-errors (image-flush spec)))))))
    (let ((all (and (= beg (point-min)) (= end (point-max))))
          (inside (overlays-in beg end)))
      (setq vtermrs--images
            (cl-remove-if (lambda (image)
                            (when (and (equal (overlay-get (car image) prop) val)
                                       (or all (memq (car image) inside)))
                              (vtermrs--release-image-file (car image))
                              t))
                          vtermrs--images)))
    (remove-overlays beg end prop val)))

(defun vtermrs--register-owned-audio-file (path)
  "Track audio file PATH for FIFO eviction and buffer cleanup."
  (when (and (stringp path) (not (string-empty-p path)) (not (string-match-p "\0" path)))
    (let* ((expanded (expand-file-name path))
           (audio-root (file-name-as-directory
                        (expand-file-name vtermrs-audio-directory))))
      (when (string-prefix-p audio-root expanded)
        (setq vtermrs--owned-audio-files
              (nconc (delete expanded vtermrs--owned-audio-files) (list expanded)))
        (while (and (> (length vtermrs--owned-audio-files) vtermrs-max-owned-audio-files)
                    (cdr vtermrs--owned-audio-files))
          (let ((oldest (pop vtermrs--owned-audio-files)))
            (when (and (stringp oldest)
                       (file-exists-p oldest)
                       (string-prefix-p audio-root oldest))
              (ignore-errors (delete-file oldest)))))))))

(defun vtermrs--register-owned-temp-image (path)
  "Register Rust-owned temporary image PATH with FIFO byte- and entry-bounded eviction (R17-H01, R19-H02)."
  (when (and (stringp path) (not (string-empty-p path)) (not (string-match-p "\0" path)))
    (unless (and (hash-table-p vtermrs--owned-temp-images)
                 (not (eq vtermrs--owned-temp-images
                          (default-value 'vtermrs--owned-temp-images))))
      (setq vtermrs--owned-temp-images (make-hash-table :test 'equal)
            vtermrs--owned-temp-image-order nil
            vtermrs--owned-temp-image-bytes 0))
    (let* ((expanded (expand-file-name path))
           (attrs (file-attributes expanded))
           (size (or (and attrs (file-attribute-size attrs)) 0))
           (prev (gethash expanded vtermrs--owned-temp-images)))
      (when (integerp prev)
        (setq vtermrs--owned-temp-image-bytes
              (max 0 (- vtermrs--owned-temp-image-bytes prev)))
        (setq vtermrs--owned-temp-image-order
              (delete expanded vtermrs--owned-temp-image-order)))
      (puthash expanded size vtermrs--owned-temp-images)
      (setq vtermrs--owned-temp-image-order
            (nconc vtermrs--owned-temp-image-order (list expanded)))
      (setq vtermrs--owned-temp-image-bytes (+ vtermrs--owned-temp-image-bytes size))
      ;; Evict oldest temp files when total bytes or entry count exceeds cap
      (while (and (or (> vtermrs--owned-temp-image-bytes vtermrs-max-image-cache-bytes)
                      (> (hash-table-count vtermrs--owned-temp-images)
                         vtermrs-max-owned-temp-images))
                  (cdr vtermrs--owned-temp-image-order))
        (let ((oldest (pop vtermrs--owned-temp-image-order)))
          (vtermrs--delete-owned-temp-image oldest))))))

(defun vtermrs--delete-owned-temp-image (path &optional force-if-temp-source)
  "Delete PATH if it is tracked in `vtermrs--owned-temp-images' or FORCE-IF-TEMP-SOURCE is non-nil (R17-H01)."
  (when (and (stringp path) (not (string-empty-p path)) (not (string-match-p "\0" path)))
    (let* ((expanded (expand-file-name path))
           (tracked (and (hash-table-p vtermrs--owned-temp-images)
                         (gethash expanded vtermrs--owned-temp-images)))
           (tmp-root (file-name-as-directory
                      (expand-file-name (temporary-file-directory)))))
      (when (or tracked force-if-temp-source)
        (when (and (file-exists-p expanded)
                   (string-prefix-p tmp-root expanded))
          (ignore-errors (delete-file expanded)))
        (when (hash-table-p vtermrs--owned-temp-images)
          (when (integerp tracked)
            (setq vtermrs--owned-temp-image-bytes
                  (max 0 (- vtermrs--owned-temp-image-bytes tracked))))
          (remhash expanded vtermrs--owned-temp-images)
          (setq vtermrs--owned-temp-image-order
                (delete expanded vtermrs--owned-temp-image-order)))))))

(defcustom vtermrs-max-kitty-image-entries 256
  "Maximum number of entries in `vtermrs--kitty-images' per buffer before FIFO eviction (R20-H02)."
  :type 'integer
  :group 'vtermrs)

(defun vtermrs--kitty-delete-entry (table key &optional remove-all)
  "Remove KEY from Kitty image TABLE, updating byte accounting, FIFO order, and owned temp files (R20-H02).
When REMOVE-ALL is non-nil (explicit Kitty a=d delete-all), clear all entries,
owned temp files, and `vtermrs-image' overlays; otherwise remove only KEY and
overlays matching `vtermrs-kitty-id' KEY."
  (if remove-all
      (progn
        (when (hash-table-p table)
          (maphash (lambda (_k val)
                     (when (and (consp val) (eq (car val) 'file))
                       (vtermrs--delete-owned-temp-image (cdr val))))
                   table)
          (clrhash table))
        (setq vtermrs--kitty-image-order nil
              vtermrs--kitty-image-bytes 0)
        (vtermrs--flush-and-remove-image-overlays (point-min) (point-max) 'vtermrs-image t))
    (when-let* ((val (and (hash-table-p table) (gethash key table))))
      (when (and (consp val) (eq (car val) 'data) (stringp (cdr val)))
        (setq vtermrs--kitty-image-bytes
              (max 0 (- vtermrs--kitty-image-bytes (length (cdr val))))))
      (when (and (consp val) (eq (car val) 'file))
        (vtermrs--delete-owned-temp-image (cdr val)))
      (remhash key table))
    (setq vtermrs--kitty-image-order (delete key vtermrs--kitty-image-order))
    (when key
      (vtermrs--flush-and-remove-image-overlays (point-min) (point-max) 'vtermrs-kitty-id key))))

(defun vtermrs--kitty-store-entry (table key entry)
  "Store ENTRY under KEY in Kitty image TABLE with byte- and entry-bounded FIFO eviction (R19-H02, R20-H02)."
  (let* ((old (gethash key table))
         (old-path (when (and (consp old) (eq (car old) 'file) (stringp (cdr old)))
                     (cdr old)))
         (new-path (when (and (consp entry) (eq (car entry) 'file) (stringp (cdr entry)))
                     (cdr entry)))
         (old-bytes (if (and (consp old) (eq (car old) 'data) (stringp (cdr old)))
                        (length (cdr old))
                      0))
         (new-bytes (if (and (consp entry) (eq (car entry) 'data) (stringp (cdr entry)))
                        (length (cdr entry))
                      0)))
    (when old
      (when (and old-path (not (equal old-path new-path)))
        (vtermrs--delete-owned-temp-image old-path))
      (setq vtermrs--kitty-image-bytes (max 0 (- vtermrs--kitty-image-bytes old-bytes)))
      (setq vtermrs--kitty-image-order (delete key vtermrs--kitty-image-order))
      (when key
        (vtermrs--flush-and-remove-image-overlays (point-min) (point-max) 'vtermrs-kitty-id key)))
    (puthash key entry table)
    (setq vtermrs--kitty-image-order (nconc vtermrs--kitty-image-order (list key)))
    (setq vtermrs--kitty-image-bytes (+ vtermrs--kitty-image-bytes new-bytes))
    (while (and (or (> vtermrs--kitty-image-bytes vtermrs-max-image-cache-bytes)
                    (> (hash-table-count table) vtermrs-max-kitty-image-entries))
                (cdr vtermrs--kitty-image-order))
      (let ((evict-key (pop vtermrs--kitty-image-order)))
        (vtermrs--kitty-delete-entry table evict-key)))))

(defun vtermrs--cleanup-temp-images ()
  "Clean up Rust-owned temporary image/audio files and flush image overlays for this buffer (R17-H01)."
  (vtermrs--flush-and-remove-image-overlays (point-min) (point-max) 'vtermrs-image t)
  (let ((tmp-root (file-name-as-directory
                   (expand-file-name (temporary-file-directory))))
        (audio-root (file-name-as-directory
                     (expand-file-name vtermrs-audio-directory))))
    (when (and (hash-table-p vtermrs--owned-temp-images)
               (not (eq vtermrs--owned-temp-images
                        (default-value 'vtermrs--owned-temp-images))))
      (maphash
       (lambda (expanded _v)
         (when (and (stringp expanded)
                    (file-exists-p expanded)
                    (string-prefix-p tmp-root expanded))
           (ignore-errors (delete-file expanded))))
       vtermrs--owned-temp-images)
      (clrhash vtermrs--owned-temp-images)
      (setq vtermrs--owned-temp-image-order nil
            vtermrs--owned-temp-image-bytes 0))
    (when vtermrs--owned-audio-files
      (dolist (expanded vtermrs--owned-audio-files)
        (when (and (stringp expanded)
                   (file-exists-p expanded)
                   (string-prefix-p audio-root expanded))
          (ignore-errors (delete-file expanded))))
      (setq vtermrs--owned-audio-files nil))
    (when (and (hash-table-p vtermrs--kitty-images)
               (not (eq vtermrs--kitty-images (default-value 'vtermrs--kitty-images))))
      ;; Only Rust-owned temp files (already unlinked via `vtermrs--owned-temp-images'
      ;; above) may be deleted; never unlink user-owned Kitty `t=f' files.
      (clrhash vtermrs--kitty-images)
      (setq vtermrs--kitty-image-order nil
            vtermrs--kitty-image-bytes 0))))

(defun vtermrs--cleanup-exit-status-and-cursor ()
  "Clear stale OSC 7501 `working'/`blocked' entries and restore cursor visibility on exit."
  (when (and (buffer-live-p (current-buffer)) vtermrs--program-status-map)
    (let ((filtered (cl-remove-if
                     (lambda (pair)
                       (member (plist-get (cdr pair) :state)
                               '("working" "blocked")))
                     vtermrs--program-status-map)))
      (unless (= (length filtered) (length vtermrs--program-status-map))
        (setq vtermrs--program-status-map filtered)
        (let ((active (cdar vtermrs--program-status-map)))
          (setq vtermrs--program-status active
                mode-line-process
                (or (vtermrs--format-program-status-badge active)
                    '(:eval (vtermrs--mode-line-indicator))))
          (force-mode-line-update)
          (condition-case err
              (run-hook-with-args 'vtermrs-program-status-hook active)
            (error (message "vtermrs: Program status hook error: %s"
                            (error-message-string err))))))))
  (when (buffer-live-p (current-buffer))
    (setq vtermrs--cursor-visible t
          vtermrs--server-mouse-enabled nil
          vtermrs--server-mouse-modes nil
          vtermrs--mouse-mode nil)
    (setq-local cursor-type t)
    (setq-local track-mouse nil)))

(defun vtermrs--sentinel (process event)
  "Sentinel for vtermrs shell process.
Ignores stop/continue job-control transitions; handles exit/signal events."
  (when (and (not (eq (process-status process) 'stop))
             (not (and (stringp event)
                       (string-match-p "\\`\\(stopped\\|continued\\)" event))))
    (let ((buf (process-buffer process)))
    (when (buffer-live-p buf)
      (with-current-buffer buf
        ;; Cancel any coalesced render timer first so it cannot fire AFTER
        ;; the exit message and overwrite/corrupt the buffer.
        (vtermrs--cancel-render-timer)
        (let ((inhibit-read-only t)
              (inhibit-modification-hooks t))
          ;; Flush any final pending terminal output (including when DEC 2026
          ;; synchronized output was left active by an interrupted TUI app).
          (when vtermrs--term
            (setq vtermrs--render-pending nil)
            (let ((events (ignore-errors (vtermrs--poll-events vtermrs--term)))
                  (queued-pre (prog1 vtermrs--pending-pre-events
                                (setq vtermrs--pending-pre-events nil)))
                  (pre-events nil)
                  (deferred-events nil))
              (when (listp events)
                (dolist (ev events)
                  (if (and (listp ev)
                           (memq (car ev) '(inline-image kitty-image sixel-image
                                            audio-data)))
                      (push ev deferred-events)
                    (push ev pre-events))))
              (let ((all-pre (nconc queued-pre (nreverse pre-events))))
                (when all-pre
                  (condition-case err
                      (vtermrs--handle-events all-pre)
                    (error (message "vtermrs: Sentinel event handler error: %s"
                                    (error-message-string err))))))
              (when deferred-events
                (setq vtermrs--pending-deferred-events
                      (nconc vtermrs--pending-deferred-events (nreverse deferred-events))))))
          (when (buffer-live-p buf)
            (if vtermrs-copy-mode
                (setq vtermrs--exit-event event)
              (vtermrs--finish-exit event)))))))))

(defvar-local vtermrs--exit-event nil
  "Sentinel event of a process that exited during `vtermrs-copy-mode'.")

(defun vtermrs--run-exit-functions (event)
  "Run `vtermrs-exit-functions' for EVENT, and kill the buffer if wanted."
  (let ((buf (current-buffer)))
    (run-hook-with-args 'vtermrs-exit-functions buf event)
    (when (and vtermrs-kill-buffer-on-exit (buffer-live-p buf))
      (let ((kill-buffer-query-functions nil))
        (kill-buffer buf)))))

(defun vtermrs--finish-exit (event)
  "Show the last output and EVENT, and run `vtermrs-exit-functions'."
  (widen)
  (let ((buf (current-buffer))
        (inhibit-read-only t))
    (setq vtermrs--exit-event nil)
    (when vtermrs--term
      (ignore-errors (vtermrs--redraw-final)))
    (when vtermrs--pending-deferred-events
      (let ((deferred vtermrs--pending-deferred-events))
        (setq vtermrs--pending-deferred-events nil)
        (condition-case err
            (vtermrs--handle-events deferred)
          (error (message "vtermrs: Sentinel deferred event error: %s"
                          (error-message-string err)))))
      (when (buffer-live-p buf)
        (vtermrs--sync-images)))
    (when (buffer-live-p buf)
      (vtermrs--cleanup-exit-status-and-cursor))
    (when (buffer-live-p buf)
      (goto-char (point-max))
      (insert (format "\n\nProcess %s\n" (string-trim-right event)))
      (vtermrs--run-exit-functions event))))

;;;###autoload
(defun vtermrs-switch-backend (backend)
  "Switch the active VT BACKEND for new vtermrs terminals.
Interactively prompts from `auto' and all compiled backends."
  (interactive
   (let* ((available (when (fboundp 'vtermrs--available-backends)
                       (vtermrs--available-backends)))
          (choices (cons "auto" (mapcar #'symbol-name available)))
          (current (cond
                    ((or (null vtermrs-backend) (eq vtermrs-backend 'auto)) "auto")
                    ((symbolp vtermrs-backend) (symbol-name vtermrs-backend))
                    (t (format "%s" vtermrs-backend))))
          (picked (completing-read
                   (format "Select vtermrs backend (current: %s): " current)
                   choices nil t nil nil current)))
     (list (intern picked))))
  (let ((sym (if (symbolp backend) backend (intern backend))))
    (setq vtermrs-backend sym)
    (let ((effective (if (fboundp 'vtermrs--effective-backend)
                         (vtermrs--effective-backend)
                       sym)))
      (message "vtermrs: Switched backend to %s (effective: %s; applies to new terminals)"
               sym effective)
      sym)))

;;;###autoload
(defun vtermrs (&optional arg)
  "Create a new vtermrs terminal buffer.
With prefix ARG, prompt for shell command.

This function uses DWIM (Do What I Mean) logic:
1. If in a TRAMP remote directory and remote vtermrs server is running,
   connect to the remote server via SSH tunnel.
2. If local vtermrs server is running, use Server mode.
3. Otherwise, fall back to Direct mode (local PTY + Rust module).

To force a specific mode, use:
- `vtermrs-direct' for Direct mode only
- `vtermrs-session-server' for Server mode only
- `vtermrs-remote' for remote server only"
  (interactive "P")
  (cond
   ;; Explicit prefix arg (C-u M-x vtermrs) always prompts for custom shell in Direct mode
   (arg
    (vtermrs-direct arg))
   ;; Case 1: TRAMP remote directory
   ((vtermrs--tramp-remote-p)
    (if (vtermrs--tramp-check-remote-server)
        ;; Remote server available - use it (fallback to Direct on connect error)
        (condition-case err
            (vtermrs--tramp-with-session)
          (error
           (if vtermrs-tramp-fallback-to-direct
               (progn
                 (message "vtermrs: Remote server connection failed (%s), using Direct mode"
                          (error-message-string err))
                 (vtermrs-direct arg))
             (signal (car err) (cdr err)))))
      ;; No remote server - fall back to Direct mode
      (if vtermrs-tramp-fallback-to-direct
          (progn
            (message "vtermrs: Remote server not running, using Direct mode")
            (vtermrs-direct arg))
        (user-error "Remote vtermrs server not running on %s (set vtermrs-tramp-fallback-to-direct to t to use Direct mode)"
                    (vtermrs--tramp-get-host)))))
   ;; Case 2: Local vtermrs server running (only when session management is enabled and not 'none)
   ((and vtermrs-enable-session-management
         (not (eq vtermrs-session-backend 'none))
         (vtermrs--session-server-running-p))
    (condition-case err
        (or (vtermrs--dwim-server-mode)
            (vtermrs-direct arg))
      (error
       (message "vtermrs: Local server unavailable (%s), falling back to Direct mode"
                (error-message-string err))
       (vtermrs-direct arg))))
   ;; Case 3: Direct mode (default)
   (t
    (vtermrs-direct arg))))

(defun vtermrs--dwim-server-mode ()
  "Start vtermrs in Server mode with DWIM session selection.
Reattaches to existing active interactive session or creates new one based on `vtermrs-auto-reattach'."
  (let* ((sessions (vtermrs--filter-interactive-sessions
                    (vtermrs--session-server-list-sessions)))
         (session-id (cond
                      ;; Reattach to last session
                      ((and sessions (eq vtermrs-auto-reattach 'last))
                       (vtermrs--last-free-session sessions))
                      ;; Ask user
                      ((and sessions (eq vtermrs-auto-reattach 'ask))
                       (let ((choice (completing-read "Session (empty for new): "
                                                      (mapcar (lambda (s) (plist-get s :id))
                                                             sessions)
                                                      nil nil nil nil "")))
                         (if (string-empty-p choice) nil choice)))
                      ;; Always create new
                      (t nil))))
    ;; Create new session if needed
    (unless session-id
      (setq session-id (vtermrs--server-create-session)))
    (when session-id
      (vtermrs--server-mode-create session-id))))

(defun vtermrs--buffers ()
  "Return the buffers of all terminals, the last used first."
  (cl-remove-if-not (lambda (buffer)
                      (and (provided-mode-derived-p (buffer-local-value 'major-mode buffer)
                                                    'vtermrs-mode)
                           ;; Not those that Emacs hides.
                           (not (string-prefix-p " " (buffer-name buffer)))))
                    (buffer-list)))

(defun vtermrs--buffer-annotation (name)
  "Return what to show beside the terminal NAME: its directory and state."
  (when-let* ((buffer (get-buffer name)))
    (with-current-buffer buffer
      (format "  %s%s%s"
              (abbreviate-file-name default-directory)
              (if vtermrs--server-mode "  (session server)" "")
              (cond ((if vtermrs--server-mode vtermrs--server-ended
                       (not (vtermrs--process-live-p)))
                     "  (ended)")
                    (vtermrs-copy-mode "  (copy mode)")
                    (t ""))))))

(defun vtermrs--read-buffer (buffers)
  "Ask for one of BUFFERS, which are terminals, and return it."
  (let ((names (mapcar #'buffer-name buffers)))
    (get-buffer
     (completing-read
      (format "Terminal (default %s): " (car names))
      (lambda (string predicate action)
        (if (eq action 'metadata)
            `(metadata (category . buffer)
                       (annotation-function . vtermrs--buffer-annotation)
                       (display-sort-function . identity)
                       (cycle-sort-function . identity))
          (complete-with-action action names string predicate)))
      nil t nil 'buffer-name-history (car names)))))

;;;###autoload
(defun vtermrs-switch-buffer (buffer &optional other-window)
  "Go to the terminal BUFFER, which is one of those that exist.
Interactively, ask for it, the last used one being the default.
Prefix argument OTHER-WINDOW shows it in another window."
  (interactive
   (list (vtermrs--read-buffer
          (or (remq (current-buffer) (vtermrs--buffers))
              (user-error "There is no other terminal")))
         current-prefix-arg))
  (if other-window
      (pop-to-buffer buffer)
    (pop-to-buffer-same-window buffer)))

(defun vtermrs-next-buffer (&optional n)
  "Go to the Nth next terminal, in the order of their names."
  (interactive "p")
  (let* ((buffers (sort (vtermrs--buffers)
                        (lambda (a b) (string-version-lessp (buffer-name a) (buffer-name b)))))
         (n (or n 1))
         (here (cl-position (current-buffer) buffers)))
    (cond ((null buffers) (user-error "There is no terminal"))
          ((equal buffers (list (current-buffer))) (user-error "There is no other terminal")))
    (pop-to-buffer-same-window
     ;; From elsewhere, the first or the last one is next.
     (nth (mod (+ n (or here (if (> n 0) -1 0))) (length buffers)) buffers))))

(defun vtermrs-previous-buffer (&optional n)
  "Go to the Nth previous terminal, in the order of their names."
  (interactive "p")
  (vtermrs-next-buffer (- (or n 1))))

;;;###autoload
(defun vtermrs-other-window (&optional arg)
  "Create a new vtermrs terminal in another window.
Passes ARG to `vtermrs'."
  (interactive "P")
  (if (fboundp 'other-window-prefix)
      (let ((pop-up-windows t))
        (other-window-prefix)
        (vtermrs arg))
    (let ((buf (save-window-excursion (vtermrs arg))))
      (when (buffer-live-p buf)
        (pop-to-buffer buf))
      buf)))

(defun vtermrs--line-number-columns (window)
  "Return how many columns to leave for line numbers in WINDOW.
This is enough for all lines that the buffer can get, so that the size of the
terminal depends neither on the output nor on which lines the window shows."
  (with-selected-window window
    (if (not (bound-and-true-p display-line-numbers))
        0
      (max (+ 2 (length (number-to-string (+ vtermrs-max-scrollback
                                             (or (car vtermrs--last-size) 0)))))
           (ceiling (line-number-display-width 'columns))))))

(defun vtermrs--window-columns (window)
  "Return how many terminal columns fit in WINDOW beside its line numbers."
  (- (+ (window-max-chars-per-line window)
        (if (< emacs-major-version 28)
            0
          ;; Since then it leaves out the line numbers that are shown now.
          (with-selected-window window (ceiling (line-number-display-width 'columns)))))
     (vtermrs--line-number-columns window)))

(defun vtermrs--root-frame (frame)
  "Return the frame at the top of the parents of FRAME."
  (let (parent)
    (while (setq parent (frame-parent frame))
      (setq frame parent))
    frame))

(defun vtermrs--shown-windows (&optional buffer)
  "Return the windows that show BUFFER, or all without one, on every terminal.
Frames that something hides do not count."
  (cl-loop for frame in (frame-list)
           when (and (eq (frame-visible-p frame) t)
                     (or (not (eq (framep frame) t))
                         ;; A daemon has a frame that is nowhere, and only one
                         ;; frame of a tty is on its screen.
                         (and (not (and (daemonp)
                                        (equal (terminal-name frame) "initial_terminal")))
                              ;; A child frame is shown with its root frame.
                              (memq (tty-top-frame frame)
                                    (list nil frame (vtermrs--root-frame frame))))))
           nconc (cl-loop for win in (window-list frame 'nomini)
                          when (or (null buffer) (eq (window-buffer win) buffer))
                          collect win)))

(defun vtermrs--window-lines (window)
  "Return how many terminal rows fit in WINDOW."
  (if (or (display-graphic-p (window-frame window))
          (buffer-local-value 'face-remapping-alist (window-buffer window)))
      ;; The text may be scaled, or have space between its lines.
      (with-selected-window window (floor (window-screen-lines)))
    (window-body-height window)))

(defcustom vtermrs-align-wide-characters t
  "Non-nil means to line up what is right of Hangul and other wide characters.
The glyphs of these are often narrower than two characters of the font for
ASCII.  Such text then gets the width of its terminal cells.  This needs a
graphical frame and Emacs 30 or later, and counts for new terminals."
  :type 'boolean
  :group 'vtermrs)

(defvar-local vtermrs--aligned-font nil
  "The font for which wide characters are aligned, as `vtermrs--window-font' has it.
This is nil while they are not.")

(defvar vtermrs--virtual-images)

(defvar-local vtermrs--narrow-glyphs nil
  "Hash table from wide characters to the pixels of two cells, `fits' or `joins'.
The former two are those with a glyph that is narrower and not, the latter takes
no cell, as it belongs to the character before.")

(defun vtermrs--window-font (window)
  "Return what the size of the text in WINDOW depends on.
Its buffer has to be current."
  (let ((frame (window-frame window)))
    (list (frame-char-height frame) (frame-char-width frame)
          (or line-spacing (frame-parameter frame 'line-spacing))
          face-remapping-alist)))

(defun vtermrs--aligned-window ()
  "Return the window whose font counts for the alignment of the current buffer.
Return nil if none shows it."
  (let ((windows (vtermrs--shown-windows (current-buffer))))
    (if (memq (selected-window) windows) (selected-window) (car windows))))

(defun vtermrs--note-aligned-font ()
  "Undo the alignment of wide characters if it is not for the font of the buffer.
It is in pixels, which are columns on text frames."
  (let* ((window (vtermrs--aligned-window))
         (font (and window
                    (cl-every (lambda (win) (display-graphic-p (window-frame win)))
                              (vtermrs--shown-windows (current-buffer)))
                    (vtermrs--window-font window))))
    (when (and window (not (equal font vtermrs--aligned-font)))
      (setq vtermrs--aligned-font (copy-tree font)
            vtermrs--narrow-glyphs nil)
      (with-silent-modifications
        (remove-text-properties (point-min) (point-max) '(fontified nil))
        (vtermrs--unalign (point-min) (point-max))
        ;; Images have the size of cells too.
        (when vtermrs--virtual-images
          (remove-text-properties (point-min) (point-max) '(vtermrs-placeholder nil))
          (vtermrs--show-placeholders t))))))

(defun vtermrs--unalign (start end)
  "Undo the alignment of wide characters from START to END, but keep images."
  (while (< start end)
    (let ((next (next-single-property-change start 'vtermrs-placeholder nil end)))
      (unless (get-text-property start 'vtermrs-placeholder)
        (remove-text-properties start next '(display nil)))
      (setq start next))))

(defun vtermrs--align-screen-again ()
  "Have the wide characters on the live screen aligned again when it is shown."
  (when (and vtermrs--aligned-font (consp vtermrs--last-size))
    (save-excursion
      (goto-char (point-max))
      (forward-line (- 1 (car vtermrs--last-size)))
      (with-silent-modifications
        (remove-text-properties (point) (point-max) '(fontified nil))))))

(defun vtermrs--align-wide-text (start end)
  "Give the wide characters in the rows from START to END the width of their cells.
The fonts for Hangul, for example, are often narrower than two characters of the
font for ASCII, so that what follows in the row would be too far left.  Jit-lock
calls this for text that Emacs displays first."
  (let ((window (and vtermrs--aligned-font (vtermrs--aligned-window))))
    (if (not window)
        ;; The next redisplay does it again.
        (setq vtermrs--aligned-font nil)
      (save-excursion
        ;; Whole rows: the new text may continue or cut a word that was there.
        (let ((beg (progn (goto-char start) (line-beginning-position)))
              (end (progn (goto-char end) (line-end-position))))
          (with-silent-modifications
            (vtermrs--unalign beg end)
            (unless vtermrs--narrow-glyphs
              (setq vtermrs--narrow-glyphs (make-hash-table)))
            (goto-char beg)
            (while (re-search-forward "[^\0-\u10ff]+" end t)
              (goto-char (match-beginning 0))
              (let* ((word-start (point))
                     (change (next-single-property-change
                              (point) 'vtermrs-placeholder nil (match-end 0)))
                     (last (if (get-text-property (point) 'vtermrs-placeholder)
                               ;; These cells show an image.
                               (goto-char change)
                             change))
                     (width 0))
                ;; One width for each word, as each takes time in the display.
                (while (< (point) last)
                  (let* ((char (char-after))
                         (pixels (or (gethash char vtermrs--narrow-glyphs)
                                     (puthash char (vtermrs--wide-glyph-pixels (point) window)
                                              vtermrs--narrow-glyphs))))
                    (forward-char)
                    (cond ((integerp pixels) (setq width (+ width pixels)))
                          ((eq pixels 'fits)
                           (vtermrs--set-width word-start (1- (point)) width)
                           (setq word-start (point) width 0)))))
                (unless (get-text-property word-start 'vtermrs-placeholder)
                  (vtermrs--set-width word-start last width))))))))))

(defun vtermrs--set-width (start end pixels)
  "Display the text from START to END with a width of PIXELS at least."
  (when (and (< start end) (> pixels 0))
    ;; Emacs takes characters with the same list as one text.
    (put-text-property start end 'display `(min-width ((,pixels))))))

(defun vtermrs--wide-glyph-pixels (pos window)
  "Return the pixels of two cells if the glyph at POS in WINDOW is narrower.
Return `joins' if its character takes no cell, and `fits' otherwise."
  (let* ((cells (vtermrs--cells-between pos (1+ pos)))
         (pixels (* 2 (window-font-width window)))
         (font (and (= cells 2) (ignore-errors (font-at pos window))))
         (glyph (and font (aref (font-get-glyphs font pos (1+ pos)) 0))))
    (cond ((= cells 0) 'joins)
          ((and glyph (< (aref glyph 4) pixels)) pixels)
          (t 'fits))))

(defun vtermrs--note-font (window)
  "Fit the terminal to its windows again if WINDOW shows its text in another size.
This is for `pre-redisplay-functions'.  There is no hook for all changes of the
font, of faces and of `line-spacing'.  The window parameter `vtermrs--font' is
what the size of the text depended on when WINDOW last displayed it."
  (when (windowp window)
    (when (memq #'vtermrs--align-wide-text jit-lock-functions)
      (vtermrs--note-aligned-font))
    (let* ((font (vtermrs--window-font window))
           (old (window-parameter window 'vtermrs--font)))
      (unless (equal font old)
        (let ((first (null old)) (buf (current-buffer)))
          ;; Changes of a face that is remapped already modify the list in place.
          (set-window-parameter window 'vtermrs--font (copy-tree font))
          ;; Not now, in the middle of a redisplay.
          (unless first
            (run-at-time 0 nil (lambda ()
                                 (when (buffer-live-p buf)
                                   (with-current-buffer buf
                                     (vtermrs--fit-to-windows)))))))))))

(defun vtermrs-direct (&optional arg)
  "Create a new vtermrs terminal in Direct mode (local PTY).
With prefix ARG, prompt for shell command.
This bypasses server detection and always uses the Rust module directly."
  (interactive "P")
  (let* ((shell (if arg
                    (read-string "Shell: " vtermrs-shell)
                  vtermrs-shell))
         (buf (generate-new-buffer (vtermrs--next-buffer-name))))
    (with-current-buffer buf
      (vtermrs-mode))
    (switch-to-buffer buf)
    (vtermrs--start-shell shell)
    buf))

(defun vtermrs--next-buffer-name ()
  "Return the name for the next terminal, from `vtermrs-buffer-name-format'."
  (cl-incf vtermrs--buffer-counter)
  (condition-case nil
      (format vtermrs-buffer-name-format vtermrs--buffer-counter)
    ;; A plain name with a percent sign.
    (error vtermrs-buffer-name-format)))

(defun vtermrs--remote-login-shell ()
  "Return the login shell of the user on the host of this buffer, or nil."
  (with-temp-buffer
    (when (eq 0 (condition-case nil
                    (process-file
                     "/bin/sh" nil '(t nil) nil "-c"
                     (concat "s=$(getent passwd \"$(id -un)\" 2>/dev/null | cut -d: -f7);"
                             " echo \"${s:-$SHELL}\""))
                  (error nil)))
      (let ((shell (string-trim (buffer-string))))
        (and (string-match-p "\\`/[^ \n]+\\'" shell) shell)))))

(defun vtermrs--remote-shell ()
  "Return the shell for the host of this buffer, from `vtermrs-tramp-shells'."
  (let* ((host (file-remote-p default-directory))
         (spec (cdr (or (assoc (file-remote-p default-directory 'method) vtermrs-tramp-shells)
                        (assq t vtermrs-tramp-shells))))
         (shell (if (eq (car-safe (car spec)) 'quote) (cadr (car spec)) (car spec))))
    (or (if (eq shell 'login-shell)
            (or (vtermrs--remote-login-shell) (cadr spec))
          shell)
        (and (file-name-absolute-p vtermrs-shell)
             (condition-case nil
                 (file-executable-p
                  (concat host (car (split-string-and-unquote vtermrs-shell))))
               (error nil))
             vtermrs-shell)
        "/bin/sh")))

(defun vtermrs--start-shell (shell)
  "Run SHELL in a new terminal in the current buffer, in direct mode.
On another host, `vtermrs-shell' stands for the shell of that host."
  (when (and (file-remote-p default-directory) (equal shell vtermrs-shell))
    (setq shell (vtermrs--remote-shell)))
  (let ((buf (current-buffer)))
    (let* ((width (min 1000 (max 2 (vtermrs--window-columns (selected-window)))))
           (height (min 500 (max 1 (vtermrs--window-lines (selected-window)))))
           (is-remote (file-remote-p default-directory))
           ;; When running over TRAMP on a Unix remote host from Windows Emacs,
           ;; do not treat the remote target as Windows (avoid cmd.exe + pipe).
           (is-windows (and (not is-remote) (eq system-type 'windows-nt)))
           (effective-shell
            (if (and is-remote
                     (stringp shell)
                     (string-match-p
                      "\\(?:\\`[A-Za-z]:[/\\\\]\\|\\(?:cmd\\|powershell\\|pwsh\\)\\.exe\\'\\)"
                      shell))
                "/bin/sh"
              shell))
           ;; stty options: sane sets reasonable defaults including onlcr
           ;; (translate LF to CR-LF on output), which is essential for
           ;; proper newline handling in the terminal.
           ;; iutf8 is for UTF-8 input handling (not available on BSD).
           (stty-iutf8 (if (and (not is-remote) (eq system-type 'berkeley-unix)) "" "iutf8"))
           (shell-exec-str
            (if (and (not is-windows)
                     (stringp effective-shell)
                     (string-match-p "[ \t]" effective-shell)
                     (not (file-exists-p effective-shell)))
                (mapconcat #'shell-quote-argument
                           (split-string-and-unquote effective-shell)
                           " ")
              (shell-quote-argument effective-shell)))
           (shell-command (unless is-windows
                            (format "stty -nl sane %s erase ^? rows %d columns %d >/dev/null && exec %s"
                                    stty-iutf8 height width shell-exec-str)))
           (proc-command (if is-windows
                             (list effective-shell)
                           (list "/bin/sh" "-c" shell-command)))
           (conn-type (if is-windows 'pipe 'pty)))
      (message "vtermrs: Creating terminal %dx%d (Direct mode)" width height)
      (let ((term (vtermrs--new height width vtermrs-max-scrollback nil nil nil nil nil)))
        (setq vtermrs--term term
              vtermrs--last-size (cons height width))
        ;; Set up async channel for Emacs 28+ (before starting shell process)
        (when (vtermrs--setup-async-channel)
          (message "vtermrs: Using async channel for event notification"))
        (let* ((process-environment
                (append vtermrs-environment
                        (list (format "TERM=%s" vtermrs-term-environment-variable)
                              "COLORTERM=truecolor"
                              "INSIDE_EMACS=vterm"
                              (format "LINES=%d" height)
                              (format "COLUMNS=%d" width))
                        (vtermrs--identity-environment)
                        process-environment))
               (proc (make-process
                      :name "vtermrs"
                      :buffer buf
                      :command proc-command
                      :filter vtermrs--process-filter
                      :sentinel #'vtermrs--sentinel
                      :connection-type conn-type
                      :file-handler t)))
          (setq vtermrs--process proc)
          ;; Emacs would size the PTY for its own idea of the window.
          (process-put proc 'adjust-window-size-function #'ignore)
          (set-process-query-on-exit-flag proc nil)
          (unless is-windows
            (set-process-window-size proc height width)))))))

(defvar vtermrs--adjust-size-function nil
  "Function that decides about the size of terminals in direct mode, or nil.
It gets the process and the windows that show it, and returns the size as
\(WIDTH . HEIGHT), or nil to leave the terminal as it is.")

(defun vtermrs--size-for-windows (windows max-height max-width)
  "Return the size (HEIGHT . WIDTH) that fits in all WINDOWS.
It is at most MAX-HEIGHT and MAX-WIDTH."
  (cons (min max-height (max 1 (apply #'min (mapcar #'vtermrs--window-lines windows))))
        (min max-width (max 2 (apply #'min (mapcar #'vtermrs--window-columns windows))))))

(defun vtermrs--resize-to-window ()
  "Make the terminal fit in every window that shows it.
Without one, make it fit in the selected window."
  (when (or vtermrs--term (bound-and-true-p vtermrs--server-mode))
    (let* ((windows (or (vtermrs--shown-windows (current-buffer))
                        (list (selected-window))))
           (server-p (bound-and-true-p vtermrs--server-mode))
           (new-size
            (cond
             (server-p (vtermrs--size-for-windows windows 200 400))
             (vtermrs--adjust-size-function
              ;; It is asked once copy mode ends, as it may remember the windows
              ;; that it was asked about.
              (pcase (unless vtermrs-copy-mode
                       (funcall vtermrs--adjust-size-function vtermrs--process windows))
                (`(,(and width (pred integerp)) . ,(and height (pred integerp)))
                 (cons (max 1 height) (max 2 width)))))
             (t (vtermrs--size-for-windows windows 500 1000))))
           (height (car new-size))
           (width (cdr new-size)))
      (when (and new-size (not (equal new-size vtermrs--last-size)))
        (if server-p
            (progn
              (when vtermrs--term
                (vtermrs--set-size vtermrs--term height width))
              (vtermrs--server-send-resize height width)
              (setq vtermrs--last-size new-size))
          (when (and vtermrs--process (process-live-p vtermrs--process))
            (set-process-window-size vtermrs--process height width)
            (vtermrs--set-size vtermrs--term height width)
            (setq vtermrs--last-size new-size)
            (unless (bound-and-true-p vtermrs-copy-mode)
              (setq vtermrs--render-pending t)
              (vtermrs--do-render))))))))

(defun vtermrs--fit-to-windows ()
  "Resize the terminal of this buffer if a window shows it."
  (when (and (derived-mode-p 'vtermrs-mode)
             (vtermrs--shown-windows (current-buffer)))
    (vtermrs--resize-to-window)))

(defun vtermrs--window-size-change (&optional _frame)
  "Resize each terminal that a window shows, after windows changed.
The size does not depend on the selected window, so it is looked for once."
  (dolist (buf (delete-dups (mapcar #'window-buffer (vtermrs--shown-windows))))
    (when (buffer-live-p buf)
      (with-current-buffer buf
        (vtermrs--fit-to-windows)))))

(add-hook 'window-size-change-functions #'vtermrs--window-size-change)
;; Another window may be the smallest one now.
(add-hook 'window-buffer-change-functions #'vtermrs--window-size-change)
(add-hook 'window-selection-change-functions #'vtermrs--window-size-change)
(add-hook 'after-delete-frame-functions #'vtermrs--window-size-change)

;;; ============================================================
;;; Public API
;;; ============================================================

(defun vtermrs-set-render-method (method)
  "Set rendering method to METHOD.
METHOD should be one of: `normal', `row-diff', `char-diff'."
  (interactive
   (list (intern (completing-read "Render method: "
                                  '("normal" "row-diff" "char-diff")
                                  nil t))))
  (setq vtermrs-render-method method)
  (when (and (derived-mode-p 'vtermrs-mode) vtermrs--term)
    (when (and (user-ptrp vtermrs--term) (fboundp 'vtermrs--reset-render-cache))
      (vtermrs--reset-render-cache vtermrs--term))
    (when (fboundp 'vtermrs--invalidate)
      (vtermrs--invalidate))
    (setq vtermrs--render-pending t)
    (vtermrs--do-render))
  (message "vtermrs render method set to: %s" method))

(defun vtermrs-set-frame-rate (fps)
  "Set frame rate to FPS."
  (interactive "nFrame rate (0 to disable): ")
  (setq vtermrs-frame-rate fps)
  (message "vtermrs frame rate set to: %d" fps))

(defun vtermrs-version ()
  "Return vtermrs version string."
  (interactive)
  (message "vtermrs %s (Rust-based terminal emulator)" vtermrs-version))

;;; ============================================================
;;; Event Handlers (OSC/CSI intercepted events)
;;; ============================================================

(defcustom vtermrs-enable-osc52-clipboard-read nil
  "Let programs in the terminal read the clipboard with OSC 52.
Any program, also on a remote host, can then see what you copied."
  :type 'boolean
  :group 'vtermrs)

(defvar vtermrs-enable-osc52-clipboard t
  "When non-nil, allow terminal applications to set the clipboard via OSC 52.
See `vtermrs-enable-osc52-clipboard-read' for reading it.")

(defvar vtermrs-osc52-clipboard-selection 'clipboard
  "Which selection to use for OSC 52 clipboard operations.
Can be `clipboard', `primary', or `both'.")

(defvar vtermrs-hyperlink-handler #'browse-url
  "Function to call when a hyperlink is activated.
The function receives the URL as its argument.")

(defun vtermrs--cleanup-unhandled-image-event (event)
  "Delete any Rust-owned temporary image file carried by an unhandled EVENT
if ownership has not already been registered in `vtermrs--owned-temp-images' (R24-H03, R25-M01)."
  (when (listp event)
    (let ((path (pcase (car event)
                  ('inline-image
                   (when (equal (nth 2 event) "temp-file") (nth 3 event)))
                  ('kitty-image
                   (when (equal (nth 3 event) "temp-file") (nth 4 event))))))
      (when (and (stringp path) (not (string-empty-p path)) (not (string-match-p "\0" path)))
        (let ((expanded (expand-file-name path)))
          (unless (and (hash-table-p vtermrs--owned-temp-images)
                       (gethash expanded vtermrs--owned-temp-images))
            (vtermrs--delete-owned-temp-image path t)))))))

(defun vtermrs--handle-events (events)
  "Handle EVENTS returned from `vtermrs--poll-events'.
Isolates errors per event and cleans up any unhanded-over Rust-owned image
temp files via nested `unwind-protect' even if interrupted by quit (C-g) (R24-H03, R25-M01)."
  (when (and events (listp events))
    (let ((rang-bell nil)
          ;; A command of the shell or a hook may switch to another buffer.
          (buf (current-buffer))
          (remaining events))
      (unwind-protect
          (while (and remaining (buffer-live-p buf))
            (let ((event (pop remaining))
                  (event-done nil))
              (when (listp event)
                (unwind-protect
                    (condition-case err
                        (with-current-buffer buf
                          (pcase (car event)
          ('clipboard-set
           (vtermrs--handle-clipboard-set (nth 1 event) (nth 2 event)))
          ('clipboard-query
           (vtermrs--handle-clipboard-query (nth 1 event)))
          ('mouse-mode-changed
           (vtermrs--handle-mouse-mode-changed (nth 1 event) (nth 2 event)))
          ('cursor-visibility
           (vtermrs--handle-cursor-visibility (nth 1 event)))
          ('notification
           (vtermrs--handle-notification (nth 1 event) (nth 2 event)))
          ('program-status
           (vtermrs--handle-program-status
            (nth 1 event) (nth 2 event) (nth 3 event)
            (nth 4 event) (nth 5 event) (nth 6 event) (nth 7 event)))
          ('program-status-query
           (vtermrs--handle-program-status-query))
          ('focus-events-changed
           (vtermrs--set-focus-events (nth 1 event)))
          ('bracketed-paste-changed
           (setq vtermrs--server-bracketed-paste (nth 1 event)))
          ('terminal-reply
           (vtermrs--handle-terminal-reply (nth 1 event)))
          ('directory-changed
           (vtermrs--handle-directory-changed (nth 1 event) t))
          ('host-directory-changed
           (vtermrs--handle-host-directory-changed (nth 1 event) (nth 2 event)))
          ('title-changed
           (vtermrs--handle-title-changed (nth 1 event)))
          ('badge-changed
           (vtermrs--handle-badge-changed (nth 1 event)))
          ('user-var-changed
           (vtermrs--handle-user-var-changed (nth 1 event) (nth 2 event)))
          ('attention-request
           (vtermrs--handle-attention-request (nth 1 event)))
          ('inline-image
           (let ((vtermrs--image-anchor (vtermrs--next-image-anchor)))
             (vtermrs--handle-inline-image (nth 1 event) (nth 2 event) (nth 3 event)
                                           (nth 4 event) (nth 5 event) (nth 6 event))))
          ('file-transfer
           (vtermrs--handle-file-transfer (nth 1 event) (nth 2 event)
                                          (nth 3 event) (nth 4 event)))
          ('audio-data
           (vtermrs--handle-audio-data (nth 1 event) (nth 2 event) (nth 3 event)))
          ('kitty-image
           (let ((vtermrs--image-anchor
                  (and (vtermrs--image-event-shown-p event)
                       (vtermrs--next-image-anchor))))
             (vtermrs--handle-kitty-image (nth 1 event) (nth 2 event) (nth 3 event)
                                          (nth 4 event) (nth 5 event) (nth 6 event)
                                          (nth 7 event) (nth 8 event) (nth 9 event)
                                          (nth 10 event) (nth 11 event)
                                          (nth 12 event) (nth 13 event))))
          ('icon-name-changed
           (vtermrs--handle-icon-name-changed (nth 1 event)))
          ('window-title-changed
           (vtermrs--handle-window-title-changed (nth 1 event)))
          ('color-changed
           (vtermrs--handle-color-changed (nth 1 event) (nth 2 event) (nth 3 event)))
          ('color-query
           (vtermrs--handle-color-query (nth 1 event) (nth 2 event)))
          ('kitty-color-query
           (vtermrs--handle-kitty-color-query (cdr event)))
          ('color-scheme-query
           (vtermrs--report-color-scheme))
          ('kitty-keyboard-query
           (vtermrs--handle-kitty-keyboard-query (nth 1 event)))
          ('cursor-shape-changed
           (vtermrs--handle-cursor-shape-changed (nth 1 event)))
          ('shell-integration
           (vtermrs--handle-shell-integration (nth 1 event) (nth 2 event)))
          ('context-start
           (vtermrs--handle-context-start (nth 1 event) (nth 2 event) (nth 3 event)
                                          (nth 4 event) (nth 5 event) (nth 6 event)))
          ('context-end
           (vtermrs--handle-context-end (nth 1 event) (nth 2 event) (nth 3 event)))
          ('move-screen-to-scrollback
           (vtermrs--handle-move-screen-to-scrollback))
          ('unscroll
           (vtermrs--handle-unscroll (nth 1 event)))
          ('bell
           (when (and vtermrs-enable-bell (not rang-bell))
             (setq rang-bell t)
             (ding)))
          ('sixel-image
           (let ((vtermrs--image-anchor (vtermrs--next-image-anchor)))
             (vtermrs--handle-sixel-image (nth 1 event) (nth 2 event) (nth 4 event))))
          ('window-size-query
           (vtermrs--handle-window-size-query (nth 1 event)))
          ('emacs-shell-command
           (vtermrs--handle-emacs-shell-command (nth 1 event) (nth 2 event)))
          ('progress
           (vtermrs--handle-progress (nth 1 event) (nth 2 event)))
          ('termprop
           (vtermrs--handle-termprop (nth 1 event) (nth 2 event)))
          ('color-stack-push
           (vtermrs--handle-color-stack-push (nth 1 event)))
          ('color-stack-pop
           (vtermrs--handle-color-stack-pop (nth 1 event)))
          ('pointer-shape-changed
           (setq vtermrs--pointer-shape (nth 1 event)))
          ('pointer-shape-push
           (when (< (length vtermrs--pointer-shape-stack) 32)
             (push vtermrs--pointer-shape vtermrs--pointer-shape-stack))
           (setq vtermrs--pointer-shape (nth 1 event)))
          ('pointer-shape-pop
           (when vtermrs--pointer-shape-stack
             (setq vtermrs--pointer-shape (pop vtermrs--pointer-shape-stack))))
          ('locale-changed
           (setq vtermrs--locale (nth 1 event)))
          ('font-size-changed
           (setq vtermrs--font-size (nth 1 event))
           (run-hook-with-args 'vtermrs-font-size-hook (nth 1 event)))
          ('emoji-style-changed
           (setq vtermrs--emoji-style (nth 1 event)))
          ('windows-terminal-action
           (run-hook-with-args 'vtermrs-windows-terminal-action-hook
                               (nth 1 event) (nth 2 event))))
                          (setq event-done t))
                      (error
                       (message "vtermrs: Event %S error: %s"
                                (car event) (error-message-string err))))
                  (unless event-done
                    (vtermrs--cleanup-unhandled-image-event event))))))
        (dolist (ev remaining)
          (vtermrs--cleanup-unhandled-image-event ev))))))

(defun vtermrs--cell-pixels ()
  "Return the size of a cell of this terminal as (HEIGHT . WIDTH) in pixels.
Without a graphical frame that shows it, this is a common size."
  (let ((window (get-buffer-window (current-buffer) t)))
    (if (and window (display-graphic-p (window-frame window)))
        (with-selected-window window
          (cons (max 1 (window-default-line-height)) (max 1 (default-font-width))))
      '(16 . 8))))

(defun vtermrs--handle-window-size-query (&optional kind)
  "Reply to CSI KIND t, for 14, 16 or 18, or to ReportCellSize of OSC 1337.
These ask for the size of the text area in pixels, of a cell, or in cells."
  (when (vtermrs--process-live-p)
    (let ((cell (vtermrs--cell-pixels))
          (rows (or (car vtermrs--last-size) 24))
          (columns (or (cdr vtermrs--last-size) 80)))
      (vtermrs--send-to-process
       vtermrs--process
       (pcase kind
         (16 (format "\033[6;%d;%dt" (car cell) (cdr cell)))
         (18 (format "\033[8;%d;%dt" rows columns))
         (1337 (format "\033]1337;ReportCellSize=%.1f;%.1f;1.0\033\\" (car cell) (cdr cell)))
         (_ (format "\033[4;%d;%dt" (* rows (car cell)) (* columns (cdr cell)))))))))

(defun vtermrs--handle-emacs-shell-command (command args)
  "Execute allowlisted Emacs COMMAND with ARGS from OSC 51;E.
Files on another host are refused: output must not make Emacs connect to it."
  (when (stringp command)
    (let* ((entry (assoc command vtermrs-eval-cmds))
           (fn (cadr entry)))
      (cond
       ((not (functionp fn)))
       ((and (listp args)
             (cl-some (lambda (arg) (and (stringp arg) (vtermrs--foreign-file-p arg))) args))
        (message "vtermrs: OSC 51 command %s refused: it names a file on another host" command))
       (t
        (condition-case err
            (apply fn (if (listp args) args nil))
          (error
           (message "vtermrs: OSC 51 command %s failed: %s"
                    command (error-message-string err)))))))))

(defun vtermrs--handle-progress (state percent)
  "Handle OSC 9;4 progress STATE and PERCENT (0..100)."
  (let ((pct (if (integerp percent) (max 0 (min 100 percent)) 0)))
    (setq vtermrs--progress (if (eq state 'hidden) nil (cons state pct)))
    (run-hook-with-args 'vtermrs-progress-hook state pct)))

(defvar-local vtermrs--term-props-order nil
  "FIFO list (oldest-first) of keys in `vtermrs--term-props' for bounded eviction (R23-H02).")

(defvar-local vtermrs--term-props-bytes 0
  "Total stored byte size of keys+values in `vtermrs--term-props' (R23-H02).")

(defun vtermrs--ensure-term-props-table ()
  "Ensure buffer-local `vtermrs--term-props' is an isolated hash table (R23-H02)."
  (unless (and (hash-table-p vtermrs--term-props)
               (not (eq vtermrs--term-props (default-value 'vtermrs--term-props))))
    (setq vtermrs--term-props (make-hash-table :test 'equal)
          vtermrs--term-props-order nil
          vtermrs--term-props-bytes 0))
  vtermrs--term-props)

(defun vtermrs--handle-termprop (name value)
  "Handle terminal property NAME with VALUE using a bounded O(1) hash table with FIFO eviction (R23-H02)."
  (when (and (stringp name)
             (> (length name) 0)
             (<= (length name) 256)
             (or (null value)
                 (and (stringp value) (<= (length value) 4096))))
    (let* ((table (vtermrs--ensure-term-props-table))
           (max-entries 256)
           (max-bytes (* 256 1024))
           (old (gethash name table)))
      (when (stringp old)
        (setq vtermrs--term-props-bytes
              (max 0 (- vtermrs--term-props-bytes (+ (length name) (length old)))))
        (setq vtermrs--term-props-order (delete name vtermrs--term-props-order)))
      (if (stringp value)
          (progn
            (puthash name value table)
            (setq vtermrs--term-props-order (nconc vtermrs--term-props-order (list name)))
            (setq vtermrs--term-props-bytes
                  (+ vtermrs--term-props-bytes (length name) (length value)))
            (while (and (or (> (hash-table-count table) max-entries)
                            (> vtermrs--term-props-bytes max-bytes))
                        (cdr vtermrs--term-props-order))
              (let* ((evict-k (pop vtermrs--term-props-order))
                     (evict-v (gethash evict-k table)))
                (when (stringp evict-v)
                  (setq vtermrs--term-props-bytes
                        (max 0 (- vtermrs--term-props-bytes
                                  (+ (length evict-k) (length evict-v))))))
                (remhash evict-k table))))
        (remhash name table)))
    (run-hook-with-args 'vtermrs-termprop-hook name value)))

(defun vtermrs--handle-color-stack-push (colors)
  "Push current buffer-local color snapshot onto `vtermrs--color-stack'
and apply any override COLORS from OSC 30001.
Evicts the oldest snapshot when depth reaches 16 (matching server mode)."
  (when (>= (length vtermrs--color-stack) 16)
    (setq vtermrs--color-stack (cl-subseq vtermrs--color-stack 0 15)))
  (push (list :fg vtermrs--foreground-color
              :bg vtermrs--background-color
              :cursor vtermrs--cursor-color
              :mouse-fg vtermrs--mouse-fg-color
              :mouse-bg vtermrs--mouse-bg-color
              :selection-fg vtermrs--selection-fg-color
              :selection-bg vtermrs--selection-bg-color
              :special-colors (copy-alist vtermrs--special-colors)
              :palette (and (vectorp vtermrs--custom-palette)
                            (copy-sequence vtermrs--custom-palette)))
        vtermrs--color-stack)
  (when (listp colors)
    (dolist (entry colors)
      (when (and (listp entry) (>= (length entry) 3))
        (vtermrs--handle-color-changed (nth 0 entry) (nth 1 entry) (nth 2 entry))))))

(defun vtermrs--handle-color-stack-pop (count)
  "Pop COUNT saved color snapshots from `vtermrs--color-stack'.
Restores foreground, background, cursor, selection colors, and custom OSC 4
palette overrides. Clamps iterations to actual stack depth (R22-H03)."
  (let ((n (min (max 1 (if (integerp count) count 1))
                (length vtermrs--color-stack)))
        (did-pop nil)
        (popped nil))
    (while (and (> n 0) vtermrs--color-stack)
      (setq popped (pop vtermrs--color-stack)
            did-pop t
            n (1- n)))
    (when did-pop
      (if (and (listp popped) (keywordp (car popped)))
          (progn
            (setq vtermrs--custom-palette (plist-get popped :palette)
                  vtermrs--mouse-fg-color (plist-get popped :mouse-fg)
                  vtermrs--mouse-bg-color (plist-get popped :mouse-bg)
                  vtermrs--selection-fg-color (plist-get popped :selection-fg)
                  vtermrs--selection-bg-color (plist-get popped :selection-bg)
                  vtermrs--special-colors (copy-alist (plist-get popped :special-colors)))
            (vtermrs--handle-color-changed 'foreground nil (plist-get popped :fg))
            (vtermrs--handle-color-changed 'background nil (plist-get popped :bg))
            (vtermrs--handle-color-changed 'cursor nil (plist-get popped :cursor))
            (when (and vtermrs--term (fboundp 'vtermrs--reset-render-cache))
              (vtermrs--reset-render-cache vtermrs--term)
              (vtermrs--schedule-render)))
        (setq vtermrs--custom-palette popped)))))

(defvar vtermrs--kitty-id-given nil
  "Non-nil while showing a Kitty image for which the program gave no id.")

(defvar vtermrs--kitty-z nil
  "The z-index of the Kitty image that is being shown, or nil if it is no such.")

(defun vtermrs--image-cells (image)
  "Return how many columns and rows IMAGE, or (SLICE IMAGE), covers, as a cons."
  (let ((size (if (eq (car-safe (car-safe image)) 'slice)
              (cons (nth 3 (car image)) (nth 4 (car image)))
            (condition-case nil
                (image-size image t)
              ;; There is no graphical frame.
              (error '(1 . 1))))))
(cons (max 1 (ceiling (car size) (frame-char-width)))
      (max 1 (ceiling (cdr size) (frame-char-height))))))

(defun vtermrs--same-kitty-image-p (ov id placement)
  "Whether overlay OV shows the Kitty image ID as PLACEMENT, or both are none.
Images that came without an id get another each time, so that any of them counts
as the same, see `vtermrs--kitty-id-given'."
  (let ((old (overlay-get ov 'vtermrs-kitty-id)))
    (and (equal (overlay-get ov 'vtermrs-kitty-placement) placement)
         (or (equal old id)
             (and (not placement) vtermrs--kitty-id-given (overlay-get ov 'vtermrs-kitty-id-given))))))

(defun vtermrs--place-image-overlay (image placeholder &optional file-path kitty-id placement)
  "Display IMAGE as a non-destructive `vtermrs-image' overlay at line end.
IMAGE can also be (SLICE IMAGE), to show a part.  PLACEMENT is the number of the
placement of the Kitty image KITTY-ID, or nil.
Does not insert raw text or newlines into the terminal buffer, so buffer line
counts stay synchronized with the VT grid and scoped `vtermrs' text redraws
do not wipe the image."
  (let* ((anchor (or (and vtermrs--image-anchor
                          (vtermrs--image-position (nth 0 vtermrs--image-anchor)
                                                   (nth 2 vtermrs--image-anchor)))
                     (line-end-position)))
         ;; The same image drawn again at the same place replaces the old one.
         (_ (if vtermrs--image-anchor
                (dolist (old vtermrs--images)
                  (when (and (equal (cl-subseq (cdr old) 0 3) vtermrs--image-anchor)
                             (vtermrs--same-kitty-image-p (car old) kitty-id placement))
                    (vtermrs--delete-image old)))
              (dolist (old (overlays-in anchor anchor))
                (when (and (overlay-get old 'vtermrs-image)
                           (vtermrs--same-kitty-image-p old kitty-id placement))
                  (vtermrs--delete-image (list old))))))
         (ov (make-overlay anchor anchor nil t nil))
         (str (concat "\n" (propertize (if (member placeholder '(nil "")) "[image]" placeholder)
                                       'display image))))
    (overlay-put ov 'vtermrs-image t)
    (overlay-put ov 'vtermrs-image-spec
                 (if (eq (car-safe (car-safe image)) 'slice) (nth 1 image) image))
    (when vtermrs--kitty-z
  (overlay-put ov 'vtermrs-kitty-z vtermrs--kitty-z)
  (overlay-put ov 'vtermrs-image-cells (vtermrs--image-cells image)))
    (overlay-put ov 'after-string str)
    (when file-path
      (overlay-put ov 'vtermrs-image-file file-path))
    (when kitty-id
      (overlay-put ov 'vtermrs-kitty-id kitty-id)
      (overlay-put ov 'vtermrs-kitty-placement placement)
      (overlay-put ov 'vtermrs-kitty-id-given vtermrs--kitty-id-given))
    (when vtermrs--image-anchor
      (setq vtermrs--images
            (append vtermrs--images
                    (list (cons ov (append vtermrs--image-anchor (list nil)))))))
    ov))

;;; Images at placeholders
;;
;; A program can send an image without a place (U=1) and write U+10EEEE into the
;; cells where it has to be.  The color of such a cell is the id of the image, and
;; marks on it tell the row and the column of the image that the cell shows.

(defconst vtermrs--placeholder #x10EEEE
  "The character of a cell that shows a part of an image.")

(defconst vtermrs--placeholder-marks
  (let ((table (make-hash-table :test 'eql)) (n -1))
    (dolist (range '(#x305 (#x30D . #x30E) #x310 #x312 (#x33D . #x33F) #x346 (#x34A . #x34C) (#x350 .
          #x352) #x357 #x35B (#x363 . #x36F) (#x483 . #x487) (#x592 . #x595) (#x597
          . #x599) (#x59C . #x5A1) (#x5A8 . #x5A9) (#x5AB . #x5AC) #x5AF #x5C4
          (#x610 . #x617) (#x657 . #x65B) (#x65D . #x65E) (#x6D6 . #x6DC) (#x6DF .
          #x6E2) #x6E4 (#x6E7 . #x6E8) (#x6EB . #x6EC) #x730 (#x732 . #x733) (#x735
          . #x736) #x73A #x73D (#x73F . #x741) #x743 #x745 #x747 (#x749 . #x74A)
          (#x7EB . #x7F1) #x7F3 (#x816 . #x819) (#x81B . #x823) (#x825 . #x827)
          (#x829 . #x82D) #x951 (#x953 . #x954) (#xF82 . #xF83) (#xF86 . #xF87)
          (#x135D . #x135F) #x17DD #x193A #x1A17 (#x1A75 . #x1A7C) #x1B6B (#x1B6D .
          #x1B73) (#x1CD0 . #x1CD2) (#x1CDA . #x1CDB) #x1CE0 (#x1DC0 . #x1DC1)
          (#x1DC3 . #x1DC9) (#x1DCB . #x1DCC) (#x1DD1 . #x1DE6) #x1DFE (#x20D0 .
          #x20D1) (#x20D4 . #x20D7) (#x20DB . #x20DC) #x20E1 #x20E7 #x20E9 #x20F0
          (#x2CEF . #x2CF1) (#x2DE0 . #x2DFF) #xA66F (#xA67C . #xA67D) (#xA6F0 .
          #xA6F1) (#xA8E0 . #xA8F1) #xAAB0 (#xAAB2 . #xAAB3) (#xAAB7 . #xAAB8)
          (#xAABE . #xAABF) #xAAC1 (#xFE20 . #xFE26) #x10A0F #x10A38 (#x1D185 .
          #x1D189) (#x1D1AA . #x1D1AD) (#x1D242 . #x1D244))
                   table)
      (cl-loop for mark from (or (car-safe range) range) to (or (cdr-safe range) range)
               do (puthash mark (cl-incf n) table))))
  "The number that each mark on a placeholder means, as Kitty defines them.")

(defvar-local vtermrs--virtual-images nil
  "Images to show at placeholders, as an alist from ids to (COLUMNS . ROWS).")

(defun vtermrs--placeholder-ids ()
  "Return an alist from colors to the ids of `vtermrs--virtual-images'."
  (cl-loop for (id . _) in vtermrs--virtual-images
           for low = (logand id #xFFFFFF)
           collect (cons (format "#%06x" low) id)
           when (< low 256)
           collect (cons (downcase (or (vtermrs--indexed-color-to-hex low) "")) id)))

(defun vtermrs--next-placeholder-cell (last)
  "Return the cell (COLOR ROW COLUMN HIGH) at point, and move behind it.
LAST is the cell before it in the row, or nil, which supplies what is left out."
  (let* ((face (get-char-property (point) 'face))
         (color (and (consp face) (ignore-errors (plist-get face :foreground))))
         (last (and last (equal color (car last)) last))
         (marks nil))
    (forward-char 1)
    (while (and (< (length marks) 3) (char-after)
                (gethash (char-after) vtermrs--placeholder-marks))
      (push (gethash (char-after) vtermrs--placeholder-marks) marks)
      (forward-char 1))
    (pcase-let* ((`(,row ,column ,high) (reverse marks))
                 (follows (and last (or (null row) (= row (nth 1 last))))))
      (list color
            (or row (nth 1 last) 0)
            (or column (if follows (1+ (nth 2 last)) 0))
            (or high (if follows (nth 3 last) 0))))))

(defun vtermrs--placeholder-image (id)
  "Return the image with ID for its placeholders, and its COLUMNS and ROWS.
The value is (IMAGE COLUMNS ROWS WIDTH HEIGHT), with the size of a cell last."
  (when-let* ((size (alist-get id vtermrs--virtual-images))
              (table (vtermrs--ensure-kitty-images))
              (entry (gethash id table)))
    (let* ((data (and (eq (car-safe entry) 'data) (cdr entry)))
           (file (and (eq (car-safe entry) 'file) (cdr entry)))
           (width (default-font-width)) (height (default-font-height))
           ;; Without a size the image takes the cells that it needs.
           (own (and (or (< (car size) 1) (< (cdr size) 1))
                     (image-size (create-image (or data file) nil (and data t) :scale 1.0) t)))
           (columns (if (> (car size) 0) (car size) (max 1 (ceiling (car own) width))))
           (rows (if (> (cdr size) 0) (cdr size) (max 1 (ceiling (cdr own) height)))))
      (when-let* ((image (vtermrs--create-sized-image
                          data file (* columns width) (* rows height) t nil nil)))
        ;; This leaves the height of the line as it is with text.
        (list (append image '(:ascent center)) columns rows width height)))))

(defun vtermrs--placeholders-start ()
  "Return a position with all placeholders that a redraw brought behind it.
These are on the screen, or went from there to the history just now."
  (save-excursion
    (goto-char (point-max))
    (if (not (or vtermrs--server-mode (consp vtermrs--last-size)))
        (point-min)
      (if vtermrs--server-mode
          (goto-char (vtermrs--server-screen-top))
        (forward-line (- 1 (car vtermrs--last-size))))
      (let ((start (point)) (string (string vtermrs--placeholder)))
        (while (and (search-backward string nil t)
                    (not (get-text-property (point) 'vtermrs-placeholder)))
          (setq start (line-beginning-position))
          (goto-char start))
        start))))

(defun vtermrs--show-placeholders (&optional all)
  "Show images at the placeholders that a redraw brought, or at ALL new ones."
  (when (or all vtermrs--virtual-images)
    (let ((ids (vtermrs--placeholder-ids)) (images nil)
          (string (string vtermrs--placeholder)) (case-fold-search nil))
      (with-silent-modifications
        (save-excursion
          (save-restriction
            (widen)
            (goto-char (if all (point-min) (vtermrs--placeholders-start)))
            (when (eq vtermrs-render-method 'char-diff)
              ;; This may have replaced a part of a row.
              (vtermrs--forget-placeholders (point) (point-max)))
            (while (search-forward string nil t)
              (goto-char (match-beginning 0))
              (if (get-text-property (point) 'vtermrs-placeholder)
                  (goto-char (next-single-property-change
                              (point) 'vtermrs-placeholder nil (point-max)))
                (vtermrs--show-placeholder-run
                 ids (lambda (id)
                       (cdr (or (assq id images)
                                (car (push (cons id (vtermrs--placeholder-image id))
                                           images))))))))))))))

(defun vtermrs--forget-placeholders (start end &optional id)
  "Show no images from START to END, so that they are looked for again.
With ID, this is only for the image with that id and for cells without one."
  (while (setq start (text-property-not-all start end 'vtermrs-placeholder nil))
    (let ((next (next-single-property-change start 'vtermrs-placeholder nil end)))
      (when (or (null id) (memql (get-text-property start 'vtermrs-placeholder) (list id 'none)))
        (remove-list-of-text-properties start next '(display vtermrs-placeholder)))
      (setq start next))))

(defun vtermrs--show-placeholder-run (ids image-of)
  "Show the part of an image at the placeholders after point that belong together.
IDS is from `vtermrs--placeholder-ids', and IMAGE-OF is called with an id."
  (let* ((start (point))
         (first (vtermrs--next-placeholder-cell nil))
         (last first) (count 1) (end (point)))
    (while (and (eql (char-after) vtermrs--placeholder)
                (let ((next (vtermrs--next-placeholder-cell last)))
                  (and (equal (car next) (car first))
                       (= (nth 1 next) (nth 1 first))
                       (= (nth 2 next) (1+ (nth 2 last)))
                       (= (nth 3 next) (nth 3 first))
                       (setq last next))))
      (setq count (1+ count)
            end (point)))
    (goto-char end)
    (pcase-let* ((`(,color ,row ,column ,high) first)
                 (id (cl-loop for (hex . id) in ids
                              when (and (equal hex (and (stringp color) (downcase color)))
                                        (= (ash id -24) high))
                              return id))
                 (`(,image ,columns ,rows ,width ,height)
                  (and id (display-graphic-p) (funcall image-of id))))
      (put-text-property
       start end 'display
       (if (and image (< row rows) (< column columns))
           (list (list 'slice (* column width) (* row height)
                       (* (min count (- columns column)) width) height)
                 image)
         (make-string count ?\s)))
      (put-text-property start end 'vtermrs-placeholder (or id 'none)))))

(defun vtermrs--set-virtual-image (id columns rows)
  "Show the image with ID at its placeholders in COLUMNS and ROWS, or no longer.
ID nil is every image, COLUMNS nil is no longer."
  (setq vtermrs--virtual-images
        (and id (assq-delete-all id vtermrs--virtual-images)))
  (when columns
    ;; There are marks for 297 rows and columns.
    (push (cons id (cons (min 297 columns) (min 297 rows))) vtermrs--virtual-images)
    ;; Programs that delete nothing must not make this slower and slower.
    (when-let* ((rest (nthcdr 255 vtermrs--virtual-images)))
      (setcdr rest nil)))
  (with-silent-modifications
    (save-restriction
      (widen)
      (vtermrs--forget-placeholders (point-min) (point-max) id)))
  (vtermrs--show-placeholders t))

(defun vtermrs--handle-sixel-image (width height ppm-b64)
  "Render decoded Sixel P6 PPM image in GUI Emacs when inline images are enabled."
  (when (and vtermrs-enable-inline-images
             (display-graphic-p)
             (stringp ppm-b64)
             (integerp width) (integerp height)
             (>= width 1) (<= width 4096)
             (>= height 1) (<= height 4096))
    (condition-case err
        (let* ((ppm-bytes (base64-decode-string ppm-b64))
               (img (create-image ppm-bytes 'pbm t)))
          (when img
            (let ((inhibit-read-only t)
                  (inhibit-modification-hooks t))
              (vtermrs--place-image-overlay img "[sixel]"))))
      (error
       (message "vtermrs: Failed to render Sixel image: %s"
                (error-message-string err))))))

(defun vtermrs--handle-move-screen-to-scrollback ()
  "Handle CSI 22 J - move current screen content to scrollback.
This clears the screen and moves its content to scrollback history."
  (when vtermrs--term
    (let ((inhibit-read-only t)
          (inhibit-modification-hooks t))
      (remove-overlays (point-min) (point-max) 'vtermrs t)
      (vtermrs--flush-and-remove-image-overlays (point-min) (point-max) 'vtermrs-image t)
      (setq vtermrs--sb-window-start 0
            vtermrs--sb-window-limit 0
            vtermrs--sb-pending-op nil)
      (erase-buffer)
      (when (and (user-ptrp vtermrs--term)
                 (fboundp 'vtermrs--sync-scrollback-window))
        (vtermrs--sync-scrollback-window vtermrs--term 0 0 0))
      (vtermrs--invalidate))))

(defun vtermrs--handle-unscroll (lines)
  "Handle CSI n +T - restore LINES from scrollback to screen.
This is the reverse of move-screen-to-scrollback."
  (when (and vtermrs--term (integerp lines) (> lines 0))
    (vtermrs--invalidate)))

(defun vtermrs--handle-clipboard-set (selection data)
  "Handle clipboard set event for SELECTION with DATA.
Guards against non-string or oversized (>1MB) payloads."
  (when (and vtermrs-enable-osc52-clipboard
             (stringp data)
             (<= (length data) (* 1024 1024)))
    (let ((target (cond
                   ((memq selection '(clipboard primary both)) selection)
                   ((member selection '("p" "primary")) 'primary)
                   ((member selection '("cp" "pc" "both")) 'both)
                   ((member selection '("c" "clipboard")) 'clipboard)
                   (t (or (bound-and-true-p vtermrs-osc52-clipboard-selection)
                          'clipboard)))))
      (when (display-graphic-p)
        (ignore-errors
          (pcase target
            ('clipboard (gui-set-selection 'CLIPBOARD data))
            ('primary (gui-set-selection 'PRIMARY data))
            ('both
             (gui-set-selection 'CLIPBOARD data)
             (gui-set-selection 'PRIMARY data))))))
    (kill-new data)))

(defun vtermrs--handle-clipboard-query (selection)
  "Handle clipboard query event for SELECTION.
Sends the clipboard content back to the terminal."
  (when (and vtermrs-enable-osc52-clipboard-read vtermrs--term vtermrs--process
             (or (not (processp vtermrs--process))
                 (process-live-p vtermrs--process)))
    (let* ((data (or (when (display-graphic-p)
                       (ignore-errors
                         (pcase selection
                           ('primary (gui-get-selection 'PRIMARY 'UTF8_STRING))
                           ('both (or (gui-get-selection 'CLIPBOARD 'UTF8_STRING)
                                      (gui-get-selection 'PRIMARY 'UTF8_STRING)))
                           (_ (gui-get-selection 'CLIPBOARD 'UTF8_STRING)))))
                     (car kill-ring)))
            (sel-name (cond
                       ((symbolp selection) (symbol-name selection))
                       ;; Any other text of the program must not become input.
                       ((and (stringp selection)
                             (string-match-p "\\`[cpqs0-7]+\\'" selection))
                        selection)
                       (t "c")))
            (payload (cond
                      ((stringp data) data)
                      (data (format "%s" data))
                      (t "")))
            (response (vtermrs--encode-clipboard-response
                       vtermrs--term
                       sel-name
                       payload)))
      (when response
        (vtermrs--send-to-process vtermrs--process response)))))

(defun vtermrs-open-hyperlink-at-point (&optional event)
  "Open the OSC 8 hyperlink at point or mouse EVENT via `browse-url'.
A program that tracks the mouse gets EVENT instead."
  (interactive (list last-nonmenu-event))
  (let* ((start (and (consp event) (consp (event-start event)) (event-start event)))
         (win (and start (posn-window start)))
         (buf (if (window-live-p win) (window-buffer win) (current-buffer)))
         (pos (if start (posn-point start) (point))))
    (with-current-buffer buf
      (let ((uri (and (integerp pos) (get-text-property pos 'vtermrs-hyperlink))))
        (cond
         ((and start (vtermrs--mouse-enabled-for-event-p event))
          (vtermrs--mouse-event-to-terminal event))
         ((and (stringp uri) (not (string-empty-p uri)))
          (funcall (or vtermrs-hyperlink-handler #'browse-url) uri)))))))

(defvar vtermrs-hyperlink-map
  (let ((map (make-sparse-keymap)))
    (define-key map [mouse-1] #'vtermrs-open-hyperlink-at-point)
    (define-key map [mouse-2] #'vtermrs-open-hyperlink-at-point)
    (define-key map (kbd "C-c C-o") #'vtermrs-open-hyperlink-at-point)
    map)
  "Keymap active on OSC 8 hyperlink spans.")

(defun vtermrs--apply-hyperlink (col text uri)
  "Link TEXT at column COL of the line at point to URI.
Return `new', `old' if it already had that link, or nil if the text differs."
  (when (= (move-to-column col) col)
    (let ((end (+ (point) (length text))))
      (cond
       ((or (> end (line-end-position))
            (not (string= text (buffer-substring-no-properties (point) end))))
        nil)
       ((get-text-property (point) 'vtermrs-hyperlink) 'old)
       (t
        (add-text-properties
         (point) end
         (list 'vtermrs-hyperlink uri
               'help-echo uri
               'mouse-face 'highlight
               'follow-link t
               'keymap vtermrs-hyperlink-map))
        'new)))))

(defun vtermrs--apply-hyperlinks (&optional all)
  "Make the OSC 8 links of the terminal clickable after a redraw.
Links on the screen are set afresh every time, because an unchanged row is not
redrawn even if its link changed.  Scrollback links stay in place; if they are
gone, the scrollback was rebuilt and ALL of them are set again."
  (when-let* ((links (and (user-ptrp vtermrs--term)
                          (vtermrs--visible-links vtermrs--term all))))
    (let ((screen-start (pop links))
          (inhibit-read-only t)
          (inhibit-modification-hooks t)
          (modified (buffer-modified-p))
          (rebuilt nil)
          current)
      (save-excursion
        (goto-char (point-min))
        (forward-line (1- screen-start))
        (setq current screen-start)
        (remove-text-properties
         (point) (point-max)
         '(vtermrs-hyperlink nil help-echo nil mouse-face nil follow-link nil keymap nil))
        (pcase-dolist (`(,line ,col ,text ,uri ,settled) links)
          (beginning-of-line)
          (when (zerop (forward-line (- line current)))
            (when (and (eq (vtermrs--apply-hyperlink col text uri) 'new)
                       settled)
              (setq rebuilt t)))
          (setq current line)))
      (restore-buffer-modified-p modified)
      (when (and rebuilt (not all))
        (vtermrs--apply-hyperlinks t)))))

(defun vtermrs--redraw-final ()
  "Redraw everything once more when the process has ended."
  (if (fboundp 'vtermrs--redraw-force)
      (vtermrs--redraw-force vtermrs--term)
    (vtermrs--redraw vtermrs--term))
  (vtermrs--note-line-origin)
  (vtermrs--apply-hyperlinks)
  (vtermrs--take-image-ops)
  ;; Images that still wait for their event need the pending operations.
  (unless vtermrs--pending-deferred-events
    (vtermrs--sync-images)))

(defun vtermrs--handle-mouse-mode-changed (_mode _enabled)
  "Handle mouse mode change event by refreshing cached mouse state."
  (when vtermrs--term
    (setq vtermrs--mouse-mode (vtermrs--get-mouse-mode vtermrs--term))
    (vtermrs--sync-any-event-tracking)))

(defun vtermrs--handle-cursor-visibility (visible)
  "Handle DECTCEM (?25h/?25l) cursor visibility change.
Preserves visible navigation cursor while `vtermrs-copy-mode' is active."
  (setq vtermrs--cursor-visible (if visible t nil))
  (unless vtermrs-copy-mode
    (setq-local cursor-type (if visible vtermrs--cursor-shape nil))))

(defun vtermrs--handle-notification (title body)
  "Handle desktop notification with TITLE and BODY.
Falls back cleanly to `message' on macOS, headless, or non-D-Bus Emacs."
  (let ((safe-title (if (stringp title) title "vtermrs"))
        (safe-body (if (stringp body) body "")))
    (if (and (display-graphic-p)
             (featurep 'dbusbind)
             (fboundp 'notifications-notify))
        (condition-case nil
            (notifications-notify :title safe-title
                                  :body safe-body
                                  :urgency 'normal)
          (error
           (message "vtermrs notification: %s - %s" safe-title safe-body)))
      (message "vtermrs notification: %s - %s" safe-title safe-body))))

(defun vtermrs--foreign-file-p (name)
  "Return non-nil if NAME is a file on another host than this buffer is on."
  (let ((here (file-remote-p default-directory)))
    ;; Names like /x/../ssh:host: become remote only when they are expanded.
    ;; Expanding one that is remote already can connect.
    (unless (or (file-remote-p name)
                (and here (not (file-name-absolute-p name))))
      ;; Emacs leaves // and /.. at the start, but may drop them later.
      (setq name (replace-regexp-in-string "\\`\\(?:/+\\.\\.\\)*/+" "/" (expand-file-name name))))
    (let ((remote (file-remote-p name)))
      (and remote (not (equal remote here))))))

(defun vtermrs--handle-directory-changed (dir &optional already-decoded)
  "Handle OSC 7 directory change to DIR.
When ALREADY-DECODED is non-nil (e.g. from Rust OscInterceptor), skips
re-decoding `%XX' escapes so literal `%20' directory names are preserved.
Otherwise avoids double URL-decoding literal `%' directories when DIR already
exists, decodes UTF-8 percent-encoded paths if needed, and preserves any active
TRAMP remote prefix on `default-directory'.  A remote DIR is ignored."
  (when (and (stringp dir) (not (string-empty-p dir))
             ;; Output must not make Emacs connect to another host.
             (cl-notany (lambda (name)
                          (or (file-remote-p name) (vtermrs--foreign-file-p name)))
                        (if already-decoded (list dir) (list dir (url-unhex-string dir)))))
    (let* ((remote (file-remote-p default-directory))
           (apply-remote
            (lambda (p)
              (concat remote p)))
           (direct (funcall apply-remote (file-name-as-directory dir)))
           (has-hex-escape (and (not already-decoded)
                                (string-match-p "%[0-9a-fA-F][0-9a-fA-F]" dir)))
           (normalized
            (cond
             (already-decoded direct)
             (remote
              (if has-hex-escape
                  (funcall apply-remote
                           (file-name-as-directory
                            (decode-coding-string (url-unhex-string dir) 'utf-8)))
                direct))
             ((file-directory-p direct) direct)
             (has-hex-escape
              (funcall apply-remote
                       (file-name-as-directory
                        (decode-coding-string (url-unhex-string dir) 'utf-8))))
             (t direct))))
      (when (or remote (file-directory-p normalized))
        (setq default-directory normalized)))))

(defun vtermrs--handle-host-directory-changed (host dir)
  "Handle that the shell went to DIR on HOST, which Emacs does not run on.
That matters only if this buffer is on HOST too, through TRAMP."
  (let ((here (file-remote-p default-directory 'host))
        (short (lambda (name) (downcase (car (split-string name "\\."))))))
    (when (and here (equal (funcall short here) (funcall short host)))
      (vtermrs--handle-directory-changed dir t))))

(defun vtermrs--handle-title-changed (title)
  "Handle OSC 0 title change to TITLE via the sanitized window-title handler."
  (vtermrs--handle-window-title-changed title))

(defun vtermrs--handle-badge-changed (badge)
  "Handle badge change to BADGE with sanitization against mode-line injection."
  (when (stringp badge)
    (let* ((clean (replace-regexp-in-string "[\0-\x1f\x7f]" "" badge))
           (capped (if (> (length clean) 80) (substring clean 0 80) clean))
           (escaped (replace-regexp-in-string "%" "%%" capped t t)))
      (setq mode-line-process (format " [%s]" escaped)))))

(defun vtermrs--format-program-status-badge (status)
  "Format sanitized mode-line badge for OSC 7501 STATUS plist, or nil."
  (when status
    (let* ((state (plist-get status :state))
           (kind (plist-get status :kind))
           (progress (plist-get status :progress))
           (app (plist-get status :app))
           (label (concat
                   (if (and (stringp app) (not (string-empty-p app)))
                       (concat app ":")
                     "")
                   state
                   (if (and (stringp kind) (not (string-empty-p kind)))
                       (concat ":" kind)
                     "")
                   (if (integerp progress)
                       (format " %d%%" progress)
                     "")))
           (clean (replace-regexp-in-string "[\0-\x1f\x7f]" "" label))
           (capped (if (> (length clean) 80) (substring clean 0 80) clean))
           (escaped (replace-regexp-in-string "%" "%%" capped t t)))
      (format " [%s]" escaped))))

(defun vtermrs--handle-program-status (state kind progress id app title msg)
  "Handle OSC 7501 Program Status Protocol report with per-ID state tracking.
STATE is one of \"idle\", \"working\", \"blocked\", \"done\", \"error\", \"clear\"."
  (if (or (null state) (equal state "clear"))
      (progn
        (if (and (stringp id) (not (string-empty-p id)))
            (setq vtermrs--program-status-map
                  (cl-remove id vtermrs--program-status-map :key #'car :test #'equal))
          (setq vtermrs--program-status-map nil))
        (let ((active (cdar vtermrs--program-status-map)))
          (setq vtermrs--program-status active
                mode-line-process
                (or (vtermrs--format-program-status-badge active)
                    '(:eval (vtermrs--mode-line-indicator))))
          (force-mode-line-update)
          (run-hook-with-args 'vtermrs-program-status-hook active)))
    (let* ((key (and (stringp id) (not (string-empty-p id)) id))
           (status (list :state state
                         :kind kind
                         :progress progress
                         :id key
                         :app app
                         :title title
                         :msg msg)))
      (setq vtermrs--program-status-map
            (cons (cons key status)
                  (cl-remove key vtermrs--program-status-map :key #'car :test #'equal)))
      ;; Cap map to 64 entries to prevent unbounded growth
      (when (> (length vtermrs--program-status-map) 64)
        (setcdr (nthcdr 63 vtermrs--program-status-map) nil))
      (setq vtermrs--program-status status
            mode-line-process (vtermrs--format-program-status-badge status))
      (force-mode-line-update)
      (run-hook-with-args 'vtermrs-program-status-hook status))))

(defun vtermrs--handle-program-status-query ()
  "Reply to OSC 7501 feature-detection query (`ESC ] 7501 ; ? ST')."
  (when (and vtermrs--process (process-live-p vtermrs--process))
    (vtermrs--send-to-process vtermrs--process "\e]7501;ok\e\\")))

(defun vtermrs--identity ()
  "Return (NAME VERSION) of the terminal that `vtermrs-identify-as' names, or nil."
  (pcase vtermrs-identify-as
    ('ghostty '("ghostty" "1.2.0"))
    ('kitty '("kitty" "0.42.0"))))

(defun vtermrs--identity-answer ()
  "Return what that terminal answers a program that asks for its name, or nil."
  (pcase (vtermrs--identity)
    (`("kitty" ,version) (format "kitty(%s)" version))
    (`(,name ,version) (format "%s %s" name version))))

(defun vtermrs--identity-environment ()
  "Return the environment by which programs know that terminal."
  (pcase (vtermrs--identity)
    (`(,name ,version)
     (append (list (concat "TERM_PROGRAM=" name)
                   (concat "TERM_PROGRAM_VERSION=" version))
             (when (equal name "kitty")
               (list "KITTY_WINDOW_ID=1"))))))

(defun vtermrs--handle-terminal-reply (reply)
  "Write raw terminal query REPLY (e.g. DECRQM, XTVERSION) back to PTY."
  (when-let* ((answer (and (stringp reply) (string-prefix-p "\eP>|" reply)
                           (vtermrs--identity-answer))))
    (setq reply (concat "\eP>|" answer "\e\\")))
  (when (and (stringp reply) (not (string-empty-p reply))
             vtermrs--process (process-live-p vtermrs--process))
    (vtermrs--send-to-process vtermrs--process reply)))

(defun vtermrs-send-focus-event (focused)
  "Send DEC 1004 focus-in (`ESC[I') or focus-out (`ESC[O') when enabled."
  (when (and (bound-and-true-p vtermrs--focus-events-enabled)
             (not (bound-and-true-p vtermrs--server-ended)))
    (let ((seq (if focused "\e[I" "\e[O")))
      (cond
       ((bound-and-true-p vtermrs--server-mode)
        (vtermrs--server-send-input seq))
       ((and vtermrs--process (process-live-p vtermrs--process))
        (vtermrs--send-to-process vtermrs--process seq))))))

(defun vtermrs--focused-p ()
  "Return non-nil when keys go to this buffer.
The minibuffer does not count as leaving the window it was called from."
  (and (fboundp 'frame-focus-state)
       (cl-some (lambda (win)
                  (let ((frame (window-frame win)))
                    (and (frame-focus-state frame)
                         (eq win (if (eq (frame-selected-window frame) (minibuffer-window frame))
                                     (minibuffer-selected-window)
                                   (frame-selected-window frame))))))
                (vtermrs--shown-windows (current-buffer)))))

(defun vtermrs--set-focus-events (enabled)
  "Report changes of the focus from now on if ENABLED is non-nil."
  (if (and enabled vtermrs--focus-events-enabled)
      ;; The server says it again when it is connected again.
      (vtermrs--report-focus)
    (setq vtermrs--focus-events-enabled enabled
          vtermrs--focused (and enabled (vtermrs--focused-p)))))

(defun vtermrs--report-focus ()
  "Tell the program whether this terminal has the focus, unless it knows."
  (unless (bound-and-true-p vtermrs--server-ended)
    (let ((focused (vtermrs--focused-p)))
      (unless (eq (null focused) (null vtermrs--focused))
        (setq vtermrs--focused focused)
        (vtermrs-send-focus-event focused)))))

(defun vtermrs--on-focus-change (&optional _frame)
  "Tell the programs that asked for it whether their terminal has the focus now."
  (dolist (buf (buffer-list))
    (when (buffer-local-value 'vtermrs--focus-events-enabled buf)
      (with-current-buffer buf
        (vtermrs--report-focus)))))

(when (boundp 'after-focus-change-function)
  (add-function :after after-focus-change-function #'vtermrs--on-focus-change))
(add-hook 'window-selection-change-functions #'vtermrs--on-focus-change)
(add-hook 'window-buffer-change-functions #'vtermrs--on-focus-change)
(add-hook 'after-delete-frame-functions #'vtermrs--on-focus-change)

(defun vtermrs--handle-user-var-changed (name value)
  "Handle user variable change: NAME = VALUE."
  (run-hook-with-args 'vtermrs-user-var-hook name value))

(defun vtermrs--handle-attention-request (urgent)
  "Handle attention request. URGENT is t for urgent requests."
  (when urgent
    (ding)))

(defun vtermrs--handle-icon-name-changed (name)
  "Handle icon name change to NAME."
  (when (stringp name)
    (let ((clean (replace-regexp-in-string
                  "%" "%%"
                  (replace-regexp-in-string "[\x00-\x1f\x7f]+" "" name))))
      (setq-local frame-title-format clean))))

(defun vtermrs--handle-window-title-changed (title)
  "Handle window title change to TITLE (OSC 2).
Strips control characters and avoids ugly empty-title buffer names."
  (when (stringp title)
    (let ((clean (replace-regexp-in-string "[\x00-\x1f\x7f]+" "" title)))
      (setq vtermrs--title clean)
      (vtermrs--update-buffer-name))))

(defvar-local vtermrs--custom-palette nil
  "Buffer-local 256-entry OSC 4 color palette overrides (lazily allocated per buffer).")

(defvar-local vtermrs--foreground-color nil
  "Terminal foreground color.")

(defvar-local vtermrs--background-color nil
  "Terminal background color.")

(defvar-local vtermrs--cursor-color nil
  "Terminal cursor color.")

(defvar-local vtermrs--mouse-fg-color nil
  "Terminal mouse pointer foreground color (OSC 13).")

(defvar-local vtermrs--mouse-bg-color nil
  "Terminal mouse pointer background color (OSC 14).")

(defvar-local vtermrs--selection-bg-color nil
  "Terminal highlight/selection background color (OSC 17).")

(defvar-local vtermrs--selection-fg-color nil
  "Terminal highlight/selection foreground color (OSC 19).")

(defvar-local vtermrs--special-colors nil
  "Alist mapping OSC 5 special color symbols to `#RRGGBB' strings.")

(defvar-local vtermrs--saved-cursor-color nil
  "Original frame cursor color saved before OSC 12 overrides it.")

(defvar-local vtermrs--fg-remap-cookie nil
  "Face-remap cookie for OSC 10 foreground color.")

(defvar-local vtermrs--bg-remap-cookie nil
  "Face-remap cookie for OSC 11 background color.")

(defun vtermrs--handle-color-changed (target index color)
  "Handle color change for TARGET (palette INDEX if applicable) to COLOR.
Normalizes empty-string reset payloads (from OSC 104/110/111/112) to nil,
allocates `vtermrs--custom-palette' buffer-locally, and cleanly replaces or
removes `face-remap' cookies so OSC 110/111 resets restore the default theme."
  (let* ((color (and (stringp color) (not (string-empty-p color)) color))
         (new-default (not (equal color (pcase target
                                          ('foreground vtermrs--foreground-color)
                                          ('background vtermrs--background-color)
                                          (_ color))))))
    (pcase target
      ('palette
       (when (and (integerp index) (>= index 0) (< index 256))
         (unless (vectorp vtermrs--custom-palette)
           (setq vtermrs--custom-palette (make-vector 256 nil)))
         (aset vtermrs--custom-palette index color)
         (when (and vtermrs--term (fboundp 'vtermrs--reset-render-cache))
           (vtermrs--reset-render-cache vtermrs--term)
           (vtermrs--schedule-render))))
      ('foreground
       (setq vtermrs--foreground-color color)
       (when vtermrs--fg-remap-cookie
         (face-remap-remove-relative vtermrs--fg-remap-cookie)
         (setq vtermrs--fg-remap-cookie nil))
       (when color
         (setq vtermrs--fg-remap-cookie
               (face-remap-add-relative 'default :foreground color))))
      ('background
       (setq vtermrs--background-color color)
       (when vtermrs--bg-remap-cookie
         (face-remap-remove-relative vtermrs--bg-remap-cookie)
         (setq vtermrs--bg-remap-cookie nil))
       (when color
         (setq vtermrs--bg-remap-cookie
               (face-remap-add-relative 'default :background color))))
      ('cursor
       (setq vtermrs--cursor-color color)
       (if color
           (progn
             (unless vtermrs--saved-cursor-color
               (setq vtermrs--saved-cursor-color
                     (frame-parameter nil 'cursor-color)))
             (set-cursor-color color))
         (when (stringp vtermrs--saved-cursor-color)
           (set-cursor-color vtermrs--saved-cursor-color)
           (setq vtermrs--saved-cursor-color nil))))
      ('mouse-fg (setq vtermrs--mouse-fg-color color))
      ('mouse-bg (setq vtermrs--mouse-bg-color color))
      ('selection-bg (setq vtermrs--selection-bg-color color))
      ('selection-fg (setq vtermrs--selection-fg-color color))
      ((or 'bold 'underline 'blink 'reverse-video 'italic)
       (setq vtermrs--special-colors
             (if color
                 (cons (cons target color) (assq-delete-all target vtermrs--special-colors))
               (assq-delete-all target vtermrs--special-colors)))))
    ;; Faint and hidden text on the screen has a color made of these two.
    (when new-default
      (if vtermrs--term
          (vtermrs--draw-colors-again)
        (vtermrs--draw-colors-soon)))))

(defun vtermrs--default-bg-color ()
  "Return the active terminal default background color as `#RRGGBB'."
  (or (vtermrs--color-to-hex vtermrs--background-color)
      (vtermrs--color-to-hex (face-background 'default nil t))
      "#1D1F21"))

(defun vtermrs--default-fg-color ()
  "Return the active terminal default foreground color as `#RRGGBB'."
  (or (vtermrs--color-to-hex vtermrs--foreground-color)
      (vtermrs--color-to-hex (face-foreground 'default nil t))
      "#C5C8C6"))

(defun vtermrs--default-dim-color ()
  "Return the color of faint text without a color of its own.
It follows a default foreground color that a program has set."
  (or (vtermrs--dim-hex-color (vtermrs--color-to-hex vtermrs--foreground-color))
      "#808080"))

(defun vtermrs--color-to-hex (color)
  "Convert Emacs COLOR name or hex string to `#RRGGBB', or nil if invalid.
Preserves exact `#RRGGBB' strings directly so TTY/batch Emacs does not
quantize truecolor hex values via `color-values'."
  (when (and (stringp color)
             (not (member color '("unspecified" "unspecified-fg" "unspecified-bg"))))
    (if (string-match-p "^#[0-9a-fA-F]\\{6\\}$" color)
        (upcase color)
      (let ((rgb (color-values color)))
        (when (and rgb (= (length rgb) 3))
          (format "#%02X%02X%02X"
                  (/ (nth 0 rgb) 256)
                  (/ (nth 1 rgb) 256)
                  (/ (nth 2 rgb) 256)))))))

(defun vtermrs--sync-theme-palette ()
  "Sync the active Emacs theme's ANSI 16-color palette to Elisp and Rust renderers.
Reads colors from `vterm-color-*' / `ansi-color-*' faces when available."
  ;; Its faces have the colors that themes set.
  (require 'ansi-color)
  (let* ((normal-faces
          '((vterm-color-black ansi-color-black "#2B2B2B")
            (vterm-color-red ansi-color-red "#CC6666")
            (vterm-color-green ansi-color-green "#B5BD68")
            (vterm-color-yellow ansi-color-yellow "#F0C674")
            (vterm-color-blue ansi-color-blue "#81A2BE")
            (vterm-color-magenta ansi-color-magenta "#B294BB")
            (vterm-color-cyan ansi-color-cyan "#8ABEB7")
            (vterm-color-white ansi-color-white "#C5C8C6")))
         (bright-faces
          '((vterm-color-bright-black ansi-color-bright-black "#666666")
            (vterm-color-bright-red ansi-color-bright-red "#D54E53")
            (vterm-color-bright-green ansi-color-bright-green "#B9CA4A")
            (vterm-color-bright-yellow ansi-color-bright-yellow "#E7C547")
            (vterm-color-bright-blue ansi-color-bright-blue "#7AA6DA")
            (vterm-color-bright-magenta ansi-color-bright-magenta "#C397D8")
            (vterm-color-bright-cyan ansi-color-bright-cyan "#70C0B1")
            (vterm-color-bright-white ansi-color-bright-white "#EAEAEA")))
         (resolve
          (lambda (spec)
            (let ((f1 (nth 0 spec))
                  (f2 (nth 1 spec))
                  (fallback (nth 2 spec)))
              (or (and (facep f1) (vtermrs--color-to-hex (face-foreground f1 nil t)))
                  (and (facep f2) (vtermrs--color-to-hex (face-foreground f2 nil t)))
                  fallback))))
         (palette (append (mapcar resolve normal-faces)
                          (mapcar resolve bright-faces))))
    (setq vtermrs--theme-palette (vconcat palette))
    (when (fboundp 'vtermrs--set-ansi-palette)
      (vtermrs--set-ansi-palette palette))))

(defvar-local vtermrs--theme-scheme nil
  "Whether the theme was `dark' or `light' when this terminal last looked.")

(defun vtermrs--color-scheme (color)
  "Return whether a background of COLOR, a string, is `dark' or `light'."
  (let* ((hex (or (vtermrs--color-to-hex color) "#1D1F21"))
         (part (lambda (start) (string-to-number (substring hex start (+ start 2)) 16))))
    (if (< (+ (* 299 (funcall part 1)) (* 587 (funcall part 3)) (* 114 (funcall part 5)))
           128000)
        'dark
      'light)))

(defun vtermrs--report-color-scheme ()
  "Tell the program whether its background is dark."
  (when (vtermrs--process-live-p)
    (vtermrs--send-to-process
     vtermrs--process
     (if (eq (vtermrs--color-scheme (or (vtermrs--color-to-hex vtermrs--background-color)
                                        (face-background 'default nil t)))
             'dark)
         "\e[?997;1n"
       "\e[?997;2n"))))

(defun vtermrs--note-theme-scheme ()
  "Look whether the theme is dark, and tell a program that wants to know changes."
  (let ((old vtermrs--theme-scheme))
    ;; Also if nobody listens now, as the next program can.
    (setq vtermrs--theme-scheme (vtermrs--color-scheme (face-background 'default nil t)))
    (when (and old (not (eq old vtermrs--theme-scheme))
               ;; A background of its own stays.
               (not (vtermrs--color-to-hex vtermrs--background-color))
               ;; An older module does not know who wants it.
               (fboundp 'vtermrs--color-scheme-reports)
               (vtermrs--color-scheme-reports vtermrs--term))
      (vtermrs--report-color-scheme))))

(defvar-local vtermrs--colors-timer nil
  "Timer that draws the text again after a program changed default colors.")

(defvar-local vtermrs--colors-since nil
  "When the first change came that `vtermrs--colors-timer' waits for.")

(defun vtermrs--draw-colors-soon ()
  "Draw the text of this terminal again once its colors stay for a moment.
The server sends all of it for that, and a program can change them quickly.
If it does not stop, that happens about once in a second."
  (unless vtermrs--colors-timer
    (setq vtermrs--colors-since (float-time)))
  (unless (and vtermrs--colors-timer
               (> (- (float-time) vtermrs--colors-since) 1))
    (when vtermrs--colors-timer
      (cancel-timer vtermrs--colors-timer))
    (setq vtermrs--colors-timer
          (run-with-timer
           0.1 nil
           (lambda (buf)
             (when (buffer-live-p buf)
               (with-current-buffer buf
                 (setq vtermrs--colors-timer nil)
                 (vtermrs--draw-colors-again))))
           (current-buffer)))))

(defun vtermrs--draw-colors-again ()
  "Draw the text of this terminal again, as the colors it was drawn with changed."
  (cond
   ((and vtermrs--term (fboundp 'vtermrs--reset-render-cache))
    (vtermrs--reset-render-cache vtermrs--term)
    (vtermrs--schedule-render))
   (vtermrs--server-mode
    (when (hash-table-p vtermrs--server-row-cache)
      (clrhash vtermrs--server-row-cache))
    (when vtermrs--server-history
      ;; The next frame asks for the lines in their new colors.
      (unless (eql (car vtermrs--server-history) -1)
        (setq vtermrs--server-history-recolored (car vtermrs--server-history)))
      (setcar vtermrs--server-history -1))
    (vtermrs--server-request-resync))))

(defun vtermrs--on-theme-change (&rest _args)
  "Re-sync ANSI theme palette and invalidate render caches on Emacs theme switch."
  (vtermrs--sync-theme-palette)
  (dolist (buf (buffer-list))
    (when (buffer-live-p buf)
      (with-current-buffer buf
        (when (derived-mode-p 'vtermrs-mode)
          (vtermrs--draw-colors-again)
          ;; The server tells the program itself.
          (when vtermrs--term
            (vtermrs--note-theme-scheme)))))))

(when (boundp 'enable-theme-functions)
  (add-hook 'enable-theme-functions #'vtermrs--on-theme-change))

(defvar vtermrs--theme-timer nil
  "The timer for terminals to follow a theme that was disabled, or nil.")

(defun vtermrs--on-theme-disabled (&rest _args)
  "Let the terminals follow soon, as mostly another theme comes at once."
  (unless vtermrs--theme-timer
    (setq vtermrs--theme-timer
          (run-with-timer 0 nil (lambda ()
                                  (setq vtermrs--theme-timer nil)
                                  (vtermrs--on-theme-change))))))

(when (boundp 'disable-theme-functions)
  (add-hook 'disable-theme-functions #'vtermrs--on-theme-disabled))

(defun vtermrs--handle-kitty-keyboard-query (&optional flags)
  "Reply to CSI ? u (Kitty keyboard protocol query) with FLAGS snapshot."
  (when vtermrs--term
    (let ((effective-flags
           (cond
            ((integerp flags) flags)
            ((fboundp 'vtermrs--get-kitty-keyboard-flags)
             (or (ignore-errors (vtermrs--get-kitty-keyboard-flags vtermrs--term)) 0))
            (t 0))))
      (let ((vtermrs-scroll-to-bottom-on-input nil))
        (vtermrs-send-string (format "\e[?%du" effective-flags))))))

(defun vtermrs--handle-color-query (target index)
  "Handle color query for TARGET (palette INDEX if applicable)."
  (let ((response (vtermrs--color-response target index)))
    (when (and response (vtermrs--process-live-p))
      (vtermrs--send-to-process vtermrs--process response))))

(defun vtermrs--handle-kitty-color-query (fields)
  "Answer a query of colors by OSC 21.
Each of FIELDS is (TEXT TARGET INDEX): the answer is TEXT and the color of TARGET,
which is nil if there is none."
  (when (vtermrs--process-live-p)
    (vtermrs--send-to-process
     vtermrs--process
     (concat "\e]21"
             (mapconcat (pcase-lambda (`(,text ,target ,index))
                          (let ((color (and target (vtermrs--color-response target index))))
                            (concat ";" text (and color (string-match "rgb:[^\e]+" color)
                                                  (match-string 0 color)))))
                        fields "")
             "\e\\"))))

(defun vtermrs--color-response (target index)
  "Return the answer to a query of TARGET (palette INDEX if applicable), or nil.
It falls back to Emacs's active default theme colors so applications like Vim
detect dark/light mode."
  (when vtermrs--term
    (let ((color (pcase target
                   ('palette
                    (when (and (integerp index) (>= index 0) (< index 256))
                      (vtermrs--get-color index)))
                   ('foreground (or (vtermrs--color-to-hex vtermrs--foreground-color)
                                    (vtermrs--color-to-hex (face-foreground 'default nil t))
                                    "#C5C8C6"))
                   ('background (or (vtermrs--color-to-hex vtermrs--background-color)
                                    (vtermrs--color-to-hex (face-background 'default nil t))
                                    "#1D1F21"))
                   ('cursor (or (vtermrs--color-to-hex vtermrs--cursor-color)
                                (vtermrs--color-to-hex (face-background 'cursor nil t))
                                "#C5C8C6"))
                   ('mouse-fg (or (vtermrs--color-to-hex vtermrs--mouse-fg-color)
                                  (vtermrs--color-to-hex vtermrs--foreground-color)
                                  (vtermrs--color-to-hex (face-foreground 'default nil t))
                                  "#C5C8C6"))
                   ('mouse-bg (or (vtermrs--color-to-hex vtermrs--mouse-bg-color)
                                  (vtermrs--color-to-hex vtermrs--background-color)
                                  (vtermrs--color-to-hex (face-background 'default nil t))
                                  "#1D1F21"))
                   ('selection-bg (or (vtermrs--color-to-hex vtermrs--selection-bg-color)
                                      (vtermrs--color-to-hex (face-background 'region nil t))
                                      (vtermrs--color-to-hex (face-foreground 'default nil t))
                                      "#C5C8C6"))
                   ('selection-fg (or (vtermrs--color-to-hex vtermrs--selection-fg-color)
                                      (vtermrs--color-to-hex (face-foreground 'region nil t))
                                      (vtermrs--color-to-hex (face-background 'default nil t))
                                      "#1D1F21"))
                   ((or 'bold 'underline 'blink 'reverse-video 'italic)
                    (or (vtermrs--color-to-hex (cdr (assq target vtermrs--special-colors)))
                        (vtermrs--color-to-hex vtermrs--foreground-color)
                        (vtermrs--color-to-hex (face-foreground 'default nil t))
                        "#C5C8C6")))))
      (when color
        (vtermrs--encode-color-response target index color)))))

(defun vtermrs--encode-color-response (target index color)
  "Encode color response for TARGET (INDEX if palette) with COLOR.
Uses standard 16-bit XTerm `rgb:RRRR/GGGG/BBBB' format, with deterministic
`#RRGGBB' fallback when `color-values' returns nil in headless/batch Emacs."
  (when color
    (let* ((rgb (or (when (and (stringp color)
                               (string-match "^#\\([0-9a-fA-F]\\{2\\}\\)\\([0-9a-fA-F]\\{2\\}\\)\\([0-9a-fA-F]\\{2\\}\\)$" color))
                      (list (* (string-to-number (match-string 1 color) 16) 257)
                            (* (string-to-number (match-string 2 color) 16) 257)
                            (* (string-to-number (match-string 3 color) 16) 257)))
                    (color-values color))))
      (when (and rgb (= (length rgb) 3))
        (let ((color-str (format "rgb:%04x/%04x/%04x"
                                 (nth 0 rgb) (nth 1 rgb) (nth 2 rgb))))
          (pcase target
            ('palette (format "\e]4;%d;%s\e\\" index color-str))
            ('foreground (format "\e]10;%s\e\\" color-str))
            ('background (format "\e]11;%s\e\\" color-str))
            ('cursor (format "\e]12;%s\e\\" color-str))
            ('mouse-fg (format "\e]13;%s\e\\" color-str))
            ('mouse-bg (format "\e]14;%s\e\\" color-str))
            ('selection-bg (format "\e]17;%s\e\\" color-str))
            ('selection-fg (format "\e]19;%s\e\\" color-str))
            ('bold (format "\e]5;0;%s\e\\" color-str))
            ('underline (format "\e]5;1;%s\e\\" color-str))
            ('blink (format "\e]5;2;%s\e\\" color-str))
            ('reverse-video (format "\e]5;3;%s\e\\" color-str))
            ('italic (format "\e]5;4;%s\e\\" color-str))))))))

(defun vtermrs--handle-cursor-shape-changed (shape)
  "Handle cursor shape change to SHAPE.
Does not make a DECTCEM-hidden cursor visible outside `vtermrs-copy-mode'."
  (setq vtermrs--cursor-shape
        (pcase shape
          ('block 'box)
          ('underline 'hbar)
          ('bar 'bar)
          (_ 'box)))
  (when (or vtermrs--cursor-visible vtermrs-copy-mode)
    (setq-local cursor-type vtermrs--cursor-shape)))

(defvar vtermrs-shell-integration-hook nil
  "Hook called on shell integration events.
Functions receive MARK and optional EXIT-CODE as arguments.
MARK is one of: prompt-start, prompt-end, command-start, command-finished.")

(defvar-local vtermrs--prompt-start-marker nil
  "Marker for the start of the current prompt.")

(defvar-local vtermrs--last-command-exit-code nil
  "Exit code of the last command.")

(defun vtermrs--note-shell-mark (mark exit-code)
  "Tell the user and the hooks about MARK of the shell and EXIT-CODE."
  (when (eq mark 'command-finished)
    (setq vtermrs--last-command-exit-code (and (integerp exit-code) exit-code))
    (when (and (integerp exit-code) (not (zerop exit-code)))
      (message "vtermrs: Command exited with code %d" exit-code)))
  (run-hook-with-args 'vtermrs-shell-integration-hook mark exit-code))

(defun vtermrs--handle-shell-integration (mark &optional exit-code)
  "Handle shell integration MARK with optional EXIT-CODE."
  (pcase mark
    ('prompt-start
     (unless vtermrs--osc133-seen (setq vtermrs--osc133-seen 'prompt))
     (when (markerp vtermrs--command-start-marker)
       (set-marker vtermrs--command-start-marker nil))
     (setq vtermrs--command-start-marker nil)
     (when (markerp vtermrs--prompt-start-marker)
       (set-marker vtermrs--prompt-start-marker nil))
     (setq vtermrs--prompt-start-marker (point-marker)))
    ('prompt-end
     (unless vtermrs--osc133-seen (setq vtermrs--osc133-seen 'prompt)))
    ('command-start
     (setq vtermrs--osc133-seen t)
     (when (markerp vtermrs--command-start-marker)
       (set-marker vtermrs--command-start-marker nil))
     (setq vtermrs--command-start-marker (point-marker)))
    ('command-finished
     (setq vtermrs--osc133-seen t)
     (when (markerp vtermrs--command-start-marker)
       (set-marker vtermrs--command-start-marker nil))
     (setq vtermrs--command-start-marker nil)))  ; Clear marker when command finishes
  (vtermrs--note-shell-mark mark exit-code))

(defvar vtermrs-context-hook nil
  "Hook called on systemd context events.
Functions receive TYPE, ID, and METADATA plist as arguments.
TYPE is either 'start or 'end.")

(defvar-local vtermrs--context-stack nil
  "Stack of active contexts (systemd OSC 3008).")

(defun vtermrs--handle-context-start (id type user hostname cwd cmdline)
  "Handle context start with ID, TYPE, USER, HOSTNAME, CWD, CMDLINE."
  (let ((ctx (list :id id :type type :user user :hostname hostname :cwd cwd :cmdline cmdline)))
    ;; Cap stack depth to prevent unbounded growth on unclosed OSC 3008 contexts
    (when (>= (length vtermrs--context-stack) 64)
      (setq vtermrs--context-stack (seq-take vtermrs--context-stack 63)))
    (push ctx vtermrs--context-stack)
    (when cwd
      (vtermrs--handle-directory-changed cwd))
    (run-hook-with-args 'vtermrs-context-hook 'start id ctx)))

(defun vtermrs--handle-context-end (id exit-status exit-code)
  "Handle context end with ID, EXIT-STATUS, EXIT-CODE."
  (let ((ctx (pop vtermrs--context-stack)))
    (when ctx
      (plist-put ctx :exit-status exit-status)
      (plist-put ctx :exit-code exit-code)
      (run-hook-with-args 'vtermrs-context-hook 'end id ctx))))

(defvar vtermrs-user-var-hook nil
  "Hook called when a user variable is set via OSC 1337.
Each function receives NAME and VALUE as arguments.")

;;; ============================================================
;;; Image/File/Audio Support
;;; ============================================================

(defvar vtermrs-image-directory (expand-file-name "vtermrs-images" temporary-file-directory)
  "Directory to store downloaded images and files.")

(defvar vtermrs-audio-directory (expand-file-name "vtermrs-audio" temporary-file-directory)
  "Directory to store downloaded audio files.")

(defvar vtermrs-enable-inline-images t
  "When non-nil, display inline images in the terminal buffer.")

(defvar vtermrs-enable-file-transfer t
  "When non-nil, allow file transfers from terminal applications.")

(defvar vtermrs-enable-audio nil
  "When non-nil, allow audio playback from terminal applications.")

(defvar vtermrs-audio-player (or (executable-find "afplay")
                                  (executable-find "paplay")
                                  (executable-find "aplay"))
  "External audio player command.")

(defun vtermrs--ensure-directory (dir)
  "Ensure DIR exists."
  (unless (file-directory-p dir)
    (make-directory dir t)))

(defun vtermrs--parse-image-dimension (dim-str &optional axis)
  "Parse image dimension DIM-STR (string or integer).
Returns clamped pixel value (1..4096) or nil. Supports: N, Npx, N%, auto.
An integer is a pixel count; the string N is a cell count, as in OSC 1337.
When AXIS is `height', percentage values scale against `window-body-height'."
  (cond
   ((integerp dim-str)
    (when (> dim-str 0)
      (min dim-str 4096)))
   ((and (stringp dim-str) (not (string-empty-p dim-str)))
    (cond
     ((string-match "^\\([0-9]+\\)px$" dim-str)
      (let ((px (string-to-number (match-string 1 dim-str))))
        (when (> px 0) (min px 4096))))
     ((string-match "^\\([0-9]+\\)%$" dim-str)
      (let* ((pct (min 100 (max 1 (string-to-number (match-string 1 dim-str)))))
             (base (if (eq axis 'height)
                       (window-body-height nil t)
                     (window-body-width nil t))))
        (min 4096 (max 1 (/ (* base pct) 100)))))
     ((string-match "^\\([0-9]+\\)$" dim-str)
      (vtermrs--cells-to-image-pixels (string-to-number dim-str) axis))
     ((string-equal dim-str "auto") nil)
     (t nil)))
   (t nil)))

(defun vtermrs--cells-to-image-pixels (cells axis)
  "Return the pixel size of CELLS character cells along AXIS, clamped to 4096.
AXIS is `height' for rows; anything else means columns.  Returns nil unless
CELLS is a positive integer."
  (when (and (integerp cells) (> cells 0))
    (min 4096 (* (min cells 4096)
                 (if (eq axis 'height) (frame-char-height) (frame-char-width))))))

(declare-function image-size "image.c")
(declare-function image-flush "image.c")

(defun vtermrs--create-sized-image (data file-path width height stretch max-w max-h)
  "Create an image from DATA (a unibyte string) or FILE-PATH.
WIDTH and HEIGHT are explicit pixel sizes or nil.  One of them alone scales the
image with its aspect ratio.  Both give the exact size when STRETCH is non-nil;
otherwise the image is fitted inside that box.  With neither, or when a text
frame cannot measure the image, the native size is
kept, capped to MAX-W by MAX-H."
  (let ((make (lambda (&rest props)
                (apply #'create-image (or data file-path) nil (and data t)
                       :scale 1.0 props))))
    (cond
     ((and width height (not stretch) (display-graphic-p))
      (let* ((native (funcall make))
             (size (image-size native t))
             (ratio (min (/ (float width) (max 1 (car size)))
                         (/ (float height) (max 1 (cdr size))))))
        (image-flush native)
        (funcall make
                 :width (max 1 (round (* ratio (car size))))
                 :height (max 1 (round (* ratio (cdr size)))))))
     ((and width height stretch) (funcall make :width width :height height))
     ((and width (not height)) (funcall make :width width))
     ((and height (not width)) (funcall make :height height))
     (t (funcall make :max-width (or width max-w) :max-height (or height max-h))))))

(defun vtermrs--create-image-part (data file-path width height max-w max-h part)
  "Create what shows PART of the image from DATA or FILE-PATH, as (SLICE IMAGE).
PART is (X Y W H) in pixels of the image, where W or H of 0 is all that is left.
WIDTH, HEIGHT, MAX-W and MAX-H are for the part and as in
`vtermrs--create-sized-image'.  Return nil if the image has nothing there."
  (let* ((native (vtermrs--create-sized-image data file-path nil nil nil nil nil))
         (size (image-size native t))
         (x (nth 0 part))
         (y (nth 1 part))
         (left (- (car size) x))
         (above (- (cdr size) y)))
    (image-flush native)
    (when (and (> left 0) (> above 0))
      (let* ((w (float (if (> (nth 2 part) 0) (min left (nth 2 part)) left)))
             (h (float (if (> (nth 3 part) 0) (min above (nth 3 part)) above)))
             (fit (min 1.0 (/ max-w w) (/ max-h h)))
             (by-x (cond (width (/ width w)) (height (/ height h)) (t fit)))
             (by-y (cond (height (/ height h)) (width (/ width w)) (t fit)))
             (pixels (lambda (n by) (max 1 (round (* n by))))))
        (list (list 'slice (round (* x by-x)) (round (* y by-y))
                    (funcall pixels w by-x) (funcall pixels h by-y))
              (vtermrs--create-sized-image
               data file-path (funcall pixels (car size) by-x)
               (funcall pixels (cdr size) by-y) t max-w max-h))))))

(defun vtermrs--handle-inline-image (name source-type source-data width height preserve-aspect)
  "Handle inline image with NAME, SOURCE-TYPE, SOURCE-DATA, WIDTH, HEIGHT, PRESERVE-ASPECT.
SOURCE-TYPE is one of: \"inline\" (base64 data), \"temp-file\" (Rust-owned temp file),
\"file\" (user file path), \"shm\" (shared memory name), \"rejected\" (error reason)."
  (let* ((is-temp (string= source-type "temp-file"))
         (file-path (when (or is-temp (string= source-type "file")) source-data))
         (displayed nil))
    (if (not vtermrs-enable-inline-images)
        (when is-temp
          (vtermrs--delete-owned-temp-image file-path t))
      (condition-case err
          (let* ((data (pcase source-type
                         ("inline" (base64-decode-string source-data))
                         (_ nil)))
                 (parsed-width (vtermrs--parse-image-dimension width 'width))
                 (parsed-height (vtermrs--parse-image-dimension height 'height))
                 (image (cond
                         ((or data file-path)
                          (vtermrs--create-sized-image
                           data file-path parsed-width parsed-height
                           (not preserve-aspect)
                           (window-body-width nil t)
                           (/ (window-body-height nil t) 2)))
                         ((string= source-type "rejected")
                          (message "vtermrs: Image rejected: %s" source-data)
                          nil))))
            (when image
              (when is-temp
                (vtermrs--register-owned-temp-image file-path))
              (setq displayed t)
              (let ((inhibit-read-only t)
                    (inhibit-modification-hooks t))
                (vtermrs--place-image-overlay image (or name "[image]") file-path))))
        (error (message "vtermrs: Failed to display image: %s" (error-message-string err))))
      (when (and is-temp (not displayed))
        (vtermrs--delete-owned-temp-image file-path t)))))

(defun vtermrs--handle-file-transfer (name data-b64 size inline)
  "Handle file transfer with NAME, DATA-B64, SIZE, INLINE flag."
  (when vtermrs-enable-file-transfer
    (condition-case err
        (let* ((data (base64-decode-string data-b64))
               (dir vtermrs-image-directory)
               (safe-name (let ((base (file-name-nondirectory (or name "download"))))
                            (if (or (string-empty-p base) (member base '("." "..")))
                                "download"
                              base)))
               (file-path (expand-file-name safe-name dir)))
          (vtermrs--ensure-directory dir)
          (with-temp-file file-path
            (set-buffer-multibyte nil)
            (insert data))
          (vtermrs--register-owned-audio-file file-path)
          (if inline
              (vtermrs--handle-inline-image name "file" file-path nil nil nil)
            (message "vtermrs: File saved to %s" file-path)))
      (error (message "vtermrs: Failed to save file: %s" (error-message-string err))))))

(defun vtermrs--handle-audio-data (name data-b64 mime-type)
  "Handle audio data with NAME, DATA-B64, MIME-TYPE."
  (when vtermrs-enable-audio
    (condition-case err
        (let* ((data (base64-decode-string data-b64))
               (ext (pcase mime-type
                      ("audio/mpeg" ".mp3")
                      ("audio/wav" ".wav")
                      ("audio/ogg" ".ogg")
                      (_ ".audio")))
               (dir vtermrs-audio-directory)
               (safe-name (let ((base (file-name-nondirectory (or name "audio"))))
                            (if (or (string-empty-p base) (member base '("." "..")))
                                "audio"
                              base)))
               (file-path (expand-file-name
                           (concat safe-name ext) dir)))
          (vtermrs--ensure-directory dir)
          (with-temp-file file-path
            (set-buffer-multibyte nil)
            (insert data))
          (vtermrs--register-owned-audio-file file-path)
          (let* ((inhibit-read-only t)
                 (inhibit-modification-hooks t)
                 (anchor (save-excursion (end-of-line) (point)))
                 (ov (make-overlay anchor anchor nil t nil))
                 (btn-map (let ((m (make-sparse-keymap)))
                            (define-key m [mouse-1]
                              (lambda () (interactive) (vtermrs--play-audio file-path)))
                            (define-key m (kbd "RET")
                              (lambda () (interactive) (vtermrs--play-audio file-path)))
                            m))
                 (label (concat "\n"
                                (propertize (format "[Play: %s]" (or name "audio"))
                                            'face 'link
                                            'mouse-face 'highlight
                                            'keymap btn-map
                                            'help-echo (format "Play audio: %s" file-path)))))
            (overlay-put ov 'vtermrs-image t)
            (overlay-put ov 'after-string label))
          (message "vtermrs: Audio saved to %s" file-path))
      (error (message "vtermrs: Failed to save audio: %s" (error-message-string err))))))

(defun vtermrs--play-audio (file-path)
  "Play audio FILE-PATH using external player."
  (if vtermrs-audio-player
      (let ((proc (start-process "vtermrs-audio" nil vtermrs-audio-player file-path)))
        (when (processp proc)
          (set-process-query-on-exit-flag proc nil))
        proc)
    (message "vtermrs: No audio player found")))

(defun vtermrs--ensure-kitty-images ()
  "Ensure buffer-local `vtermrs--kitty-images' hash table is isolated per buffer."
  (when (or (not (hash-table-p vtermrs--kitty-images))
            (eq vtermrs--kitty-images (default-value 'vtermrs--kitty-images)))
    (setq vtermrs--kitty-images (make-hash-table :test 'equal)))
  vtermrs--kitty-images)

(defun vtermrs--handle-kitty-image (action _format source-type source-data width height id
                                           &optional columns rows placement part given-id z)
  "Handle Kitty graphics protocol image.
ACTION is the action type,
SOURCE-TYPE is \"inline\", \"temp-file\", \"file\", \"shm\", or \"rejected\",
SOURCE-DATA is base64 data, file path, shm name, or error reason,
WIDTH and HEIGHT are dimensions, ID is image id.
COLUMNS and ROWS are the requested display area in cells, 0 or nil if unset.
PLACEMENT is the number of the placement, 0 or nil if it has none.
PART is the part of the image to show, see `vtermrs--create-image-part', or nil.
GIVEN-ID is `vtermrs--kitty-id-given', and Z the z-index, 0 or nil if unset."
  (let* ((vtermrs--kitty-id-given given-id)
     (vtermrs--kitty-z (or z 0))
         (is-temp (equal source-type "temp-file"))
         (file-path (when (and (or is-temp (equal source-type "file")) (stringp source-data))
                      source-data))
         (retained nil))
    (if (not vtermrs-enable-inline-images)
        (when is-temp
          (vtermrs--delete-owned-temp-image file-path t))
      (cond
       ((equal source-type "rejected")
        (message "vtermrs: Kitty image rejected: %s" source-data))
       (t
        (let* ((data (pcase source-type
                       ("inline" (when (stringp source-data)
                                   (condition-case nil
                                       (base64-decode-string source-data)
                                     (error nil))))
                       (_ nil)))
               (max-w (if (and (integerp width) (> width 0))
                          width
                        (window-body-width nil t)))
               (max-h (if (and (integerp height) (> height 0))
                          height
                        (/ (window-body-height nil t) 2)))
               (area (cons (vtermrs--cells-to-image-pixels columns 'width)
                           (vtermrs--cells-to-image-pixels rows 'height)))
               (placement (and (integerp placement) (> placement 0) placement))
               (table (vtermrs--ensure-kitty-images)))
          (pcase action
            ((or "Transmit" "TransmitVirtual")
             (when (or data file-path)
               (let* ((key (or id 0))
                      (old (gethash key table))
                      (old-path (when (and (consp old) (eq (car old) 'file)) (cdr old))))
                 (when (and (stringp old-path)
                            (not (equal old-path file-path)))
                   (vtermrs--delete-owned-temp-image old-path)))
               (cond
                (data (vtermrs--kitty-store-entry table (or id 0) (cons 'data data)))
                (file-path
                 (when is-temp
                   (vtermrs--register-owned-temp-image file-path)
                   (setq retained t))
                 (vtermrs--kitty-store-entry table (or id 0) (cons 'file file-path)))))
             (let ((size (alist-get id vtermrs--virtual-images)))
               (cond ((equal action "TransmitVirtual")
                      (vtermrs--set-virtual-image id (or columns 0) (or rows 0)))
                     (size
                      (vtermrs--set-virtual-image id (car size) (cdr size))))))
            ("Virtual"
             (vtermrs--set-virtual-image id (or columns 0) (or rows 0)))
            ("TransmitAndDisplay"
             (when (and (or data file-path)
                        (if is-temp
                            (vtermrs--kitty-display-image data file-path max-w max-h id t t area
                                                         placement part)
                          (vtermrs--kitty-display-image data file-path max-w max-h id t nil area
                                                       placement part)))
               (setq retained t)))
            ("Display"
             (let ((stored (gethash (or id 0) table)))
               (when stored
                 (pcase stored
                   (`(file . ,p) (vtermrs--kitty-display-image nil p max-w max-h id nil nil area
                                                               placement part))
                   (`(data . ,d) (vtermrs--kitty-display-image d nil max-w max-h id nil nil area
                                                               placement part))
                   ((pred stringp) (vtermrs--kitty-display-image nil stored max-w max-h id nil nil
                                                                 area placement part))))))
            ((and "DeletePlacements" (guard placement))
             (vtermrs--set-virtual-image id nil nil)
             (vtermrs--delete-kitty-placement id placement))
            ("DeletePlacements"
             (vtermrs--set-virtual-image (and (not (equal id 0)) id) nil nil)
             (if (or (null id) (equal id 0))
                 (vtermrs--flush-and-remove-image-overlays (point-min) (point-max))
               (vtermrs--flush-and-remove-image-overlays
                (point-min) (point-max) 'vtermrs-kitty-id id)))
            ("Delete"
             (vtermrs--set-virtual-image (and (not (equal id 0)) id) nil nil)
             (vtermrs--kitty-delete-entry table (or id 0) (or (null id) (equal id 0))))
            (_ nil)))))
      (when (and is-temp (not retained))
        (vtermrs--delete-owned-temp-image file-path t)))))

(defun vtermrs--kitty-display-image (data file-path max-w max-h id store-p
                                           &optional is-temp area placement part)
  "Display a Kitty image with DATA or FILE-PATH.
MAX-W and MAX-H are maximum dimensions, ID is image id.
If STORE-P is non-nil, store the image data in the hash table.
If IS-TEMP is non-nil, register FILE-PATH in `vtermrs--owned-temp-images' on success.
AREA is a cons of explicit display pixels (WIDTH . HEIGHT), each possibly nil.
PLACEMENT is the number of the placement, which can be only in one place, or nil.
PART is the part of the image to show, see `vtermrs--create-image-part', or nil.
Returns non-nil if the image was displayed successfully."
  (when (or data file-path)
    (condition-case err
        (let ((image (or (and part (display-graphic-p)
                              (vtermrs--create-image-part
                               data file-path (car area) (cdr area) max-w max-h part))
                         (vtermrs--create-sized-image
                          data file-path (car area) (cdr area) t max-w max-h))))
          (when image
            (when (and is-temp file-path)
              (vtermrs--register-owned-temp-image file-path))
            (when (and store-p (integerp id) (> id 0))
              (let* ((table (vtermrs--ensure-kitty-images))
                     (key (or id 0))
                     (old (gethash key table))
                     (old-path (when (and (consp old) (eq (car old) 'file)) (cdr old))))
                (when (and (stringp old-path)
                           (not (equal old-path file-path)))
                  (vtermrs--delete-owned-temp-image old-path))
                (cond
                 (data (vtermrs--kitty-store-entry table key (cons 'data data)))
                 (file-path (vtermrs--kitty-store-entry table key (cons 'file file-path))))))
            (let ((inhibit-read-only t)
                  (inhibit-modification-hooks t)
                  (kitty-key (and (integerp id) (> id 0) id)))
              ;; New data for an ID replaces its placements; showing it again
              ;; adds one.
              (when (and store-p kitty-key)
                (vtermrs--flush-and-remove-image-overlays
                 (point-min) (point-max) 'vtermrs-kitty-id kitty-key))
              (when (and placement kitty-key)
                (vtermrs--delete-kitty-placement kitty-key placement))
              (vtermrs--place-image-overlay
               image (format "[kitty:%d]" (or kitty-key 0)) file-path kitty-key
               (and kitty-key placement)))
            t))
      (error
       (message "vtermrs: Failed to display Kitty image: %s" (error-message-string err))
       nil))))

;;; ============================================================
;;; Mouse Support
;;; ============================================================

(defvar-local vtermrs--server-mouse-enabled nil
  "Non-nil when mouse tracking is active for a Server-mode vtermrs buffer.")

(defun vtermrs-mouse-enabled-p ()
  "Return non-nil if mouse tracking is enabled in the current buffer.
Only checks actual tracking modes (basic/button-event/any-event), not pure
encoding flags like sgr/utf8 alone."
  (and (not vtermrs-copy-mode)
       (or (and vtermrs--term
                (or (null vtermrs--process) (vtermrs--process-live-p))
                (let ((mode (vtermrs--get-mouse-mode vtermrs--term)))
                  (or (memq 'basic mode)
                      (memq 'button-event mode)
                      (memq 'any-event mode))))
           (and vtermrs--server-mode vtermrs--server-mouse-enabled))))

(defun vtermrs--mouse-motion-enabled-p ()
  "Return non-nil if button-event (1002) or any-event (1003) motion tracking is active."
  (or (and vtermrs--term
           (or (null vtermrs--process) (vtermrs--process-live-p))
           (let ((mode (vtermrs--get-mouse-mode vtermrs--term)))
             (or (memq 'button-event mode)
                 (memq 'any-event mode))))
      (and vtermrs--server-mode
           (or (memq 1002 vtermrs--server-mouse-modes)
               (memq 1003 vtermrs--server-mouse-modes)))))

(defun vtermrs--mouse-event-window (event)
  "Return the live window targeted by mouse EVENT, or nil."
  (let* ((pos (and (consp event) (event-start event)))
         (win (and (consp pos) (posn-window pos))))
    (and (window-live-p win) win)))

(defun vtermrs--mouse-enabled-for-event-p (event)
  "Return non-nil if mouse tracking is enabled in EVENT's target window buffer."
  (let ((win (vtermrs--mouse-event-window event)))
    (with-current-buffer (if win (window-buffer win) (current-buffer))
      (vtermrs-mouse-enabled-p))))

(defun vtermrs--mouse-button-num (button)
  "Map Emacs mouse BUTTON basic type to vtermrs button code (1..9)."
  (pcase button
    ('mouse-1 1)
    ('mouse-2 2)
    ('mouse-3 3)
    ((or 'wheel-up 'mouse-4) 4)
    ((or 'wheel-down 'mouse-5) 5)
    ((or 'wheel-left 'mouse-6) 6)
    ((or 'wheel-right 'mouse-7) 7)
    ('mouse-8 8)
    ('mouse-9 9)
    (_ 1)))

(defun vtermrs--mouse-wheel-p (button)
  "Return non-nil if BUTTON is a vertical or horizontal wheel event."
  (memq button '(wheel-up wheel-down wheel-left wheel-right
                          mouse-4 mouse-5 mouse-6 mouse-7)))

(defun vtermrs--send-mouse-raw (button-num event-type row col shift meta ctrl &optional pixel-x pixel-y)
  "Encode and transmit a single mouse event to the active terminal process.
Optional PIXEL-X and PIXEL-Y carry 0-based host pixel coordinates for DEC 1016."
  (cond
   ((and vtermrs--term vtermrs--process
         (or (not (processp vtermrs--process))
             (process-live-p vtermrs--process))
         (vtermrs-mouse-enabled-p))
    (let ((encoded (if (and (fboundp 'vtermrs--encode-mouse-event-px)
                            (integerp pixel-x) (integerp pixel-y))
                       (vtermrs--encode-mouse-event-px
                        vtermrs--term
                        button-num event-type row col
                        shift meta ctrl pixel-x pixel-y)
                     (vtermrs--encode-mouse-event
                      vtermrs--term
                      button-num event-type row col
                      shift meta ctrl))))
      (when (and encoded (> (length encoded) 0))
        (vtermrs--send-to-process vtermrs--process encoded))))
   ((and vtermrs--server-mode vtermrs--server-process
         (not vtermrs-copy-mode)
         (process-live-p vtermrs--server-process)
         vtermrs--server-mouse-enabled
         (fboundp 'vtermrs--server-send-input))
    ;; Encode mouse sequence honoring server DEC 1016/1006/1015/1005/X10 modes.
    ;; Map vtermrs--mouse-button-num (1=L, 2=M, 3=R, 4..7=wheel, 8=back,
    ;; 9=forward) to button codes (0,1,2,64..67,128,129).
    ;; event-type: 0=press, 1=release, 2=drag, 3=move (no button held, button code 3).
    (let* ((sgr-btn (if (= event-type 3)
                        3
                      (pcase button-num
                        (1 0)
                        (2 1)
                        (3 2)
                        (4 64)
                        (5 65)
                        (6 66)
                        (7 67)
                        (8 128)
                        (9 129)
                        (_ 0))))
           (cb (+ sgr-btn
                  (if (or (= event-type 2) (= event-type 3)) 32 0)
                  (if shift 4 0)
                  (if meta 8 0)
                  (if ctrl 16 0)))
           (x10-cb (if (= event-type 1)
                       (+ 3
                          (if shift 4 0)
                          (if meta 8 0)
                          (if ctrl 16 0))
                     cb))
           (col1 (1+ (max 0 col)))
           (row1 (1+ (max 0 row))))
      (cond
       (vtermrs--server-mouse-pixel
        ;; The server tells programs that a cell has 8 by 16 pixels.
        (let* ((px (if (and (integerp pixel-x) (>= pixel-x 0))
                       (1+ (/ (* 8 pixel-x) (max 1 (frame-char-width))))
                     (+ (* 8 (max 0 col)) 5)))
               (py (if (and (integerp pixel-y) (>= pixel-y 0))
                       (1+ (/ (* 16 pixel-y) (max 1 (frame-char-height))))
                     (+ (* 16 (max 0 row)) 9)))
               (suffix (if (= event-type 1) "m" "M")))
          (vtermrs--server-send-input (format "\e[<%d;%d;%d%s" cb px py suffix))))
       (vtermrs--server-mouse-sgr
        (let* ((suffix (if (= event-type 1) "m" "M"))
               (seq (format "\e[<%d;%d;%d%s" cb col1 row1 suffix)))
          (vtermrs--server-send-input seq)))
       (vtermrs--server-mouse-urxvt
        (vtermrs--server-send-input (format "\e[%d;%d;%dM" (+ 32 x10-cb) col1 row1)))
       (vtermrs--server-mouse-utf8
        (vtermrs--server-send-input
         (encode-coding-string
          (concat "\e[M"
                  (char-to-string (min 2047 (+ 32 x10-cb)))
                  (char-to-string (min 2047 (+ 32 (min 2015 col1))))
                  (char-to-string (min 2047 (+ 32 (min 2015 row1)))))
          'utf-8)))
       (t
        ;; X10/normal encoding: ESC [ M Cb Cx Cy (bytes offset by 32, clamped to 255)
        (let ((cx (min 255 (+ 32 (min 223 col1))))
              (cy (min 255 (+ 32 (min 223 row1)))))
          (vtermrs--server-send-input (list 27 ?\[ ?M (min 255 (+ 32 x10-cb)) cx cy)))))))))

(defun vtermrs--any-event-mouse-enabled-p ()
  "Return non-nil if DEC 1003 (any-event / buttonless motion) tracking is active."
  (and (not vtermrs-copy-mode)
       (or (and vtermrs--term
                (memq 'any-event (vtermrs--get-mouse-mode vtermrs--term)))
           (and vtermrs--server-mode
                (memq 1003 vtermrs--server-mouse-modes)))))

(defun vtermrs--sync-any-event-tracking ()
  "Enable buffer-local `track-mouse' while DEC 1003 (any-event) mode is active."
  (unless noninteractive
    (let ((active (vtermrs--any-event-mouse-enabled-p)))
      (setq-local track-mouse (if active t nil))
      (unless active
        (setq vtermrs--last-mouse-move-pos nil)))))

(defun vtermrs--posn-screen-offset (pos)
  "Return how many rows the window of POS starts below the live screen's top.
Negative while the window starts in the scrollback, nil if unknown."
  (let ((win (posn-window pos)))
    (when (window-live-p win)
      (with-current-buffer (window-buffer win)
        (when (and (derived-mode-p 'vtermrs-mode) (consp vtermrs--last-size))
          (let* ((start (window-start win))
                 (top (save-excursion
                        (goto-char (point-max))
                        (forward-line (- 1 (car vtermrs--last-size)))
                        (point))))
            (if (>= start top)
                (count-lines top start)
              (- (count-lines start top)))))))))

;; The language environments of East Asia make boxes and arrows two columns wide.
(defun vtermrs--cells-between (start end)
  "Return how many terminal cells the text from START to END takes."
  (let ((char-width-table char-width-table))
    (while (char-table-parent char-width-table)
      (setq char-width-table (char-table-parent char-width-table)))
    ;; `string-width' would count what is composed into one glyph, such as an
    ;; emoji with the color of its skin, which takes several cells.
    (apply #'+ (mapcar #'char-width (buffer-substring-no-properties start end)))))

(defun vtermrs--posn-text-cell (pos)
  "Return the cell (COL . ROW) in the window of the text at mouse position POS.
Unlike `posn-col-row' this does not need glyphs of exactly one or two columns.
Return nil if there is no text of a terminal on a graphical frame at POS."
  (let ((win (posn-window pos)) (point (posn-point pos)))
    (when (and (window-live-p win) (display-graphic-p (window-frame win))
               (integerp point) (not (posn-string pos)) (not (posn-image pos)))
      (with-current-buffer (window-buffer win)
        (when (derived-mode-p 'vtermrs-mode)
          (save-excursion
            (goto-char point)
            (let* ((bol (line-beginning-position))
                   (col (vtermrs--cells-between bol point))
                   (font-width (max 1 (window-font-width win))))
              (cons (cond
                     ;; In what `vtermrs--align-wide-text' added to the last one.
                     ((and (> point bol)
                           (let* ((width (get-text-property (1- point) 'display))
                                  (start (and (not (eq width (get-text-property point 'display)))
                                              (eq (car-safe width) 'min-width)
                                              (previous-single-property-change point 'display nil bol)))
                                  (x (car (posn-x-y pos)))
                                  (start-x (and start (car (posn-x-y (posn-at-point start win))))))
                             (and x start-x (< x (+ start-x (caar (nth 1 width)))))))
                      (1- col))
                     ((eolp)
                      ;; Beside the text.
                      (let ((x (car (posn-x-y pos)))
                            (end (car (posn-x-y (posn-at-point point win)))))
                        (cond ((not x) col)
                              (end (+ col (max 0 (/ (- x end) font-width))))
                              ;; The end of the line is left of the window.
                              (t (max col (- (+ (/ x font-width) (window-hscroll win))
                                             (with-selected-window win
                                               (ceiling (line-number-display-width 'columns)))))))))
                     (t
                      (let ((x (car (posn-object-x-y pos)))
                            (width (car (posn-object-width-height pos))))
                        (if (and x width (> (vtermrs--cells-between point (1+ point)) 1)
                                 (>= (* 2 x) width))
                            (1+ col)
                          col))))
                    (count-lines (min bol (window-start win)) bol)))))))))

(defun vtermrs--posn-terminal-cell (pos &optional old)
  "Return the terminal cell (COL . ROW) at mouse position POS.
Return nil if POS is in the scrollback.  Non-nil OLD means that the text may
have moved since the event, so that only the pixels of POS still count."
  (let ((cell (or (and (not old) (vtermrs--posn-text-cell pos)) (posn-col-row pos)))
        (offset (vtermrs--posn-screen-offset pos)))
    (if (not (and offset (consp cell) (integerp (car cell)) (integerp (cdr cell))))
        cell
      (let ((row (+ (cdr cell) offset))
            (size (buffer-local-value 'vtermrs--last-size
                                      (window-buffer (posn-window pos)))))
        (when (>= row 0)
          (cons (min (car cell) (1- (cdr size)))
                (min row (1- (car size)))))))))

(defun vtermrs--posn-terminal-pixels (pos)
  "Return the pixel position (X . Y) of POS relative to the live screen.
Return nil on a text frame, which only has cells."
  (let ((xy (and (display-graphic-p (and (window-live-p (posn-window pos))
                                         (window-frame (posn-window pos))))
                 (posn-x-y pos)))
        (offset (vtermrs--posn-screen-offset pos)))
    (if (and offset (consp xy) (integerp (cdr xy)))
        (cons (car xy)
              (max 0 (+ (cdr xy) (* offset (window-default-line-height
                                            (posn-window pos))))))
      xy)))

(defun vtermrs-mouse-movement (event)
  "Forward buttonless `mouse-movement' EVENT when DEC 1003 (any-event) is active."
  (interactive "e")
  (when (consp event)
    (let* ((pos (event-start event))
           (win (and (consp pos) (posn-window pos)))
           (area (and (consp pos) (posn-area pos)))
           (col-row (and (consp pos) (vtermrs--posn-terminal-cell pos)))
           (col (and (consp col-row) (car col-row)))
           (row (and (consp col-row) (cdr col-row)))
           (xy (and (consp pos) (vtermrs--posn-terminal-pixels pos)))
           (px (and (consp xy) (integerp (car xy)) (car xy)))
           (py (and (consp xy) (integerp (cdr xy)) (cdr xy))))
      (when (and (window-live-p win) (null area)
                 (integerp col) (integerp row))
        (with-current-buffer (window-buffer win)
          (let ((pos-key (if (and (vtermrs--pixel-mouse-enabled-p) px py)
                             (cons px py)
                           (cons col row))))
            (when (and (derived-mode-p 'vtermrs-mode)
                       (vtermrs--any-event-mouse-enabled-p)
                       (not (equal vtermrs--last-mouse-move-pos pos-key)))
              (setq vtermrs--last-mouse-move-pos pos-key)
              (let ((mods (event-modifiers event)))
                (vtermrs--send-mouse-raw 0 3 row col
                                         (if (memq 'shift mods) t nil)
                                         (if (memq 'meta mods) t nil)
                                         (if (memq 'control mods) t nil)
                                         px py)))))))))

(defun vtermrs--mouse-event-to-terminal (event)
  "Convert Emacs mouse EVENT to terminal escape sequence and send it."
  (interactive "e")
  (when (consp event)
    (let* ((modifiers (event-modifiers event))
         (is-drag (memq 'drag modifiers))
         (start-pos (event-start event))
         (end-pos (and is-drag (consp (event-end event)) (event-end event)))
         (start-win (and (consp start-pos) (posn-window start-pos)))
         ;; For drag events, always route Release to the originating window/buffer
         ;; and only use end-pos coordinates when still inside the same text area.
         (use-end (and end-pos
                       (eq (posn-window end-pos) start-win)
                       (null (posn-area end-pos))))
         (pos (if use-end end-pos start-pos))
         (window (if is-drag start-win (posn-window pos)))
         (area (posn-area pos))
         (col-row (vtermrs--posn-terminal-cell pos (and is-drag (not use-end))))
         (col (and (consp col-row) (car col-row)))
         (row (and (consp col-row) (cdr col-row)))
         (xy (vtermrs--posn-terminal-pixels pos))
         (px (and (consp xy) (integerp (car xy)) (car xy)))
         (py (and (consp xy) (integerp (cdr xy)) (cdr xy))))
    (when (and (null area) (integerp col) (integerp row))
      (with-current-buffer (if (window-live-p window)
                               (window-buffer window)
                             (current-buffer))
        (let* ((button (event-basic-type event))
               (button-num (vtermrs--mouse-button-num button))
               (shift (if (memq 'shift modifiers) t nil))
               (meta (if (memq 'meta modifiers) t nil))
               (ctrl (if (memq 'control modifiers) t nil)))
          (cond
           ((vtermrs--mouse-wheel-p button)
            (vtermrs--send-mouse-raw button-num 0 row col shift meta ctrl px py))
           (is-drag
            ;; Emacs fires drag-mouse-* on button release at event-end:
            ;; send Drag (if 1002/1003 active) followed by Release so TUI
            ;; buttons never stay stuck pressed.
            (when (vtermrs--mouse-motion-enabled-p)
              (vtermrs--send-mouse-raw button-num 2 row col shift meta ctrl px py))
            (vtermrs--send-mouse-raw button-num 1 row col shift meta ctrl px py))
           ((memq 'down modifiers)
            (vtermrs--send-mouse-raw button-num 0 row col shift meta ctrl px py))
           (t
            (vtermrs--send-mouse-raw button-num 1 row col shift meta ctrl px py)))))))))

(defvar vtermrs--pixel-scroll-rest 0
  "Pixels of `vtermrs-pixel-scroll' that did not make a line yet.")

(declare-function pixel-scroll-precision "pixel-scroll" (event))

(defun vtermrs-pixel-scroll (event)
  "Scroll by the pixels of the wheel EVENT, or send it to a program that uses the mouse.
This is for `pixel-scroll-precision-mode'."
  (interactive "e")
  (if (not (or (vtermrs--mouse-enabled-for-event-p event)
               (vtermrs--alternate-scroll event 0)))
      (pixel-scroll-precision event)
    (let* ((delta (cdr-safe (nth 4 event)))
           (window (vtermrs--mouse-event-window event))
           (height (frame-char-height (and (window-live-p window) (window-frame window)))))
      (if (not (numberp delta))
          (or (and (not (vtermrs--mouse-enabled-for-event-p event))
                   (vtermrs--alternate-scroll event 3))
              (vtermrs--mouse-event-to-terminal event))
        ;; The rest of a movement in the other direction does not count.
        (when (< (* delta vtermrs--pixel-scroll-rest) 0)
          (setq vtermrs--pixel-scroll-rest 0))
        (let* ((pixels (+ vtermrs--pixel-scroll-rest delta))
               (lines (truncate pixels height)))
          (setq vtermrs--pixel-scroll-rest (- pixels (* lines height)))
          (dotimes (_ (min 20 (abs lines)))
            (if (vtermrs--mouse-enabled-for-event-p event)
                (vtermrs--mouse-event-to-terminal event)
              (vtermrs--alternate-scroll event 1))))))))

(defun vtermrs--pixel-mouse-enabled-p ()
  "Return non-nil if DEC 1016 (SGR-Pixels) mouse reporting is active."
  (or (and vtermrs--term
           (memq 'pixel (vtermrs--get-mouse-mode vtermrs--term)))
      (and vtermrs--server-mode
           vtermrs--server-mouse-pixel)))

(defconst vtermrs--any-event-map
  (let ((map (make-sparse-keymap)))
    (define-key map [t] #'ignore)
    ;; What the terminal sends for the mouse starts with it.
    (define-key map [?\e] (make-sparse-keymap))
    map)
  "A keymap in which every event but ESC is a whole key sequence.")

(defun vtermrs--read-mouse-event ()
  "Read an event while a mouse button is down.
In a text terminal `read-event' returns the bytes that `xterm-mouse-mode' makes
mouse events of, so that this has to read a key sequence."
  (if (or (display-graphic-p) (not (bound-and-true-p xterm-mouse-mode)))
      (read-event)
    (let* ((overriding-terminal-local-map vtermrs--any-event-map)
           (events (append (read-key-sequence-vector nil nil t) nil)))
      ;; A mouse event can come after the area where it was.
      (or (cl-find-if #'consp events)
          (progn
            (setq unread-command-events (append (cdr events) unread-command-events))
            (car events))))))

(defun vtermrs--track-mouse-drag (win button-num start-row start-col shift meta ctrl &optional start-px start-py)
  "Stream live Drag (1002/1003) events via `track-mouse' until button release."
  (let* ((orig-buf (current-buffer))
         (win-owned (and (window-live-p win) (eq (window-buffer win) orig-buf)))
         (last-row start-row)
         (last-col start-col)
         (last-px start-px)
         (last-py start-py)
         (here (lambda ()
                 (and (buffer-live-p orig-buf)
                      (not (buffer-local-value 'vtermrs-copy-mode orig-buf))
                      (or (not win-owned)
                          (and (window-live-p win) (eq (window-buffer win) orig-buf))))))
         (done nil))
    (unwind-protect
        (track-mouse
          (while (and (not done) (funcall here))
            (let ((ev (vtermrs--read-mouse-event)))
              (if (not (funcall here))
                  (push ev unread-command-events)
                (with-current-buffer orig-buf
                  (cond
                   ((eq (car-safe ev) 'mouse-movement)
                    (let* ((pos (event-start ev))
                           (ev-win (posn-window pos))
                           (area (posn-area pos))
                           (col-row (vtermrs--posn-terminal-cell pos))
                           (col (and (consp col-row) (car col-row)))
                           (row (and (consp col-row) (cdr col-row)))
                           (xy (vtermrs--posn-terminal-pixels pos))
                           (px (and (consp xy) (integerp (car xy)) (car xy)))
                           (py (and (consp xy) (integerp (cdr xy)) (cdr xy))))
                      (when (and (eq ev-win win) (null area)
                                 (integerp col) (integerp row))
                        (let* ((pixel-mode (vtermrs--pixel-mouse-enabled-p))
                               (moved (if (and pixel-mode px py)
                                          (or (not (eql px last-px)) (not (eql py last-py)))
                                        (or (/= row last-row) (/= col last-col)))))
                          (when moved
                            (setq last-row row last-col col last-px px last-py py)
                            (vtermrs--send-mouse-raw button-num 2 row col shift meta ctrl px py))))))
                   ((or (mouse-event-p ev)
                        ;; It does not know the wheel and the other buttons.
                        (memq (event-basic-type ev) '(mouse-8 mouse-9))
                        (vtermrs--mouse-wheel-p (event-basic-type ev)))
                    (let* ((ev-btn (event-basic-type ev))
                           (ev-btn-num (vtermrs--mouse-button-num ev-btn))
                           (mods (event-modifiers ev))
                           (pos (if (and (memq 'drag mods) (consp (event-end ev)))
                                    (event-end ev)
                                  (event-start ev)))
                           (in-win (and (consp pos)
                                        (eq (posn-window pos) win)
                                        (null (posn-area pos))))
                           (col-row (and in-win (vtermrs--posn-terminal-cell pos)))
                           (col (if (and (consp col-row) (integerp (car col-row)))
                                    (car col-row) last-col))
                           (row (if (and (consp col-row) (integerp (cdr col-row)))
                                    (cdr col-row) last-row))
                           (xy (and in-win (vtermrs--posn-terminal-pixels pos)))
                           (px (if (and (consp xy) (integerp (car xy))) (car xy) last-px))
                           (py (if (and (consp xy) (integerp (cdr xy))) (cdr xy) last-py))
                           (pixel-mode (vtermrs--pixel-mouse-enabled-p))
                           (moved (if (and pixel-mode px py)
                                      (or (not (eql px last-px)) (not (eql py last-py)))
                                    (or (/= row last-row) (/= col last-col)))))
                      (cond
                       ;; Wheel scroll during drag: forward wheel without aborting drag
                       ((vtermrs--mouse-wheel-p ev-btn)
                        (vtermrs--send-mouse-raw ev-btn-num 0 row col shift meta ctrl px py))
                       ;; Matching button release/click/drag ends the drag
                       ((and (eq ev-btn-num button-num) (not (memq 'down mods)))
                        (when moved
                          (vtermrs--send-mouse-raw button-num 2 row col shift meta ctrl px py))
                        (vtermrs--send-mouse-raw button-num 1 row col shift meta ctrl px py)
                        (setq done t))
                       ;; Other button down/up during drag: ignore without killing active drag
                       (t nil))))
                   (t
                    ;; Non-mouse event (e.g. keyboard): release cleanly and replay event
                    (vtermrs--send-mouse-raw button-num 1 last-row last-col shift meta ctrl last-px last-py)
                    (push ev unread-command-events)
                    (setq done t))))))))
      (when (and (not done) (buffer-live-p orig-buf))
        (with-current-buffer orig-buf
          ;; Copy mode can have started, but the program waits for the release.
          (let ((vtermrs-copy-mode nil))
            (vtermrs--send-mouse-raw button-num 1 last-row last-col shift meta ctrl last-px last-py)))))))

(defun vtermrs-mouse-down (event)
  "Handle mouse down/click EVENT.
Forwards to terminal (with live drag tracking under 1002/1003) when mouse
tracking is active in the target window; otherwise falls back to standard
Emacs mouse window-focus, drag selection, or context menu."
  (interactive "e")
  (let ((win (vtermrs--mouse-event-window event)))
    (if (vtermrs--mouse-enabled-for-event-p event)
        (progn
          (when (and win (not (eq win (selected-window))))
            (select-window win))
          (vtermrs--mouse-event-to-terminal event)
          (when (and (memq 'down (event-modifiers event))
                     (not noninteractive))
            (with-current-buffer (if win (window-buffer win) (current-buffer))
              (when (vtermrs--mouse-motion-enabled-p)
                (let* ((pos (event-start event))
                       (col-row (vtermrs--posn-terminal-cell pos))
                       (col (and (consp col-row) (car col-row)))
                       (row (and (consp col-row) (cdr col-row)))
                       (xy (vtermrs--posn-terminal-pixels pos))
                       (px (and (consp xy) (integerp (car xy)) (car xy)))
                       (py (and (consp xy) (integerp (cdr xy)) (cdr xy)))
                       (mods (event-modifiers event)))
                  (when (and (null (posn-area pos)) (integerp col) (integerp row))
                    (vtermrs--track-mouse-drag
                     (or win (selected-window))
                     (vtermrs--mouse-button-num (event-basic-type event))
                     row col
                     (if (memq 'shift mods) t nil)
                     (if (memq 'meta mods) t nil)
                     (if (memq 'control mods) t nil)
                     px py)))))))
      (let ((btn (event-basic-type event)))
        (cond
         ((and (eq btn 'mouse-3) (bound-and-true-p context-menu-mode)
               (fboundp 'context-menu-open))
          (when (memq 'down (event-modifiers event))
            (context-menu-open)))
         ((eq btn 'mouse-2)
          (unless (memq 'down (event-modifiers event))
            (when (and (window-live-p win) (not (eq win (selected-window))))
              (select-window win))
            (with-current-buffer (if (window-live-p win) (window-buffer win) (current-buffer))
              (let ((sel (or (and (fboundp 'gui-get-primary-selection)
                                  (ignore-errors (gui-get-primary-selection)))
                             (and (fboundp 'gui-get-selection)
                                  (ignore-errors (gui-get-selection 'PRIMARY)))
                             (ignore-errors (current-kill 0 t)))))
                (when (and (stringp sel) (not (string-empty-p sel)))
                  (vtermrs-send-string sel t))))))
         ((memq 'down (event-modifiers event))
          (when (eq btn 'mouse-1)
            (mouse-drag-region event)))
         (t
          (mouse-set-point event)))))))

(defun vtermrs-mouse-drag (event)
  "Handle mouse drag EVENT."
  (interactive "e")
  (if (vtermrs--mouse-enabled-for-event-p event)
      (vtermrs--mouse-event-to-terminal event)
    (mouse-set-region event)))

(defun vtermrs-mouse-up (event)
  "Handle mouse up EVENT."
  (interactive "e")
  (if (vtermrs--mouse-enabled-for-event-p event)
      (vtermrs--mouse-event-to-terminal event)
    (mouse-set-point event)))

(defun vtermrs--scroll-target-window (event fn arg)
  "Scroll EVENT's target window (or selected window) via FN with ARG."
  (let ((win (or (vtermrs--mouse-event-window event) (selected-window))))
    (when (window-live-p win)
      (with-selected-window win
        (ignore-errors (funcall fn arg))))))

(defcustom vtermrs-alternate-scroll t
  "Non-nil means that the mouse wheel moves in programs like less and man.
They show the alternate screen and do not use the mouse, so that the wheel sends
them arrow keys, as in other terminals.  With Shift, Control or Meta it scrolls the
window."
  :type 'boolean
  :group 'vtermrs)

(defun vtermrs--alternate-scroll (event lines)
  "Send the program arrow keys for LINES of the wheel EVENT, if it wants them.
Return non-nil if that is so."
  (let ((key (pcase (event-basic-type event)
               ((or 'wheel-up 'mouse-4) "<up>")
               ((or 'wheel-down 'mouse-5) "<down>")))
        (window (vtermrs--mouse-event-window event)))
    (when (and vtermrs-alternate-scroll key
               (not (cl-intersection '(shift control meta) (event-modifiers event))))
      (with-current-buffer (if window (window-buffer window) (current-buffer))
        (when (and (derived-mode-p 'vtermrs-mode)
                   (not vtermrs-copy-mode)
                   (vtermrs--alt-screen-p))
          (dotimes (_ lines)
            (vtermrs-send-key key))
          t)))))

(defun vtermrs-wheel-up (event)
  "Handle wheel up EVENT."
  (interactive "e")
  (cond ((vtermrs--mouse-enabled-for-event-p event)
         (vtermrs--mouse-event-to-terminal event))
        ((vtermrs--alternate-scroll event 3))
        (t (vtermrs--scroll-target-window event #'scroll-down 3))))

(defun vtermrs-wheel-down (event)
  "Handle wheel down EVENT."
  (interactive "e")
  (cond ((vtermrs--mouse-enabled-for-event-p event)
         (vtermrs--mouse-event-to-terminal event))
        ((vtermrs--alternate-scroll event 3))
        (t (vtermrs--scroll-target-window event #'scroll-up 3))))

(defun vtermrs-wheel-left (event)
  "Handle horizontal wheel left EVENT."
  (interactive "e")
  (if (vtermrs--mouse-enabled-for-event-p event)
      (vtermrs--mouse-event-to-terminal event)
    (vtermrs--scroll-target-window event #'scroll-right 3)))

(defun vtermrs-wheel-right (event)
  "Handle horizontal wheel right EVENT."
  (interactive "e")
  (if (vtermrs--mouse-enabled-for-event-p event)
      (vtermrs--mouse-event-to-terminal event)
    (vtermrs--scroll-target-window event #'scroll-left 3)))

;;; ============================================================
;;; Global Hooks
;;; ============================================================

;; Register global exit hook for session management
(add-hook 'kill-emacs-query-functions #'vtermrs--query-kill-emacs)

;;; ============================================================
;;; Editing the Command Line
;;; ============================================================

(defun vtermrs--terminal-cursor ()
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

(defun vtermrs-goto-cursor ()
  "Move point to the cursor of the terminal."
  (interactive)
  (let ((cursor (vtermrs--terminal-cursor)))
    (when cursor
      (goto-char cursor))))

(defun vtermrs--row-wrapped-p ()
  "Return non-nil if the terminal wrapped the row of point into the next one."
  (let ((line (line-number-at-pos nil t)))
    (assq line
          (cond (vtermrs--server-mode
                 (vtermrs--server-wrapped-lines (line-beginning-position)
                                                (min (point-max) (1+ (line-end-position)))))
                ((and (user-ptrp vtermrs--term) (fboundp 'vtermrs--wrapped-lines))
                 (vtermrs--wrapped-lines vtermrs--term line (1+ line)))))))

(defun vtermrs--line-start (&optional pos)
  "Return the start of the line of POS, or of point.
All rows of a line that the terminal wrapped belong to it."
  (save-excursion
    (when pos (goto-char pos))
    (forward-line 0)
    (while (and (not (bobp))
                (save-excursion (forward-line -1) (vtermrs--row-wrapped-p)))
      (forward-line -1))
    (point)))

(defun vtermrs--command-start ()
  "Return the end of the last prompt before point.
If the shell marks no prompts, look for what is like one in the line of point,
or return its start."
  (or (car (last (cl-remove-if (lambda (pos) (> pos (point))) (vtermrs--prompt-positions))))
      (save-excursion
        (goto-char (vtermrs--line-start))
        (if (looking-at "\\(?:([[:alnum:]-]+)\\|[^#$%>❯➜λ\n]*[#$%>❯➜λ]+\\) ")
            (match-end 0)
          (point)))))

(defvar-local vtermrs--suggestion-color nil
  "Color of a suggestion that the shell took over when the cursor moved into it.")

(defun vtermrs--text-color (start end)
  "Return the color that all the text from START to END has, or nil."
  (let ((color nil) (same t) (pos start))
    (while (and same (< pos end))
      (unless (memq (char-after pos) '(?\s ?\n))
        (let* ((face (get-char-property pos 'face))
               (foreground (and (consp face) (ignore-errors (plist-get face :foreground)))))
          (if color
              (setq same (equal color foreground))
            (setq color foreground
                  same (stringp foreground)))))
      (setq pos (1+ pos)))
    (and same color)))

(defun vtermrs--suggestion-p (start end)
  "Return non-nil if the text from START to END is a suggestion of the shell.
Such text, of fish or zsh-autosuggestions, follows the cursor and is gray, or has
the color `vtermrs--suggestion-color'."
  (let ((color (vtermrs--text-color start end)))
    (and color (string-match-p "\\`#[[:xdigit:]]\\{6\\}\\'" color)
         (or (equal color vtermrs--suggestion-color)
             (and (vectorp vtermrs--theme-palette) (> (length vtermrs--theme-palette) 8)
                  (equal (downcase color)
                         (downcase (or (aref vtermrs--theme-palette 8) ""))))
             (let ((rgb (mapcar (lambda (i) (string-to-number (substring color i (+ i 2)) 16))
                                '(1 3 5))))
               (and (<= (- (apply #'max rgb) (apply #'min rgb)) 24)
                    (<= 48 (car rgb) 192)))))))

(defun vtermrs--right-prompt-start (start end)
  "Return the end of the text before a right prompt between START and END, or END.
Such a prompt ends at the right edge of the terminal, after the longest gap."
  (let ((width (cdr vtermrs--last-size)) (gap 1) (found end))
    (when (and width (save-excursion (goto-char end) (>= (current-column) (- width 2))))
      (save-excursion
        (goto-char start)
        (while (re-search-forward "  +" end t)
          (when (> (- (match-end 0) (match-beginning 0)) gap)
            (setq gap (- (match-end 0) (match-beginning 0))
                  found (match-beginning 0))))))
    found))

(defun vtermrs--line-end (&optional pos)
  "Return the end of the text in the line of POS, or of point.
All rows of a line that the terminal wrapped belong to it.  Spaces count only up
to the cursor of the terminal, and what the shell suggests after it does not."
  (save-excursion
    (when pos (goto-char pos))
    (let ((start (vtermrs--line-start))
          (cursor (vtermrs--terminal-cursor)))
      (while (and (vtermrs--row-wrapped-p) (zerop (forward-line 1))))
      (let ((beg (line-beginning-position))
            (end (line-end-position)))
        (goto-char end)
        (skip-chars-backward " " beg)
        (when (and cursor (<= start cursor) (< cursor (point)))
          (goto-char (vtermrs--right-prompt-start (max beg cursor) (point))))
        (cond ((null cursor) (point))
              ((<= (point) cursor end) cursor)
              ((and (<= start cursor) (< cursor (point))
                    (vtermrs--suggestion-p cursor (point)))
               cursor)
              (t (point)))))))

(defun vtermrs--in-command-p (&optional pos)
  "Return non-nil if POS, or point, is in the command that is being edited."
  (save-excursion
    (let ((pos (or pos (point))))
      (vtermrs-goto-cursor)
      (<= (vtermrs--command-start) pos))))

(defun vtermrs--alt-screen-p ()
  "Return non-nil if a program shows the alternate screen in this terminal."
  (if vtermrs--server-mode
      (cadr vtermrs--server-image-screen)
    (and (user-ptrp vtermrs--term)
         (fboundp 'vtermrs--is-alt-screen)
         (vtermrs--is-alt-screen vtermrs--term))))

(defun vtermrs--terminal-characters (start end)
  "Return how many characters the shell has between START and END.
The ends of rows do not count, but the spaces that a wrapped row ends with do.
Shells take marks without a width together with the character before."
  (cl-count-if (lambda (c) (and (/= c ?\n) (> (char-width c) 0)))
               (filter-buffer-substring start end)))

(defun vtermrs--await-cursor (target &optional patience)
  "Show the output until the cursor of the terminal is at TARGET and return t.
Return nil if it does not get there: if it moved and stopped elsewhere, or if
nothing happens for PATIENCE seconds, by default one."
  (let* ((process (if vtermrs--server-mode vtermrs--server-process vtermrs--process))
         (before (vtermrs--terminal-cursor))
         (cursor before)
         (start (float-time))
         (changed nil))
    (while (and (not (eql cursor target))
                (process-live-p process)
                (< (- (float-time) (or changed start)) (if changed 0.12 (or patience 1.0))))
      (accept-process-output process 0.02)
      (unless vtermrs--server-mode
        (setq vtermrs--render-pending t)
        (vtermrs--do-render))
      (let ((now (vtermrs--terminal-cursor)))
        (unless (eql now cursor)
          (setq cursor now
                changed (float-time)))))
    (eql cursor target)))

(defun vtermrs--send-keys-and-show (key count)
  "Send KEY to the terminal COUNT times and show what that does."
  (dotimes (_ count)
    (vtermrs-send-key key))
  (when (> count 0)
    (vtermrs--await-cursor nil 0.2)))

(defun vtermrs--enters-suggestion-p (cursor target)
  "Move from CURSOR to the next character, and return t if that is no real text.
Do so only if the text up to TARGET has a color of its own, as a suggestion does.
The shell takes a suggestion over then: let it undo that."
  (let ((color (vtermrs--text-color cursor target))
        (next (save-excursion
                (goto-char cursor)
                (forward-char 1)
                (skip-chars-forward "\n")
                (point))))
    (when (and color (< next target))
      (vtermrs-send-key "<right>")
      (unless (vtermrs--await-cursor next)
        (when (> (or (vtermrs--terminal-cursor) 0) next)
          (setq vtermrs--suggestion-color color)
          (vtermrs-send-string "\C-_")
          (vtermrs--await-cursor cursor)
          t)))))

(defun vtermrs--send-keys-to-reach (target)
  "Send arrow keys until the cursor of the terminal is at TARGET.
Shells differ in what is one character, so look where the cursor gets."
  (let ((cursor (vtermrs--terminal-cursor)))
    (unless (and cursor (< cursor target)
                 (vtermrs--enters-suggestion-p cursor (max target (vtermrs--line-end cursor))))
      (vtermrs--send-arrows-to-reach target))))

(defun vtermrs--send-arrows-to-reach (target)
  "Send arrow keys until the cursor of the terminal is at TARGET or stays."
  (let ((tries 5) cursor last)
    (while (and (> tries 0)
                (setq cursor (vtermrs--terminal-cursor))
                (/= cursor target)
                (not (eql cursor last)))
      (setq last cursor
            tries (1- tries))
      (dotimes (_ (max 1 (vtermrs--terminal-characters (min cursor target) (max cursor target))))
        (vtermrs-send-key (if (< target cursor) "<left>" "<right>")))
      (when (vtermrs--await-cursor target)
        (setq tries 0)))))

(defun vtermrs-goto-char (pos)
  "Move the cursor of the terminal to POS in the command that is being edited.
Return non-nil if that is possible."
  (when (and (vtermrs--in-command-p pos)
             ;; There, the keys would go to the program.
             (not (vtermrs--alt-screen-p)))
    (vtermrs-goto-cursor)
    (vtermrs--send-keys-to-reach pos)
    t))

(defun vtermrs-delete-region (start end)
  "Delete the text from START to END in the command that is being edited.
Return how many characters the shell deleted, one by one."
  (let ((sent 0) (tries 5) (last nil) (count 0))
    ;; Backwards, as not every shell knows the key for the other direction.
    (when (vtermrs-goto-char end)
      ;; The cursor stays before what is not in the command, like a right prompt.
      (setq last (min end (or (vtermrs--terminal-cursor) start))
            count (vtermrs--terminal-characters (min start last) last))
      (while (and (> tries 0) (< start last))
        (dotimes (_ count)
          (vtermrs-send-key "<backspace>"))
        (setq sent (+ sent count)
              tries (1- tries))
        (let ((cursor (if (vtermrs--await-cursor start)
                          start
                        (vtermrs--terminal-cursor))))
          (if (or (null cursor) (<= cursor start) (>= cursor last))
              (setq tries 0)
            (setq last cursor
                  count (max 1 (vtermrs--terminal-characters start cursor)))))))
    sent))

;;; ============================================================
;;; Evil
;;; ============================================================

(defcustom vtermrs-evil-bindings t
  "Non-nil means to load `vtermrs-evil' if evil is there.
It has bindings for terminals in the states of evil.  Set this before loading."
  :type 'boolean
  :group 'vtermrs)

(provide 'vtermrs)

;; `vtermrs-evil' requires this file, and evil may be there already.
(declare-function evil-initial-state "evil-core")
(declare-function evil-set-initial-state "evil-core")
(with-eval-after-load 'evil
  ;; As evil does it for `term-mode' and `eshell-mode': keys go to the program.
  (unless (evil-initial-state 'vtermrs-mode)
    (evil-set-initial-state 'vtermrs-mode 'insert))
  (when vtermrs-evil-bindings
    (require 'vtermrs-evil nil t)))

;;; vtermrs.el ends here
