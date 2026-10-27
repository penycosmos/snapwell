PREFIX ?= $(HOME)/.local
DESTDIR ?=

.PHONY: build test test-native check install uninstall extension inspect

build:
	cargo build --release --locked

test:
	cargo test --locked
	node --test tests/extension*.mjs
	python3 scripts/inspect-snipaste.py --self-test
	python3 scripts/test-install.py

test-native: build
	sh scripts/test-session.sh node --test tests/extension-native.mjs
	sh scripts/test-session.sh cargo test --locked --bin snapwell capture::tests::native_capture_replay_pointer_and_cancel -- --ignored --nocapture --test-threads=1
	sh scripts/test-session.sh cargo test --locked --bin snapwell content::tests::native_html_and_text_snapshot -- --ignored --nocapture --test-threads=1
	sh scripts/test-session.sh cargo test --locked --bin snapwell pins::tests::native_pin_lifecycle -- --ignored --nocapture --test-threads=1
	sh scripts/test-session.sh python3 tests/application-native.py --binary target/release/snapwell
	sh scripts/test-session.sh python3 tests/application-mixed.py --binary target/release/snapwell
	sh scripts/test-session.sh python3 tests/application-t10.py --binary target/release/snapwell --final-features
	sh scripts/test-session.sh python3 tests/application-layout.py --binary target/release/snapwell
	sh scripts/test-session.sh python3 tests/application-clickthrough.py --binary target/release/snapwell
	sh scripts/test-session.sh python3 tests/application-delivery.py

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
