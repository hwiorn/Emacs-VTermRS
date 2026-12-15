#!/bin/bash
set -e

PROJECT_ROOT="$(cd "$(dirname "$0")" && pwd)"

if [ "$(uname)" == "Darwin" ]; then
	EXT="dylib"
else
	EXT="so"
fi

if [ -n "${VTERMRS_TEST_MODULE:-}" ]; then
	if [[ "$VTERMRS_TEST_MODULE" = /* ]]; then
		ARTIFACT="$VTERMRS_TEST_MODULE"
	else
		ARTIFACT="$PROJECT_ROOT/$VTERMRS_TEST_MODULE"
	fi
	if [ ! -f "$ARTIFACT" ]; then
		echo "Error: VTERMRS_TEST_MODULE not found: $ARTIFACT"
		exit 1
	fi
else
	ARTIFACT="$PROJECT_ROOT/target/release/libemacs_vtermrs.$EXT"
	if [ ! -f "$ARTIFACT" ]; then
		ARTIFACT="$PROJECT_ROOT/target/debug/libemacs_vtermrs.$EXT"
		if [ ! -f "$ARTIFACT" ]; then
			echo "Error: No build artifact found. Please run 'cargo build --release' first."
			exit 1
		fi
		echo "Warning: Using debug build. Run 'cargo build --release' for better performance."
	fi
fi

ln -sf "$ARTIFACT" "$PROJECT_ROOT/vtermrs-module.so"
PRELOAD_MOD="(progn (setq vtermrs-install-dir \"$PROJECT_ROOT\") (module-load \"$ARTIFACT\") (setq vtermrs--module-loaded t))"

echo "=== Test 1: vtermrs standalone ==="
emacs -Q -L "$PROJECT_ROOT" --batch \
	--eval "$PRELOAD_MOD" \
	--eval "(condition-case err
                (progn
                  (require 'vtermrs)
                  (message \"[OK] vtermrs loaded\")
                  (unless (fboundp 'vtermrs--new) (error \"vtermrs--new not bound\"))
                  (unless (fboundp 'vtermrs) (error \"vtermrs command not bound\"))
                  (message \"[OK] All vtermrs bindings verified\"))
              (error (message \"[FAIL] %s\" err) (kill-emacs 1)))"

echo ""
echo "=== Test 2: vtermrs-compat provides vterm command ==="
emacs -Q -L "$PROJECT_ROOT" --batch \
	--eval "$PRELOAD_MOD" \
	--eval "(condition-case err
                (progn
                  (require 'vtermrs-compat)
                  (message \"[OK] vtermrs-compat loaded\")
                  (unless (fboundp 'vterm) (error \"vterm command not bound\"))
                  (unless (fboundp 'vterm-mode) (error \"vterm-mode not bound\"))
                  (message \"[OK] vterm command available via vtermrs-compat\"))
              (error (message \"[FAIL] %s\" err) (kill-emacs 1)))"

echo ""
echo "=== Test 3: Coexistence - C vterm + vtermrs-compat ==="
emacs -Q -L "$PROJECT_ROOT" --batch \
	--eval "$PRELOAD_MOD" \
	--eval "(condition-case err
                (progn
                  ;; Simulate C vterm-module already loaded
                  (defun vterm--new-c (&rest args) :c-term)
                  (defalias 'vterm--new 'vterm--new-c)
                  (provide 'vterm-module)
                  (message \"[OK] Simulated C vterm-module loaded\")
                  
                  ;; Load vtermrs-compat
                  (require 'vtermrs-compat)
                  (message \"[OK] vtermrs-compat loaded alongside C module\")
                  
                  ;; vterm command should now use vtermrs
                  (unless (eq (symbol-function 'vterm-mode) 'vtermrs-mode)
                    (error \"vterm-mode should alias vtermrs-mode\"))
                  
                  ;; C vterm--new should remain untouched
                  (unless (eq (symbol-function 'vterm--new) 'vterm--new-c)
                    (error \"C vterm--new was overwritten!\"))
                  (message \"[OK] C vterm--new preserved, vterm command uses vtermrs\"))
              (error (message \"[FAIL] %s\" err) (kill-emacs 1)))"

echo ""
echo "=== Test 4: ERT tests ==="
emacs -Q -L "$PROJECT_ROOT" -L "$PROJECT_ROOT/test" --batch \
	--eval "$PRELOAD_MOD" \
	-l vtermrs \
	-l ert \
	-l vterm-test.el \
	-l vtermrs-scrollback-test.el \
	-l vtermrs-render-ref-test.el \
	-l vtermrs-matrix-test.el \
	-l vtermrs-detached-test.el \
	-f ert-run-tests-batch-and-exit

echo ""
echo "=== Test 5: Byte-compile undefined internal function audit ==="
emacs -Q -L "$PROJECT_ROOT" --batch \
	--eval "$PRELOAD_MOD" \
	-l bytecomp \
	-l vtermrs \
	--eval "(let* ((tmp-elc (make-temp-file \"vtermrs-bc-\" nil \".elc\"))
                       (byte-compile-dest-file-function (lambda (_) tmp-elc))
                       (warnings nil)
                       (byte-compile-log-warning-function
                        (lambda (string &optional _pos _fill _level)
                          (push string warnings)
                          t)))
                  (unwind-protect
                      (progn
                        (byte-compile-file (expand-file-name \"vtermrs.el\" \"$PROJECT_ROOT\"))
                        (byte-compile-file (expand-file-name \"vtermrs-detached.el\" \"$PROJECT_ROOT\"))
                        (let ((bad (seq-filter
                                    (lambda (w)
                                      (and (string-match-p \"not known to be defined\" w)
                                           (string-match-p \"vtermrs\" w)))
                                    warnings)))
                          (if bad
                              (progn
                                (dolist (b bad) (message \"[FAIL] Undefined vtermrs symbol: %s\" b))
                                (kill-emacs 1))
                            (message \"[OK] Zero undefined vtermrs symbols in byte-compile audit\"))))
                    (when (file-exists-p tmp-elc)
                      (delete-file tmp-elc))))"
