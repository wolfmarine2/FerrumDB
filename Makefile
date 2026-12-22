# Standard Rust + Node workflow. The binary embeds web/dist/app.js at compile time.
.PHONY: build web run test check smoke

build: web
	cargo build --locked

web: web/node_modules/.installed
	npm --prefix web run build

web/node_modules/.installed: web/package-lock.json web/package.json
	npm --prefix web ci --ignore-scripts --no-fund --no-audit
	touch $@

run: web
	cargo run --locked

test: web
	npm --prefix web test
	cargo test --locked

check: test
	cargo fmt --check
	cargo clippy --locked --all-targets -- -D warnings

smoke: build
	python3 tests/smoke.py
