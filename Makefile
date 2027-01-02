NAME       := kache
TEST_BINARY_ENV := KACHE_TEST_BINARY
TEST_TARGETS := --lib --tests
HOST       := $(shell rustc -vV | awk '/^host:/ {print $$2}')
TARGET     ?= $(subst -unknown-linux-gnu,-unknown-linux-musl,$(HOST))
TARGET_ENV := $(shell printf '%s' "$(TARGET)" | tr '[:lower:]-' '[:upper:]_')
CARGO_CMD  := $(if $(findstring -linux-musl,$(TARGET)),$(shell command -v musl-cargo 2>/dev/null || printf cargo),cargo)
cargo = $(if $(findstring -linux-musl,$(TARGET)),,$(if $(filter release-static test,$(1)),CARGO_TARGET_$(TARGET_ENV)_LINKER=clang ,)$(if $(filter release-static,$(1)),RUSTFLAGS="-Cpanic=abort")) MUSL_TARGET="$(TARGET)" MUSL_BUILD_MODE="$(1)" $(CARGO_CMD)

# Build directly by default. CI may opt into using a released kache as
# the wrapper; a dogfood RUSTC_WRAPPER anywhere else would wrap kache in
# itself (mutants baselines die that way), so it takes KACHE_SELF_HOST=1
# to keep it.
ifneq ($(KACHE_SELF_HOST),1)
unexport RUSTC_WRAPPER
export PATH := $(shell ./scripts/path-without-cargo-shim.sh)
export CARGO_BUILD_RUSTC_WRAPPER :=
endif

.PHONY: help build test test-shard check test-ci build-ci freight-ci e2e-ci forge-provider-ci cc-oracle-ci test-release release verify-release lint \
  client-crates-check test-resource-guard-check docs-check test-scripts volume-shards-run pr mutants-diff \
  release-bins e2e e2e-run e2e-negative-control e2e-negative-control-run cc-oracle-tools cc-oracle cc-oracle-full cc-oracle-negative-control cc-oracle-shard cc-oracle-shard-run cc-project-zlib cc-project-llvm cc-project-autotools cc-project-meson cc-project-cc-crate cc-gcov-roundtrip cc-bench \
  bench bench-retry bench-trace bench-sccache bench-mbx bench-pr \
  bench-short test-bench-short test-bench-edit-loop bench-contention test-bench-contention \
  perf-gate-local trace-phases bump crates-status \
  crates-bootstrap crates-bootstrap-plan

build:
	$(call cargo,static) build -p $(NAME) --bin kache --bin kache-engine

test:
	$(call cargo,test) test --quiet --no-fail-fast --workspace --lib --tests

# The CI jobs run these goals in the kache-builder image on the mounted checkout.
DOCKER_RUN = docker run --rm --init --platform "$(PLATFORM)" -e CI -e KACHE_TEST_DENY_SKIPS -v "$(CURDIR):/kache" -w /kache

# One shard of the workspace tests; scripts/ci/test-shard.sh partitions them by measured duration.
SHARDS ?= 3
SHARD ?=
test-shard:
	./scripts/ci/test-shard.sh run "$(SHARD)" "$(SHARDS)" env $(call cargo,test) test --quiet --no-fail-fast

TEST_GOAL ?= test
test-ci:
	$(DOCKER_RUN) kache-builder:$(TARGET) make $(TEST_GOAL) TARGET=$(TARGET) SHARD=$(SHARD) SHARDS=$(SHARDS)

# The glibc job uses Cargo. Consumers run the binaries without rebuilding.
build-ci:
	$(DOCKER_RUN) kache-builder:$(TARGET) make release-bins TARGET=$(TARGET)

# The musl job uses Freight. Dispatch also compares plans with Cargo.
FREIGHT_STEP ?= build
freight-ci:
	$(DOCKER_RUN) kache-builder:$(TARGET) ./scripts/ci/freight.sh $(FREIGHT_STEP)

