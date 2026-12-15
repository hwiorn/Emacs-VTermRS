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

all: copy

build:
	cargo build

copy: build
	cp target/debug/libemacs_vtermrs.$(EXT) $(MODULE_NAME)

# Run full ERT test suite against the freshly built module
test: all
	VTERMRS_TEST_MODULE=target/debug/libemacs_vtermrs.$(EXT) ./run_test.sh

.PHONY: ci ci-quick
ci:
	./scripts/ci-local.sh

ci-quick:
	./scripts/ci-local.sh --quick

clean:
	cargo clean
	rm -f $(MODULE_NAME)
