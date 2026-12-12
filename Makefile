# Developer tasks. The gate of a change: `make gate` (see AGENTS.md).
#   make gate       the gate: the steps of GATE_STEPS with short output — the Rust workspace's checks (make rust)
#   make gate-full  every step, the lint and the tests of agentbus (Go) included: for a change of agentbus or the tools
#   make tools   installs the pinned linters (golangci-lint, staticcheck, shellcheck) into ~/.local/bin and cargo-nextest into ~/.cargo/bin
#   make lint    every static check and the Rust gate (also the CI entry point); fails when a tool is missing
#   make test    unit tests: Go (agentbus) and the Rust workspace
#   make test-one CRATE=<crate> [TEST=<filter>]   the tests of one crate, or one filter, under the test lock
#   make rust    the Rust workspace's checks: fmt, clippy -D warnings, tests, docs (docs/architecture.md)
#   make container-build [IMAGE=<tag>]  builds the rootless Podman image under the test lock
.PHONY: gate gate-full test test-one unit-go unit-bats lint lint-go lint-shell lint-docs tools build generate check-generated rust container-build

# Go modules of this repository (each has its own go.mod): the bus the agents talk to, and the tools that check it.
GO_MODULES := agentbus tools/doccheck tools/errgen
# Bash scripts checked with shellcheck.
SHELL_SCRIPTS := tools/install-linters.sh tools/gate.sh tools/test-lock.sh examples/notify/*.sh
# Linters are looked up in PATH and in ~/.local/bin, where `make tools` installs them.
export PATH := $(HOME)/.local/bin:$(PATH)
# The publication mode of the agent run that calls make (`AGENT_PUBLICATION=per-item` in a per-item team) must not reach
# the tests: the guard in their fixtures would judge the fixtures' merges by it (#636). `agent gate` clears it too.
unexport AGENT_PUBLICATION
# The prompts directory of the calling daemon or run (`AGENTS_PROMPTS_DIR`, set in the daemon container) must not reach
# the tests either: the guard in their fixtures would read the real prompts instead of the fixture's (finding F-218).
unexport AGENTS_PROMPTS_DIR

# Every target that runs tests holds the machine's test lock (tools/test-lock.sh): one test run at a time. A busy
# lock refuses with "another tests are running now - please wait before you try again" (exit 75); GATE_WAIT=1 waits.
# A recipe copied alone into another Makefile (the harness's fixtures) finds TEST_LOCK empty there and runs unlocked.
TEST_LOCK = tools/test-lock.sh $@

test:
	@$(TEST_LOCK) $(MAKE) --no-print-directory unit-go rust

# One crate's tests, or the ones a filter names, under the test lock: a plain `cargo test` runs beside a gate without it
# and adds the load that fails the gate. CRATE is required; TEST is a cargo test filter. GATE_WAIT=1 waits in line.
test-one:
	@test -n "$(CRATE)" || { echo "usage: make test-one CRATE=<crate> [TEST=<filter>]" >&2; exit 2; }
	@$(TEST_LOCK) cargo test -p $(CRATE) --all-features --locked $(TEST)

unit-go:
	@$(TEST_LOCK) bash -c 'set -e; for m in agentbus; do (cd $$m && go vet ./... && go test ./...); done'

# The Bash implementation and its Bats suite are gone (0.25.0). The target stays, with nothing to run, because the CI
# workflow still calls it and only the human changes .github/workflows/; remove it together with that step.
unit-bats:
	@echo "unit-bats: nothing to run — the Bash implementation and its Bats suite were removed"

# The Rust workspace (Cargo.toml, crates/; see docs/architecture.md): formatting, clippy with every warning an error,
# the tests and the docs with every warning an error. --locked: Cargo.lock is committed and must match. rustup installs
# the toolchain of rust-toolchain.toml with its components. Each crate's tests are also checked alone, so a crate that builds
# only through the feature unification of the workspace is caught. The tests run in one pool of cargo-nextest (.config/nextest.toml;
# `make tools` installs it) with the agentbus built once, here, and handed over in AGENTBUS_UNDER_TEST; nextest does not
# run doctests, so `cargo test --doc` does.
# Two parts, so that a mistake fails fast: rust-static (fmt, clippy, the compile of every crate's tests, the docs) needs
# no test lock and takes minutes; rust-tests (the tests and the doctests) holds the machine's test lock. `make rust` runs
# both, the static part first.
rust: rust-static rust-tests

rust-static:
	@command -v cargo >/dev/null || { echo "cargo is missing: install rustup (https://rustup.rs)"; exit 1; }
	cargo fmt --all -- --check
	cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
	@for crate in agent-core agent-runtime agent agent-web; do \
		echo "cargo check -p $$crate --tests"; \
		cargo check -p $$crate --tests --all-features --locked || exit 1; \
	done
	RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features --locked

rust-tests:
	@command -v cargo >/dev/null || { echo "cargo is missing: install rustup (https://rustup.rs)"; exit 1; }
	@command -v cargo-nextest >/dev/null || { echo "cargo-nextest is missing: run make tools"; exit 1; }
	@$(TEST_LOCK) bash -c 'set -e; \
		mkdir -p target/tmp; \
		(cd agentbus && go build -o "$(CURDIR)/target/tmp/agentbus-for-tests" .); \
		AGENTBUS_UNDER_TEST="$(CURDIR)/target/tmp/agentbus-for-tests" cargo nextest run --workspace --all-features --locked; \
		cargo test --doc --workspace --all-features --locked'

tools:
	tools/install-linters.sh

# The same checks with short output — one line per step, the failures condensed, full logs in build/gate/
# (tools/gate.sh). Agents use this: long tool output stays in their context and is read again at every later step.
# The gate — what a change must pass, and what `agent gate` runs: the steps of GATE_STEPS, the Rust steps alone. The
# other steps check agentbus (Go), which the rounds of the Rust workspace do not change.
# `make gate-full` runs every step: for a change of agentbus or the tools.
# Fail fast: `make gate` takes no test lock itself. rust-static runs without it, and when it fails the gate stops there
# (tools/gate.sh), so a formatting, clippy or compile mistake fails in minutes and never waits for the lock;
# rust-tests takes the lock for the tests alone.
GATE_STEPS ?= rust-static rust-tests

gate:
	@tools/gate.sh $(GATE_STEPS)

gate-full:
	@$(TEST_LOCK) tools/gate.sh

# CI already runs this target; include the complete Rust gate in that same entry point.
lint: check-generated lint-shell lint-go lint-docs rust

lint-shell:
	@command -v shellcheck >/dev/null || { echo "shellcheck is missing: run make tools"; exit 1; }
	bash -n $(SHELL_SCRIPTS)
	@# Release sourced ASTs between files so small hosts retain full lint coverage.
	@lint_result=0; for script in $(SHELL_SCRIPTS); do \
		shellcheck -S warning "$$script" || lint_result=1; \
	done; exit "$$lint_result"

lint-go:
	@for t in golangci-lint staticcheck; do command -v $$t >/dev/null || { echo "$$t is missing: run make tools"; exit 1; }; done
	@for m in $(GO_MODULES); do \
		echo "== $$m"; \
		(cd $$m && test -z "$$(gofmt -l .)" && golangci-lint run --config $(CURDIR)/.golangci.yml ./... && staticcheck ./...) || exit 1; \
	done

# Every constant, variable, type and struct field has a comment (see AGENTS.md, "Go").
lint-docs:
	cd tools/doccheck && go build -o ../../build/doccheck .
	build/doccheck agentbus/*.go

build:
	cd agentbus && go build -o ../build/agentbus .

# Regenerates agentbus/errors_gen.go from agentbus/errors.json.
generate:
	cd agentbus && go generate ./...

# Fails when errors_gen.go is out of date with errors.json.
check-generated:
	mkdir -p build
	cd tools/errgen && go run . -spec ../../agentbus/errors.json -out ../../build/errors_gen.go
	cmp -s build/errors_gen.go agentbus/errors_gen.go || { echo "agentbus/errors_gen.go is out of date: run make generate"; exit 1; }

# Browser contracts and screenshots; only the host's Node >=22 and chromium, no npm packages.
.PHONY: web-e2e
web-e2e:
	@command -v node >/dev/null || { echo "missing prerequisite: node >= 22" >&2; exit 75; }
	@command -v chromium >/dev/null || { echo "missing prerequisite: chromium" >&2; exit 75; }
	@node -e 'if (Number(process.versions.node.split(".")[0]) < 22) { console.error("missing prerequisite: node >= 22"); process.exitCode = 75; }'
	@$(TEST_LOCK) sh -ec 'cargo build -p agent-web --locked; node tools/web-e2e/e2e.mjs'

# Rootless Podman image for team-agents-daemon and team-agents-web. Runs under the test lock because the build compiles
# the Rust workspace and loads the machine.
IMAGE ?= localhost/team-agents:latest
container-build:
	@command -v podman >/dev/null || { echo "missing prerequisite: podman" >&2; exit 75; }
	@$(TEST_LOCK) podman build -t $(IMAGE) -f Containerfile .