E2E_GOALS ?= e2e e2e-negative-control
e2e-ci:
	$(DOCKER_RUN) -e TMPDIR=/kache/tmp -e KACHE_E2E_SKIP_HARDLINK_CHECK=1 kache-builder:$(TARGET) \
	  sh -ec 'mkdir -p /kache/tmp && make $(E2E_GOALS)'

# Kache as the artifact provider of the installed Forge. Freight's bootstrap supplies XSH, as in freight-ci. Forge loads
# only a plugin that root or its own user owns, so the container takes a copy.
forge-provider-ci:
	$(DOCKER_RUN) -v "$$(dirname "$$(dirname "$$(command -v forge)")"):/mnt/forge:ro" -e RUNNER_TEMP=/kache/.work/freight-runtime \
	  kache-builder:$(TARGET) sh -ec 'cp -R /mnt/forge /opt/forge; exec sh .work/freight/bootstrap/buildlib-tasks \
	  scripts/ci/forge_provider.xsh --forge /opt/forge --kache /kache/target/release/kache --work /kache/tmp/forge-provider'

test-release:
	@test -x "target/$(TARGET)/dist/$(NAME)"
	$(TEST_BINARY_ENV)="$(CURDIR)/target/$(TARGET)/dist/$(NAME)" \
	$(call cargo,test) test --quiet --no-fail-fast --release $(TEST_TARGETS)

release:
	$(call cargo,release-static) clean -p $(NAME) --profile dist --target $(TARGET)
	$(call cargo,release-static) build --profile dist -p $(NAME) --bin kache --bin kache-engine \
	  -Z build-std=std \
	  -Z build-std-features= \
	  --target $(TARGET)

verify-release:
	@for bin in $(NAME) $(NAME)-engine; do \
		path="target/$(TARGET)/dist/$$bin"; \
		test -f "$$path" || { echo "$$path is missing"; exit 1; }; \
		if echo "$(TARGET)" | grep -q -- '-linux-musl$$'; then \
			command -v readelf >/dev/null || { echo 'readelf is required for release verification'; exit 1; }; \
			file "$$path" | grep -Eq 'static-pie linked|statically linked' || { echo "$$path is not statically linked"; exit 1; }; \
			file "$$path" | grep -q 'stripped' || { echo "$$path is not stripped"; exit 1; }; \
			! readelf -l "$$path" | grep -q INTERP || { echo "$$path has a dynamic ELF interpreter"; exit 1; }; \
			! readelf -d "$$path" | grep -q NEEDED || { echo "$$path has dynamic dependencies"; exit 1; }; \
		else \
			echo "Skipping ELF checks for $$path on $(TARGET)"; \
		fi; \
	done

lint:
	CARGO_BUILD_WARNINGS=deny cargo check --workspace --all-targets

