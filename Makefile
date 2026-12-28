BIN := tps
CARGO ?= cargo

.PHONY: build release test lint fmt fmt-check clean install deps smoke verify dev

build dev:
	$(CARGO) build --locked

release:
	$(CARGO) build --release --locked

test:
	$(CARGO) test --locked

lint:
	$(CARGO) clippy --all-targets --locked -- -D warnings

fmt:
	$(CARGO) fmt

fmt-check:
	$(CARGO) fmt --check

clean:
	$(CARGO) clean

deps:
	$(CARGO) fetch --locked

# `--locked` builds from Cargo.lock, the versions the tests and audit ran on.
install:
	$(CARGO) install --path . --locked --force

# Offline, against a debug build.
smoke: build
	@set -e; \
	$(CARGO) run -q --locked -- --version >/dev/null; \
	$(CARGO) run -q --locked -- info >/dev/null; \
	echo "smoke ok"

verify: fmt-check lint test smoke
