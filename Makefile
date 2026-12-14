# Makefile for emacs-vtermrs

# Detect OS for library extension
UNAME_S := $(shell uname -s)
ifeq ($(UNAME_S),Darwin)
	EXT = dylib
else
	EXT = so
endif

# Target library name expected by vterm.el
MODULE_NAME = vterm-module.so

all: build copy

build:
	cargo build

copy:
	cp target/debug/libemacs_vtermrs.$(EXT) $(MODULE_NAME)

# Test command as requested
# Loads vterm.el and tries to start vterm
test: all
	emacs -Q -L . --eval "(require 'vterm)" --eval "(vterm)"

.PHONY: ci ci-quick
ci:
	./scripts/ci-local.sh

ci-quick:
	./scripts/ci-local.sh --quick

clean:
	cargo clean
	rm -f $(MODULE_NAME)