help:
	@echo "build                    build the dev binaries"
	@echo "test                     run the workspace tests"
	@echo "test-shard SHARD=1 [SHARDS=3]  one duration-balanced shard of the workspace tests (CI)"
	@echo "check                    the pre-PR gate: lint + client crates + resource guard + docs + script tests + tests"
	@echo "docs-check               validate the user documentation pages and the command reference"
	@echo "test-scripts             tests of the scripts, the bench harness, the builder-image modes, the CI gates and the mutants config"
	@echo "volume-shards-run        compiler routing and shard inspection on volume shards, against target/release"
	@echo "pr [BASE=origin/main]    check plus changed-lines mutation testing against BASE"
	@echo "release-bins             build the release kache, kache-engine and kache-e2e binaries the e2e and oracle goals run"
	@echo "e2e                      fixture scenarios cold/warm/noop through the e2e harness (e2e-run skips the build)"
	@echo "e2e-negative-control     the e2e corpus with the cache disabled; cache-dependent fixtures must fail (e2e-negative-control-run skips the build)"
	@echo "cc-oracle [CASE=] [TOOLCHAINS=cc] [PROFILES=]  C/C++ raw/ccache/kache differential, blocking cohort"
	@echo "cc-oracle-full           every C/C++ oracle case, including open gaps"
	@echo "cc-oracle-negative-control  each injected oracle fault must be detected"
	@echo "cc-oracle-shard CC_ORACLE_SHARD_BASE=1 CC_ORACLE_SHARD_CONTROLS=\"...\" CC_ORACLE_JOBS=4  the cohort and chosen controls as concurrent lanes (CI shard; cc-oracle-shard-run skips the build)"
	@echo "cc-project-zlib [TOOLCHAINS=cc]  pinned zlib raw vs kache per toolchain: identical objects, warm compiles nothing"
	@echo "cc-project-autotools [TOOLCHAINS=cc]  Autotools/libtool fixture: raw, cold/warm, edit/revert, relocation; prefix and PATH shims"
	@echo "cc-project-meson [TOOLCHAINS=cc] [GLUON_BIN=]  Meson/Ninja launcher: raw, cold/warm, edit/revert, relocation"
	@echo "cc-project-cc-crate [TOOLCHAINS=cc]  cc-rs C/C++: raw, cold/warm, edit/revert, relocation"
	@echo "cc-project-llvm [TOOLCHAINS=cc]  pinned LLVM subset raw vs kache per toolchain: identical objects, warm compiles nothing"
	@echo "cc-gcov-roundtrip [TOOLCHAINS=cc] [GCOV=]  kache-restored coverage objects report like raw ones"
	@echo "cc-bench [TOOLCHAINS=cc] [BENCH_ARGS=]  raw/ccache/kache timing under the locked protocol (validates first)"
	@echo "bench [PROFILE=] [ARGS=] list bench profiles, or cold/warm a profile (ARGS passes through)"
	@echo "bench-retry/-trace/-sccache/-mbx  bench variants; PROFILE selects, ARGS passes through"
	@echo "bench-pr                 one Kache side of hk, eza and aube"
	@echo "bench-short PROJECT= [SAMPLES=6] [ARGS=]  isolated builds, contention optional"
	@echo "bench-contention [ARGS=] six overlapping Cargo jobs on Linux"
	@echo "perf-gate-local [ARGS=]  HEAD against its merge base with the gate verdict"
	@echo "trace-phases DIR= [ARGS=] roll up phase traces"
	@echo "bump VERSION=             bump the workspace version everywhere"
	@echo "crates-status/-bootstrap/-bootstrap-plan  crates.io publish helpers"

# What a PR must survive before opening: the warnings gate, the client-only
# dependency graph (feature unification must not hide a dependency), the
# resource-guard self-check, the documentation checks, the script tests, and
# the full workspace tests.
check: lint client-crates-check test-resource-guard-check docs-check test-scripts test

# Check the client-only dependency graph separately so feature unification
# cannot hide a dependency.
client-crates-check:
	cargo check --locked -p kache-client -p kache-config -p kache-protocol -p kache-ipc
	cargo test --locked -p kache-ipc

# Verify both the raised-limit and bounded-thread fallback paths without
# changing the invoking shell's resource limits.
test-resource-guard-check:
	./scripts/test-with-test-resources.sh

docs-check:
	./scripts/check-docs.sh

test-scripts: test-bench-short test-bench-edit-loop test-bench-contention
	python3 scripts/test-crates-io.py
	python3 scripts/test-mutation-diff.py
	python3 scripts/test-version-consistency.py
	./scripts/ci/test-musl-modes.sh
	./scripts/ci/test-gates.sh
	./scripts/ci/test-ci-jobs.sh
	./scripts/ci/test-table.sh
	./scripts/ci/test-image.sh
	./scripts/check-mutants-config.sh
	./scripts/test-path-without-cargo-shim.sh

volume-shards-run:
	python3 scripts/volume-shards-check.py ./target/release/kache --plain

