# Everyday tasks, the same checks CI runs.

# How long `make fuzz` fuzzes each target, in seconds.
FUZZ_SECONDS ?= 60

FUZZ_TARGETS := open rewrite filters ops draw rasterize font image edit

# The features tested alone, so one that only builds beside another is
# caught.
FEATURES := content standard-fonts edit

.PHONY: all lint test features doc deny msrv wasm fuzz release-checks pre-publish publish

all: lint test features doc

# Formatting and lints, warnings failing; the fuzz targets are a workspace
# of their own.
lint:
	cargo fmt --all --check
	cargo clippy --workspace --all-targets --all-features -- -D warnings
	cargo fmt --manifest-path fuzz/Cargo.toml --check
	cargo clippy --manifest-path fuzz/Cargo.toml --all-targets -- -D warnings

test:
	cargo test --workspace --all-features
	cargo test --manifest-path fuzz/Cargo.toml --lib

# The library with no features, then with each one alone.
features:
	cargo test -p pdfty
	for feature in $(FEATURES); do \
		cargo test -p pdfty --features $$feature || exit 1; \
	done

# The documentation, warnings failing.
doc:
	RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps --lib

# Licenses, sources, duplicate versions and advisories, by deny.toml.
deny:
	cargo deny check

# The oldest Rust the crates promise to build on, read from the workspace
# Cargo.toml.
MSRV := $(shell sed -n 's/^rust-version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)

msrv:
	rustup toolchain install $(MSRV) --profile minimal
	cargo +$(MSRV) check -p pdfty -p pdfty-cli --all-features --locked

wasm:
	rustup target add wasm32-unknown-unknown
	cargo build --target wasm32-unknown-unknown -p pdfty --all-features

# Every fuzz target in turn, on nightly, from the committed seeds, for
# FUZZ_SECONDS each.
fuzz:
	for target in $(FUZZ_TARGETS); do \
		mkdir -p fuzz/corpus/$$target && cp fuzz/seeds/$$target/* fuzz/corpus/$$target/ \
			&& cargo +nightly fuzz run $$target -- \
				-max_total_time=$(FUZZ_SECONDS) -rss_limit_mb=2048 -timeout=10 \
			|| exit 1; \
	done

# The version being released and the page crates.io links to, read from the
# workspace Cargo.toml.
VERSION := $(shell sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
REPOSITORY := $(shell sed -n 's/^repository = "\(.*\)"/\1/p' Cargo.toml | head -n 1)

# What both pre-publish and publish check first: a clean tree, the CLI
# asking for the library's VERSION, no tag for it yet, then every check
# above but the fuzz run.
release-checks:
	@test -z "$$(git status --porcelain)" || \
		{ echo "release: commit or stash the changes first"; exit 1; }
	@grep -qF 'pdfty = { path = "crates/pdfty", version = "=$(VERSION)" }' Cargo.toml || \
		{ echo "release: set pdfty's version = \"=$(VERSION)\" in the workspace Cargo.toml"; exit 1; }
	@! git rev-parse -q --verify "refs/tags/v$(VERSION)" >/dev/null || \
		{ echo "release: tag v$(VERSION) exists; bump the version in Cargo.toml"; exit 1; }
	$(MAKE) all deny msrv wasm

# Everything a release must pass, without uploading: the release checks,
# the files each package holds, and a dry-run publish of both crates.
pre-publish: release-checks
	cargo package -p pdfty -p pdfty-cli --list
	cargo publish -p pdfty -p pdfty-cli --dry-run

# Uploads VERSION of pdfty and then pdfty-cli to crates.io once the release
# checks pass, the repository is public and you confirm, then tags the
# commit and pushes the tag. No dry run first: `cargo publish` packages and
# builds each crate before it uploads. A published version cannot be
# replaced, only yanked. If the upload stops after pdfty, finish with
# `cargo publish -p pdfty-cli`.
publish: release-checks
	@curl -fsSL -o /dev/null "$(REPOSITORY)" || \
		{ echo "publish: $(REPOSITORY) is not public; crates.io would link to nothing"; exit 1; }
	@printf 'Publish pdfty and pdfty-cli %s to crates.io and push tag v%s? [y/N] ' \
		"$(VERSION)" "$(VERSION)"; \
		read answer; \
		case "$$answer" in \
			[yY]|[yY][eE][sS]) ;; \
			*) echo "publish: cancelled"; exit 1 ;; \
		esac
	@cargo publish -p pdfty -p pdfty-cli
	@git tag -a "v$(VERSION)" -m "PDFty $(VERSION)"
	@git push origin "v$(VERSION)"
