;;; vterm-bench-compare.el --- Benchmark comparison for vterm backends -*- lexical-binding: t; -*-

(require 'cl-lib)

;;; Configuration
(defvar vterm-bench-vterm-path "/Users/gglee/.config/emacs/.local/straight/build-30.2/vterm/")
(defvar vterm-bench-vtermrs-path (file-name-directory (or load-file-name buffer-file-name)))

(defvar vterm-bench-iterations 100)
(defvar vterm-bench-results nil)

;;; Load original vterm first (from its own directory with its own module)
(let ((default-directory vterm-bench-vterm-path))
  (add-to-list 'load-path vterm-bench-vterm-path)
  (require 'vterm))

;;; Load vtermrs module directly (bypass vtermrs.el auto-detection)
(let* ((module-dir (expand-file-name ".." vterm-bench-vtermrs-path))
       (ext (pcase system-type
              ('darwin ".dylib")
              ('windows-nt ".dll")
              (_ ".so")))
       (lib-prefix (if (eq system-type 'windows-nt) "" "lib"))
       (lib-name (concat lib-prefix "emacs_vtermrs" ext))
       (env-mod (getenv "VTERMRS_BENCH_MODULE"))
       (candidates (delq nil
                         (list (and env-mod (not (string-empty-p env-mod)) env-mod)
                               (expand-file-name (concat "target/release/" lib-name) module-dir)
                               (expand-file-name (concat "target/debug/" lib-name) module-dir))))
       (module-path (cl-find-if #'file-exists-p candidates)))
  (unless module-path
    (error "vtermrs module not found (checked %S). Run `cargo build --release` first" candidates))
  (message "Loading vtermrs module from %s" module-path)
  (module-load module-path))

;;; Load vtermrs elisp (module already loaded, skip auto-detection)
(setq vtermrs--module-loaded t)
(add-to-list 'load-path (expand-file-name ".." vterm-bench-vtermrs-path))
(require 'vtermrs)

;;; Benchmark Helpers

(defmacro vterm-bench-measure-time (&rest body)
  "Measure execution time of BODY."
  `(let ((start (float-time)))
     ,@body
     (- (float-time) start)))

(defun vterm-bench-record (backend test-name elapsed ops unit)
  "Record benchmark result."
  (push (list backend test-name elapsed ops unit) vterm-bench-results))

;;; Test Scenarios

(defun vterm-bench-run-scenario-throughput (backend-type)
  "Run throughput benchmark for BACKEND-TYPE."
  (let ((rows 24) (cols 80)
        (large-data (make-string 10000 ?x)))
    (message "Running throughput test for %s..." backend-type)
    (cond
     ((eq backend-type 'original-vterm)
      (with-temp-buffer
        (let ((vterm-copy-mode nil)
              (inhibit-read-only t))
          (vterm-mode)
          (let ((elapsed (vterm-bench-measure-time
                          (dotimes (_ vterm-bench-iterations)
                            (vterm--write-input vterm--term large-data)
                            (vterm--update vterm--term)))))
            (vterm-bench-record "Original VTerm" "Throughput (10KB write + update)" elapsed (/ (* vterm-bench-iterations 10.0) elapsed) "KB/sec")))))
     
     (t ;; vtermrs backends
      (let ((vtermrs-backend backend-type))
        (with-temp-buffer
          (let ((term (vtermrs--new rows cols 1000 nil nil nil nil nil))
                (inhibit-read-only t))
            (let ((elapsed (vterm-bench-measure-time
                            (dotimes (_ vterm-bench-iterations)
                              (vtermrs--write-input term large-data)
                              (vtermrs--update term)))))
              (vterm-bench-record (symbol-name backend-type) "Throughput (10KB write + update)" elapsed (/ (* vterm-bench-iterations 10.0) elapsed) "KB/sec")))))))))

(defun vterm-bench-run-scenario-redraw (backend-type)
  "Run redraw benchmark for BACKEND-TYPE."
  (let ((rows 24) (cols 80))
    (message "Running redraw test for %s..." backend-type)
    (cond
     ((eq backend-type 'original-vterm)
      (with-temp-buffer
        (let ((inhibit-read-only t))
          (vterm-mode)
          (vterm--write-input vterm--term (make-string (* rows cols) ?X))
          (vterm--redraw vterm--term)
          (let ((elapsed (vterm-bench-measure-time
                          (dotimes (i vterm-bench-iterations)
                            (vterm--write-input vterm--term (format "\e[%d;1HX" (1+ (mod i rows))))
                            (vterm--update vterm--term)
                            (vterm--redraw vterm--term)))))
            (vterm-bench-record "Original VTerm" "Redraw (Single Line Change)" elapsed (/ (float vterm-bench-iterations) elapsed) "fps")))))
     
     (t ;; vtermrs backends
      (let ((vtermrs-backend backend-type))
        (with-temp-buffer
          (let ((term (vtermrs--new rows cols 1000 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input term (make-string (* rows cols) ?X))
            (vtermrs--redraw term)
            (let ((elapsed (vterm-bench-measure-time
                            (dotimes (i vterm-bench-iterations)
                              (vtermrs--write-input term (format "\e[%d;1HX" (1+ (mod i rows))))
                              (vtermrs--update term)
                              (vtermrs--redraw term)))))
              (vterm-bench-record (symbol-name backend-type) "Redraw (Single Line Change)" elapsed (/ (float vterm-bench-iterations) elapsed) "fps")))))))))

(defun vterm-bench-run-scenario-redraw-diff (backend-type)
  "Run diff-based redraw benchmark for BACKEND-TYPE (vtermrs only)."
  (let ((rows 24) (cols 80))
    (unless (eq backend-type 'original-vterm)
      (message "Running redraw-diff test for %s..." backend-type)
      (let ((vtermrs-backend backend-type))
        (with-temp-buffer
          (let ((term (vtermrs--new rows cols 1000 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input term (make-string (* rows cols) ?X))
            (vtermrs--redraw term)
            (let ((elapsed (vterm-bench-measure-time
                            (dotimes (i vterm-bench-iterations)
                              (vtermrs--write-input term (format "\e[%d;1HX" (1+ (mod i rows))))
                              (vtermrs--update term)
                              (vtermrs--redraw-diff term)))))
              (vterm-bench-record (symbol-name backend-type) "Redraw-Diff (Single Line)" elapsed (/ (float vterm-bench-iterations) elapsed) "fps"))))))))

(defun vterm-bench-run-scenario-full-redraw (backend-type)
  "Run full screen redraw benchmark for BACKEND-TYPE."
  (let ((rows 24) (cols 80))
    (message "Running full redraw test for %s..." backend-type)
    (cond
     ((eq backend-type 'original-vterm)
      (with-temp-buffer
        (let ((inhibit-read-only t))
          (vterm-mode)
          (vterm--write-input vterm--term (make-string (* rows cols) ?X))
          (let ((elapsed (vterm-bench-measure-time
                          (dotimes (_ vterm-bench-iterations)
                            (vterm--write-input vterm--term "\e[2J\e[H")
                            (vterm--update vterm--term)
                            (vterm--redraw vterm--term)))))
            (vterm-bench-record "Original VTerm" "Full Redraw (Clear + Redraw)" elapsed (/ (float vterm-bench-iterations) elapsed) "fps")))))
     
     (t ;; vtermrs backends
      (let ((vtermrs-backend backend-type))
        (with-temp-buffer
          (let ((term (vtermrs--new rows cols 1000 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input term (make-string (* rows cols) ?X))
            (let ((elapsed (vterm-bench-measure-time
                            (dotimes (_ vterm-bench-iterations)
                              (vtermrs--write-input term "\e[2J\e[H")
                              (vtermrs--update term)
                              (vtermrs--redraw term)))))
              (vterm-bench-record (symbol-name backend-type) "Full Redraw (Clear + Redraw)" elapsed (/ (float vterm-bench-iterations) elapsed) "fps")))))))))

(defun vterm-bench-run-scenario-alt-screen (backend-type)
  "Run alt screen (TUI app) benchmark for BACKEND-TYPE.
This tests the pre-rendering optimization for full screen TUI apps like htop, vim."
  (let ((rows 24) (cols 80))
    (unless (eq backend-type 'original-vterm)
      (message "Running alt screen test for %s..." backend-type)
      (let ((vtermrs-backend backend-type))
        (with-temp-buffer
          (let ((term (vtermrs--new rows cols 1000 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input term "\e[?1049h")
            (vtermrs--update term)
            (vtermrs--redraw term)
            (let ((elapsed (vterm-bench-measure-time
                            (dotimes (i vterm-bench-iterations)
                              (vtermrs--write-input term "\e[H")
                              (dotimes (row rows)
                                (vtermrs--write-input term
                                  (format "\e[%d;1H\e[38;5;%dm%s"
                                          (1+ row)
                                          (mod (+ i row) 256)
                                          (make-string cols (+ ?A (mod row 26))))))
                              (vtermrs--update term)
                              (vtermrs--redraw term)))))
              (vterm-bench-record (symbol-name backend-type) "Alt Screen (TUI Full Redraw)" elapsed (/ (float vterm-bench-iterations) elapsed) "fps"))
            (vtermrs--write-input term "\e[?1049l")
            (vtermrs--update term)))))))

(defun vterm-bench-run-scenario-alt-screen-partial (backend-type)
  "Run alt screen partial update benchmark for BACKEND-TYPE.
This tests partial updates in alt screen (e.g., status bar updates in TUI apps)."
  (let ((rows 24) (cols 80))
    (unless (eq backend-type 'original-vterm)
      (message "Running alt screen partial test for %s..." backend-type)
      (let ((vtermrs-backend backend-type))
        (with-temp-buffer
          (let ((term (vtermrs--new rows cols 1000 nil nil nil nil nil))
                (inhibit-read-only t))
            (vtermrs--write-input term "\e[?1049h")
            (dotimes (row rows)
              (vtermrs--write-input term (format "\e[%d;1H%s" (1+ row) (make-string cols ?X))))
            (vtermrs--update term)
            (vtermrs--redraw term)
            (let ((elapsed (vterm-bench-measure-time
                            (dotimes (i vterm-bench-iterations)
                              (vtermrs--write-input term
                                (format "\e[%d;1H\e[32mStatus: %04d\e[0m" rows i))
                              (vtermrs--update term)
                              (vtermrs--redraw term)))))
              (vterm-bench-record (symbol-name backend-type) "Alt Screen (Partial Update)" elapsed (/ (float vterm-bench-iterations) elapsed) "fps"))
            (vtermrs--write-input term "\e[?1049l")
            (vtermrs--update term)))))))

;;; Main Runner

(defun vterm-bench--backend-available-p (backend)
  "Check if BACKEND is available."
  (condition-case nil
      (let ((vtermrs-backend backend))
        (vtermrs--new 2 2 10 nil nil nil nil nil)
        t)
    (error nil)))

(defun vterm-bench-run-all ()
  "Run all benchmarks and generate report."
  (interactive)
  (setq vterm-bench-results nil)
  (let ((all-backends '(original-vterm libvterm wezterm ghostty)))
    (dolist (backend all-backends)
      (when (or (eq backend 'original-vterm)
                (vterm-bench--backend-available-p backend))
        (message "Testing backend: %s" backend)
        (condition-case err
            (progn
              (vterm-bench-run-scenario-throughput backend)
              (vterm-bench-run-scenario-redraw backend)
              (vterm-bench-run-scenario-redraw-diff backend)
              (vterm-bench-run-scenario-full-redraw backend)
              (vterm-bench-run-scenario-alt-screen backend)
              (vterm-bench-run-scenario-alt-screen-partial backend))
          (error (message "Skipping %s: %s" backend (error-message-string err)))))))
  (vterm-bench-generate-report))

(defun vterm-bench--get-baseline (test-case)
  "Get Original VTerm baseline performance for TEST-CASE."
  (let ((baseline nil))
    (dolist (res vterm-bench-results)
      (when (and (string= (nth 0 res) "Original VTerm")
                 (string= (nth 1 res) test-case))
        (setq baseline (nth 3 res))))
    baseline))

(defun vterm-bench-generate-report ()
  "Generate Markdown report from results."
  (with-current-buffer (get-buffer-create "*VTerm Benchmark Report*")
    (erase-buffer)
    (insert "# VTerm Performance Comparison Report\n\n")
    (insert "| Backend | Test Case | Elapsed (s) | Performance | Unit | vs Original |\n")
    (insert "| :--- | :--- | :---: | :---: | :--- | :---: |\n")
    (dolist (res (reverse vterm-bench-results))
      (let* ((backend (nth 0 res))
             (test-case (nth 1 res))
             (perf (nth 3 res))
             (baseline (vterm-bench--get-baseline test-case))
             (ratio (if (and baseline (> baseline 0)) (/ perf baseline) 1.0))
             (ratio-str (cond
                         ((string= backend "Original VTerm") "-")
                         ((null baseline) "N/A")
                         ((>= ratio 1.0) (format "**%.2fx**" ratio))
                         (t (format "%.2fx" ratio)))))
        (insert (format "| %s | %s | %.3f | %.2f | %s | %s |\n"
                        backend test-case (nth 2 res) perf (nth 4 res) ratio-str))))
    (insert "\n\nGenerated on: " (current-time-string) "\n")
    (display-buffer (current-buffer))))

;; Run if in batch mode
(when noninteractive
  (vterm-bench-run-all)
  (with-current-buffer "*VTerm Benchmark Report*"
    (princ (buffer-string))))

(provide 'vterm-bench-compare)