# Changed-line mutation testing after `check`. No workflow runs it. Docs-only diffs skip mutants.
# BASE is the merge base, default `origin/main`.
BASE ?= origin/main
pr: check
	mkdir -p tmp/mutants
	python3 scripts/mutation-diff.py "$$(git merge-base "$(BASE)" HEAD)" HEAD > tmp/mutants/pr.diff
	if [ ! -s tmp/mutants/pr.diff ]; then \
	  echo "no Rust diff against $(BASE); skipping mutants-diff"; \
	else \
	  $(MAKE) mutants-diff DIFF=tmp/mutants/pr.diff; \
	fi

# Mutation-test changed Rust lines. DIFF must describe the current working
# tree. Install the pinned tool with:
# cargo install --locked cargo-mutants --version 27.1.0
mutants-diff:
	$(if $(DIFF),,$(error DIFF is required))
	./scripts/with-test-resources.sh cargo mutants --workspace --all-features --in-diff "$(DIFF)" --exclude 'crates/kache-core/**' --exclude 'crates/kache-proofs/**' --baseline run --timeout 300 --build-timeout 600 --output tmp/mutants/diff $(ARGS)

# The release binaries the e2e harness and the C/C++ oracle run: kache, kache-engine and the kache-e2e bins.
release-bins:
	cargo build --release -p kache
	cargo build --release -p kache-e2e

# Run the end-to-end harness against every e2e scenario in scenarios/.
# Builds kache + harness in release mode, drives each fixture through
# cold → warm → noop. Writes tmp/e2e/results.json. e2e-run only runs
# binaries that release-bins already built.
e2e: release-bins e2e-run

e2e-run:
	./target/release/kache-scenario \
	  --kache ./target/release/kache \
	  --scenarios ./scenarios \
	  --select suite:e2e \
	  --select tier:gate \
	  --deny-missing-tools \
	  --out tmp/e2e/results.json

# The same corpus with KACHE_DISABLED=1: every fixture not marked
# negative_control_exempt must fail, or its cache assertions are vacuous.
e2e-negative-control: release-bins e2e-negative-control-run

e2e-negative-control-run:
	./target/release/kache-scenario \
	  --kache ./target/release/kache \
	  --scenarios ./scenarios \
	  --select suite:e2e \
	  --select tier:gate \
	  --deny-missing-tools \
	  --negative-control \
	  --out tmp/e2e/negative-control.json

# C/C++ differential oracle (docs/roadmap.md, CCP-01). Each case
# runs through the raw compiler, the pinned ccache, and kache; reports land
# in .work/tmp/cc-oracle/<run-id>/. TOOLCHAINS names C drivers on PATH
# (cc, gcc, clang, gcc-15, ...); CASE and PROFILES narrow the selection.
TOOLCHAINS ?= cc
CASE ?=
PROFILES ?=
CC_ORACLE_CCACHE_DIR ?= .work/tmp/ccache
CC_ORACLE_OUT ?= .work/tmp/cc-oracle
CC_ORACLE_CONTROLS := stale-output omit-sidecar disabled-invalidation cache-disabled reference-failure wrong-effective-args
CC_ORACLE_CONTROL_JOBS ?= 4
CC_ORACLE_JOBS ?= 1
CC_ORACLE_SHARD_BASE ?= 0
CC_ORACLE_SHARD_CONTROLS ?=
cc_oracle_run = ./target/release/kache-cc-oracle --kache ./target/release/kache --ccache "$$ccache" --out $(CC_ORACLE_OUT) \
  $(foreach t,$(TOOLCHAINS),--toolchain $(t)) $(foreach c,$(CASE),--case $(c)) \
  $(foreach p,$(PROFILES),--profile $(p))
cc_oracle = ccache="$$(./scripts/fetch-ccache.sh $(CC_ORACLE_CCACHE_DIR) ./target/release/kache-cc-oracle)" && \
  $(cc_oracle_run)
