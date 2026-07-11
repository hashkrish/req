PREFIX ?= /usr/local
BINDIR := $(DESTDIR)$(PREFIX)/bin

.PHONY: build run fmt clippy test check install uninstall clean

build:
	cargo build

run: build
	cargo run

fmt:
	cargo fmt

clippy:
	cargo clippy --all-targets -- -D warnings

test: build
	cargo test

# full pre-commit gate: fmt + clippy (zero warnings) + tests
check: fmt clippy test

# install to $(PREFIX)/bin (override: make install PREFIX=$$HOME/.local)
install: check
	cargo build --release
	install -d $(BINDIR)
	install -m 755 target/release/req $(BINDIR)/req

uninstall:
	rm -f $(BINDIR)/req

clean:
	cargo clean
