# tojfl — build contract. `make verify` is the pre-push gate.

CARGO ?= cargo
CLI_PATH := crates/tojfl-cli

.PHONY: all build test lint fmt fmt-check check smoke verify install clean dev

all: check

build:
	$(CARGO) build --workspace

# `test-keys` keeps the black-box tests' keychain in files; a release has none of it.
test:
	$(CARGO) test --workspace --features tojfl-cli/test-keys

lint:
	$(CARGO) clippy --workspace --all-targets --features tojfl-cli/test-keys -- -D warnings
	$(CARGO) clippy --workspace -- -D warnings

fmt:
	$(CARGO) fmt --all

fmt-check:
	$(CARGO) fmt --all -- --check

check: fmt-check lint test build

# A plain build: no tests' key store in it, and an account command without
# --profile stops at exit 2 before any key is read. The binary runs with a home
# of its own; cargo keeps the real one, where rustup is.
SMOKE_ENV = HOME=$(CURDIR)/target/smoke/home XDG_CONFIG_HOME=$(CURDIR)/target/smoke/config USERPROFILE=$(CURDIR)/target/smoke/home
smoke:
	$(CARGO) build --release -p tojfl-cli
	@! grep -aq TOJFL_TEST_KEYS target/release/tojfl
	@! grep -aq TOJFL_TEST_NOW target/release/tojfl
	$(SMOKE_ENV) ./target/release/tojfl --version
	$(SMOKE_ENV) ./target/release/tojfl --help >/dev/null
	$(SMOKE_ENV) ./target/release/tojfl mcp --list-tools >/dev/null
	$(SMOKE_ENV) ./target/release/tojfl info >/dev/null
	@set +e; $(SMOKE_ENV) ./target/release/tojfl balance >/dev/null 2>&1; code=$$?; set -e; test $$code -eq 2
	@echo "smoke ok"

verify: fmt-check lint test smoke
	@echo "verify ok"

# `cargo install` ad-hoc signs, which gives the binary a *new* code identity
# every time. macOS scopes keychain "Always Allow" grants to that identity, so
# an unsigned reinstall silently revokes them and the next run prompts again.
# Re-signing with the stable shared identity keeps one grant valid across every
# future install.
install: SIGN_TARGET = $${CARGO_INSTALL_ROOT:-$$HOME/.cargo}/bin/tojfl
install:
	$(CARGO) install --path $(CLI_PATH) --locked
	@$(SIGN)

clean:
	$(CARGO) clean

# Debug build re-signed with the same stable identity (Apple Development when
# the keychain has one, else pk-cli-codesign), so the dev loop doesn't
# re-prompt either (see cli-common/scripts/dev-sign.sh).
dev: SIGN_TARGET = target/debug/tojfl
dev:
	cargo build
	@$(SIGN)

# Shared re-signing step. No-ops with a note when the helper or identity is
# absent (CI, Linux, a fresh machine that hasn't run setup-dev-signing.sh).
define SIGN
if [ -x "$$HOME/Dev/cli-common/scripts/dev-sign.sh" ]; then \
	"$$HOME/Dev/cli-common/scripts/dev-sign.sh" "$(SIGN_TARGET)"; \
else echo "cli-common/scripts/dev-sign.sh not found — $(SIGN_TARGET) left ad-hoc signed"; fi
endef