# Arguments: 1 runs the blocking cohort, the negative controls to run, concurrent lanes.
cc_oracle_lanes = ccache="$$(./scripts/fetch-ccache.sh $(CC_ORACLE_CCACHE_DIR) ./target/release/kache-cc-oracle)" && \
  ORACLE=./target/release/kache-cc-oracle KACHE=./target/release/kache CCACHE="$$ccache" OUT=$(CC_ORACLE_OUT) \
  TOOLCHAINS="$(TOOLCHAINS)" CASES="$(CASE)" PROFILES="$(PROFILES)" BASE=$(1) CONTROLS="$(2)" JOBS=$(3) \
  ./scripts/cc-oracle-lanes.sh

cc-oracle-tools:
	cargo build --release -p kache
	cargo build --release -p kache-e2e --bin kache-cc-oracle

cc-oracle: cc-oracle-tools
	$(call cc_oracle_lanes,1,,$(CC_ORACLE_JOBS))

cc-oracle-full: cc-oracle-tools
	$(cc_oracle) --full

# CCP-07: the pinned zlib built raw and through kache (transparent profile);
# objects must match byte for byte and the warm build must compile nothing.
cc-project-zlib: cc-oracle-tools
	@for tc in $(TOOLCHAINS); do \
	  echo "== cc-project-zlib $$tc"; \
	  ./scripts/cc-project-zlib.sh ./target/release/kache .work/tmp/cc-project-zlib $$tc || exit 1; \
	done

cc-project-autotools: cc-oracle-tools
	python3 ./scripts/cc-project-autotools.py ./target/release/kache .work/tmp/cc-project-autotools $(TOOLCHAINS)

GLUON_BIN ?= $(HOME)/d/gluon/target/dist

cc-project-meson: cc-oracle-tools
	python3 ./scripts/cc-project-meson.py ./target/release/kache .work/tmp/cc-project-meson $(GLUON_BIN) $(TOOLCHAINS)

cc-project-cc-crate: cc-oracle-tools
	python3 ./scripts/cc-project-cc-crate.py ./target/release/kache .work/tmp/cc-project-cc-crate $(TOOLCHAINS)

cc-project-llvm: cc-oracle-tools
	@for tc in $(TOOLCHAINS); do \
	  echo "== cc-project-llvm $$tc"; \
	  ./scripts/cc-project-llvm.sh ./target/release/kache .work/tmp/cc-project-llvm $$tc || exit 1; \
	done

cc-gcov-roundtrip: cc-oracle-tools
	@for tc in $(TOOLCHAINS); do \
	  echo "== cc-gcov-roundtrip $$tc"; \
	  ./scripts/cc-gcov-roundtrip.sh ./target/release/kache .work/tmp/cc-gcov-roundtrip $$tc || exit 1; \
	done

CC_BENCH_OUT ?= .work/tmp/cc-bench
BENCH_ARGS ?=
cc-bench: cc-oracle-tools
	cargo build --release -p kache-e2e --bin kache-cc-bench
	ccache="$$(./scripts/fetch-ccache.sh $(CC_ORACLE_CCACHE_DIR) ./target/release/kache-cc-oracle)" && \
	  ./scripts/cc-bench.sh ./target/release/kache-cc-bench ./target/release/kache "$$ccache" $(CC_BENCH_OUT) "$(TOOLCHAINS)" $(BENCH_ARGS)

cc-oracle-negative-control: cc-oracle-tools
	$(call cc_oracle_lanes,0,$(CC_ORACLE_CONTROLS),$(CC_ORACLE_CONTROL_JOBS))

# The cohort when CC_ORACLE_SHARD_BASE=1 and the controls in CC_ORACLE_SHARD_CONTROLS,
# as concurrent lanes: one CI shard of the oracle.
cc-oracle-shard: cc-oracle-tools cc-oracle-shard-run

