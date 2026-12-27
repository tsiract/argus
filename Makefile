# ---------------------------------------------------------------------------
# Argus — developer Makefile.
#
#   make            show this help
#   make dev        run the node daemon with fast, incremental debug builds
#   make serve      run the HTTP search API (for AI-agent consumers)
#   make build      optimised release build (LLVM, fat LTO)
#   make kill       stop any running argus-* processes
#   make test       run the workspace test suite
#   make lint       fmt + clippy (deny warnings) — the CI gate
#   make docker     build the container image
#   make up / down  bring the local compose cluster up/down
#
# Dev builds use LLVM on the stable toolchain. If you run a nightly toolchain
# with the Cranelift component installed, `make dev CRANELIFT=1` gives markedly
# faster debug builds for the inner loop. Release always uses LLVM + fat LTO.
# ---------------------------------------------------------------------------

CARGO        ?= cargo
CRANELIFT    ?= 0
IMAGE        ?= argus:local
API_BIND     ?= 127.0.0.1:8080
WEB_DIR      ?= web
DATA_DIR     ?= ./argus-data
RUST_LOG     ?= info

# Cranelift is a nightly-only codegen backend and is not available on our pinned
# stable toolchain, so `dev` defaults to LLVM. On a nightly toolchain with
# `rustup component add rustc-codegen-cranelift-preview`, run `make dev
# CRANELIFT=1` for markedly faster debug builds (useful for the dev inner loop;
# never for release, where LLVM + fat LTO is required).
ifeq ($(CRANELIFT),1)
DEV_RUSTFLAGS := -Zcodegen-backend=cranelift
else
DEV_RUSTFLAGS :=
endif

.DEFAULT_GOAL := help
.PHONY: help dev serve build release test lint fmt check kill clean docker up down logs node api

help: ## Show this help
	@grep -E '^[a-zA-Z_-]+:.*?## .*$$' $(MAKEFILE_LIST) | \
		awk 'BEGIN {FS = ":.*?## "}; {printf "  \033[36m%-12s\033[0m %s\n", $$1, $$2}'

dev: ## Run the node daemon (fast incremental build; CRANELIFT=1 for nightly)
	RUST_LOG=$(RUST_LOG) RUSTFLAGS="$(DEV_RUSTFLAGS)" \
		$(CARGO) run -p argus-node -- --data-dir $(DATA_DIR) --api-bind $(API_BIND)

serve: ## Run the self-hosted search engine (UI at http://$(API_BIND))
	RUST_LOG=$(RUST_LOG) $(CARGO) run -p argus-api -- --bind $(API_BIND) --web-dir $(WEB_DIR)

node: ## Alias for `dev`
	@$(MAKE) dev

api: ## Alias for `serve`
	@$(MAKE) serve

build release: ## Optimised release build of the whole workspace
	$(CARGO) build --release --workspace

test: ## Run the workspace test suite
	$(CARGO) test --workspace

lint: ## Format check + clippy with warnings denied (CI gate)
	$(CARGO) fmt --all --check
	$(CARGO) clippy --workspace --all-targets -- -D warnings

fmt: ## Apply rustfmt
	$(CARGO) fmt --all

check: ## Fast type-check (no codegen)
	$(CARGO) check --workspace --all-targets

kill: ## Stop any running argus-* processes
	@pkill -f 'argus-node' 2>/dev/null && echo "stopped argus-node" || echo "no argus-node running"
	@pkill -f 'argus-api'  2>/dev/null && echo "stopped argus-api"  || echo "no argus-api running"

clean: ## Remove build artifacts and local node data
	$(CARGO) clean
	rm -rf $(DATA_DIR)

docker: ## Build the container image
	docker build -t $(IMAGE) .

up: ## Start the local compose cluster (detached)
	docker compose up --build -d

down: ## Stop the local compose cluster
	docker compose down

logs: ## Tail compose logs
	docker compose logs -f
