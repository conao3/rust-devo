.PHONY: help
help:
	@printf '%s\n' 'targets: build check test lint plan run fmt'

.PHONY: build
build:
	cargo build

.PHONY: check
check:
	cargo check

.PHONY: test
test:
	cargo test

.PHONY: lint
lint:
	cargo fmt --check
	cargo clippy --all-targets --all-features -- -D warnings

.PHONY: plan
plan:
	cargo run -- session generate-session-script --file examples/devo.yaml --output text

.PHONY: run
run:
	cargo run -- session start-session --file examples/devo.yaml --session-name devo-example

.PHONY: fmt
fmt:
	nix fmt