# The shard without building: kache, kache-engine and kache-cc-oracle must already be in target/release.
cc-oracle-shard-run:
	$(call cc_oracle_lanes,$(CC_ORACLE_SHARD_BASE),$(CC_ORACLE_SHARD_CONTROLS),$(CC_ORACLE_JOBS))

CC_ORACLE_SHARD_GOAL ?= cc-oracle-shard
cc-oracle-ci:
	$(DOCKER_RUN) kache-builder:$(TARGET) make $(CC_ORACLE_SHARD_GOAL) TOOLCHAINS="$(TOOLCHAINS)" CC_ORACLE_JOBS=4 \
	  CC_ORACLE_SHARD_BASE="$(CC_ORACLE_SHARD_BASE)" CC_ORACLE_SHARD_CONTROLS="$(CC_ORACLE_SHARD_CONTROLS)"

# Bench a scenario twice against one shared kache cache — cold, then warm —
# and report wall-clock, speedup, hit rate and a verdict. Omit PROFILE to
# list profiles; PROFILE is a name filter (firefox matches bench-firefox).
# Extra flags pass through ARGS, e.g. ARGS="--skip-clone".
PROFILE ?=
ARGS ?=
bench:
	@if [ -z "$(PROFILE)" ]; then \
	  cargo build -q --release -p kache-e2e --bin kache-scenario; \
	  ./target/release/kache-scenario --list --select suite:bench --select backend:kache; \
	else \
	  cargo build --release -p kache; \
	  cargo build --release -p kache-e2e --bin kache-scenario; \
	  ./target/release/kache-scenario --kache ./target/release/kache --select suite:bench --select backend:kache --profile "$(PROFILE)" $(ARGS); \
	fi

# Retry the warm phase only from the previous run's cold-state snapshot.
bench-retry:
	@if [ -z "$(PROFILE)" ]; then \
	  cargo build -q --release -p kache-e2e --bin kache-scenario; \
	  ./target/release/kache-scenario --list --select suite:bench --select backend:kache; \
	else \
	  cargo build --release -p kache; \
	  cargo build --release -p kache-e2e --bin kache-scenario; \
	  ./target/release/kache-scenario --kache ./target/release/kache --select suite:bench --select backend:kache --profile "$(PROFILE)" --retry $(ARGS); \
	fi

# Full bench with cache-key tracing in both phases, then a per-crate
# cold/warm key-divergence diff.
bench-trace:
	@if [ -z "$(PROFILE)" ]; then \
	  cargo build -q --release -p kache-e2e --bin kache-scenario; \
	  ./target/release/kache-scenario --list --select suite:bench --select backend:kache; \
	else \
	  cargo build --release -p kache; \
	  cargo build --release -p kache-e2e --bin kache-scenario; \
	  ./target/release/kache-scenario --kache ./target/release/kache --select suite:bench --select backend:kache --profile "$(PROFILE)" --trace-keys $(ARGS); \
	fi

# Same cold/warm clone benchmark with sccache as the compiler cache.
bench-sccache:
	@if [ -z "$(PROFILE)" ]; then \
	  cargo build -q --release -p kache-e2e --bin kache-scenario; \
	  ./target/release/kache-scenario --list --cache-backend sccache --select suite:bench --select backend:sccache; \
	else \
	  cargo build --release -p kache-e2e --bin kache-scenario; \
	  ./target/release/kache-scenario --cache-backend sccache --select suite:bench --select backend:sccache --profile "$(PROFILE)" $(ARGS); \
	fi

# Same shape through mbx (`mbx` on PATH).
bench-mbx:
	@if [ -z "$(PROFILE)" ]; then \
	  cargo build -q --release -p kache-e2e --bin kache-scenario; \
	  ./target/release/kache-scenario --list --cache-backend mbx --select suite:bench --select backend:mbx; \
	else \
	  cargo build --release -p kache-e2e --bin kache-scenario; \
	  ./target/release/kache-scenario --cache-backend mbx --select suite:bench --select backend:mbx --profile "$(PROFILE)" $(ARGS); \
	fi

