PREFIX ?= $(HOME)/.local
DESTDIR ?=

.PHONY: build test check install uninstall extension inspect

build:
	cargo build --release --locked

test:
	cargo test --locked
	node --test tests/extension*.mjs
	python3 scripts/inspect-snipaste.py --self-test
	python3 scripts/test-install.py

check:
	cargo fmt --check
	cargo clippy --all-targets --locked -- -D warnings

install: build
	sh scripts/install.sh install --prefix "$(PREFIX)" $(if $(DESTDIR),--destdir "$(DESTDIR)")

uninstall:
	sh scripts/install.sh uninstall --prefix "$(PREFIX)" $(if $(DESTDIR),--destdir "$(DESTDIR)")

extension:
	sh scripts/install.sh pack

inspect:
	python3 scripts/inspect-snipaste.py "$(DESKTOP)"
