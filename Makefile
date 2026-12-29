# ---------------------------------------------------------------------------
# Argus — developer Makefile.
#
#   make            show this help
#   make dev        run the node daemon with fast, incremental debug builds
#   make serve      run the HTTP search API (for AI-agent consumers)
#   make build      build the container image (pushed to GHCR with `make push`)
#   make push       build multi-arch and push the image to GitHub Container Registry
#   make run        run the image with ports + data volume mapped
#   make release    optimised release build (LLVM, fat LTO)
#   make kill       stop any running argus-* processes
#   make test       run the workspace test suite
#   make lint       fmt + clippy (deny warnings) — the CI gate
#   make docker     alias for `make build`
#   make up / down  bring the local compose cluster up/down
#   make devnet     two-node local devnet over QUIC; asserts a commit exchange
#
# Dev builds use LLVM on the stable toolchain. If you run a nightly toolchain
# with the Cranelift component installed, `make dev CRANELIFT=1` gives markedly
# faster debug builds for the inner loop. Release always uses LLVM + fat LTO.
# ---------------------------------------------------------------------------

CARGO        ?= cargo
CRANELIFT    ?= 0
API_BIND     ?= 127.0.0.1:8080
WEB_DIR      ?= web
DATA_DIR     ?= ./argus-data
RUST_LOG     ?= info

# Container image. Defaults to GitHub Container Registry; override OWNER/IMAGE
# to publish elsewhere. Ports and volume mirror the Dockerfile (EXPOSE/VOLUME).
REGISTRY     ?= ghcr.io
OWNER        ?= tsiract
IMAGE        ?= $(REGISTRY)/$(OWNER)/argus
TAG          ?= latest
PLATFORMS    ?= linux/amd64,linux/arm64
# P2P transport (QUIC, UDP) and HTTP search API + self-hosted UI (TCP).
P2P_PORT     ?= 4001
API_PORT     ?= 8080
VOLUME       ?= argus-data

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
.PHONY: help dev serve build release push run test lint fmt check kill clean docker up down logs node api devnet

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

release: ## Optimised cargo release build of the whole workspace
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

# --- Containers -------------------------------------------------------------

build: ## Build the container image ($(IMAGE):$(TAG))
	docker build -t $(IMAGE):$(TAG) .

docker: build ## Alias for `build`

push: ## Build multi-arch and push the image to $(IMAGE) (needs: docker login $(REGISTRY))
	docker buildx build --platform $(PLATFORMS) \
		-t $(IMAGE):$(TAG) -t $(IMAGE):latest --push .

run: ## Run the image: map P2P + API ports, mount the $(VOLUME) data volume
	docker run --rm --name argus \
		-p $(P2P_PORT):4001/udp \
		-p $(API_PORT):8080/tcp \
		-v $(VOLUME):/var/lib/argus \
		$(IMAGE):$(TAG)

up: ## Start the local compose cluster (detached)
	docker compose up --build -d

down: ## Stop the local compose cluster
	docker compose down

logs: ## Tail compose logs
	docker compose logs -f

devnet: ## Run the two-node QUIC devnet (asserts a snapshot-commit exchange)
	./scripts/devnet.sh

devnet-validators: ## Run two validator processes; asserts both finalize a quorum commit (vote exchange)
	./scripts/devnet-validators.sh

devnet-query: ## Run a server + requester; asserts a verified query and challenge over QUIC
	./scripts/devnet-query.sh

devnet-slash: ## Run a hoster + validator; asserts the validator slashes the hoster over QUIC
	./scripts/devnet-slash.sh