# One Kache side of the PR subjects; use a separate checkout for each version.
bench-pr:
	$(MAKE) bench PROFILE=hk ARGS="--warm-same-tree"
	$(MAKE) bench PROFILE=eza ARGS="--warm-same-tree"
	$(MAKE) bench PROFILE=aube ARGS="--warm-same-tree"

# Run isolated builds (2 cold / 6 warm) and contention (2 cold / 6 warm).
# Add --mbx/--sccache via ARGS to measure those tools as well.
SAMPLES ?= 6
bench-short:
	$(if $(PROJECT),,$(error PROJECT is required))
	cargo build --release -p kache -p kache-e2e --bin kache --bin kache-engine --bin kache-scenario
	python3 scripts/bench-short.py --project "$(PROJECT)" --samples "$(SAMPLES)" \
	  --engine target/release/kache-scenario --kache target/release/kache \
	  --output "tmp/bench/bench-$(PROJECT)" $(ARGS)

# Validate sample isolation, result admission and paired comparisons.
test-bench-short:
	@python3 -m unittest discover -s scripts/bench/tests -t scripts

test-bench-edit-loop:
	@python3 -m unittest scripts/bench/tests/test_edit_loop.py

# Run six overlapping Cargo jobs on Linux; pass --output with a fresh directory.
bench-contention:
	cargo build --release -p kache
	python3 scripts/bench-contention.py --arm kache=./target/release/kache,1 $(ARGS)

test-bench-contention:
	python3 scripts/test-bench-contention.py

# Measure HEAD against its merge base the way the perf gate does, without a PR.
perf-gate-local:
	python3 scripts/perf-gate-local.py $(ARGS)

# Roll up a build's phase traces: self time per phase, summed over processes.
trace-phases:
	$(if $(DIR),,$(error DIR is required))
	python3 scripts/trace-phases.py "$(DIR)" $(ARGS)

# Bump the workspace version everywhere in one shot via `cargo set-version`
# (NOT a broad `cargo update`, so pinned git dependencies stay valid).
# Use a DOTTED-numeric prerelease (`-rc.4`, not `-rc4`): crates.io is
# permanent and semver orders the no-dot form lexically.
bump:
	$(if $(VERSION),,$(error VERSION is required))
	set -euo pipefail; \
	case "$(VERSION)" in \
	  *-rc[0-9]*|*-alpha[0-9]*|*-beta[0-9]*) \
	    echo "use a dotted prerelease (e.g. 0.5.0-rc.4), not the no-dot form" >&2; \
	    exit 1 ;; \
	esac; \
	if ! command -v cargo-set-version >/dev/null 2>&1; then \
	  echo "cargo-edit (cargo set-version) not found — installing it…"; \
	  if command -v cargo-binstall >/dev/null 2>&1; then \
	    cargo binstall -y cargo-edit; \
	  else \
	    cargo install cargo-edit; \
	  fi; \
	fi; \
	cargo set-version --workspace $(VERSION); \
	cargo check --workspace; \
	./scripts/check-version-consistency.sh; \
	echo "Bumped to $(VERSION). Commit + open a PR; green main releases the merge commit."

# Compare publishable workspace crates to crates.io.
crates-status:
	python3 scripts/crates-io.py status $(ARGS)

# One-time first publish, then Trusted Publishing setup. Preview with
# `make crates-bootstrap-plan`.
crates-bootstrap:
	python3 scripts/crates-io.py bootstrap $(ARGS)

crates-bootstrap-plan:
	python3 scripts/crates-io.py bootstrap --dry-run

.PHONY: clean
clean:
	@if test -L ./target || { test -e ./target && ! test -d ./target; }; then \
	  printf '%s\n' 'make clean: ./target must be a local build directory' >&2; exit 1; \
	fi
	rm -rf -- ./target
