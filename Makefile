# Run via mise so the pinned toolchain is on PATH, e.g. `mise exec -- make check`.
CARGO ?= cargo
IMAGE ?= us-central1-docker.pkg.dev/projects-413401/stridelabs/parcel
TAG ?= dev
# The compose Postgres's test database (tests/common/mod.rs's default).
TEST_DATABASE_URL ?= postgres://postgres:localdev@localhost:5439/parcel_test

.DEFAULT_GOAL := help

# ---- infra ---------------------------------------------------------------

.PHONY: up
up:  ## Start Postgres + the GCS emulator (required before test/functional)
	docker compose up -d

.PHONY: down
down:  ## Stop local infrastructure
	docker compose down

# ---- build / run -----------------------------------------------------------

.PHONY: build
build:  ## Build the server and CLI (debug)
	$(CARGO) build --workspace

.PHONY: serve
serve:  ## Run the server with .env (prox runs this as `backend`)
	$(CARGO) run -p parcel-server -- serve

.PHONY: openapi
openapi:  ## Regenerate the committed OpenAPI document
	$(CARGO) run -q -p parcel-server -- openapi > crates/parcel-server/openapi.json

.PHONY: install-cli
install-cli:  ## Install the parcel CLI from source into ~/.cargo/bin
	$(CARGO) install --locked --path crates/parcel-cli

# ---- quality ---------------------------------------------------------------

.PHONY: check
check: fmt-check lint test smoke-test spectral functional frontend-check  ## Everything CI runs

.PHONY: fmt
fmt:  ## Format Rust code
	$(CARGO) fmt --all

.PHONY: fmt-check
fmt-check:
	$(CARGO) fmt --all -- --check

.PHONY: lint
lint:  ## Clippy (default + production features), cargo deny, the crypto guard, the smoke kit's pin
	$(CARGO) clippy --workspace --all-targets --all-features -- -D warnings
	$(CARGO) clippy -p parcel-server --no-default-features -- -D warnings
	$(CARGO) deny --locked check
	CARGO="$(CARGO)" scripts/crypto-guard.sh
	python3 scripts/slsmoke.py pin-check

.PHONY: test
test:  ## Rust unit + integration tests (REQUIRES `make up`; fails loudly, never skips)
	$(CARGO) test --workspace
	@# Again with DATABASE_URL set: test pools must keep their own search_path.
	@# Quoted (a URL holds `&`), and not echoed (it may hold a password).
	@echo "$(CARGO) test (DATABASE_URL=<TEST_DATABASE_URL>) … test_pools_keep_their_own_search_path"
	@DATABASE_URL='$(TEST_DATABASE_URL)' $(CARGO) test -p parcel-server --test migrations test_pools_keep_their_own_search_path

.PHONY: smoke-test
smoke-test:  ## The deploy script's and the post-deploy smoke's tests, against fakes
	python3 -m unittest scripts/deploy_test.py
	python3 -m unittest scripts/smoke_test.py

.PHONY: spectral
spectral:  ## Lint the committed OpenAPI document
	bunx @stoplight/spectral-cli@6.17.1 lint crates/parcel-server/openapi.json --fail-severity=warn

.PHONY: functional
functional:  ## Python functional suite against the real binaries (REQUIRES `make up`)
	uv run --group test pytest tests/functional

.PHONY: frontend-check
frontend-check:  ## Frontend lint, typecheck, unit tests and build
	cd frontend && bun install --frozen-lockfile && bun run lint && bunx tsc -b && bun test && bun run build

.PHONY: e2e
e2e:  ## Playwright e2e (needs the dev-auth stack: see frontend/README.md)
	cd frontend && bun run e2e

# ---- release ---------------------------------------------------------------

.PHONY: image
image:  ## Build the production image
	@t=$$(git rev-parse -q --verify "refs/tags/$(TAG)^{commit}" 2>/dev/null) || true; \
	if [ -n "$$t" ] && [ "$$t" != "$$(git rev-parse HEAD)" ]; then \
		echo "tag $(TAG) is at $$t, not HEAD: check out the tag before building its image" >&2; exit 1; fi
	docker build --build-arg PARCEL_VERSION=$(TAG) --build-arg PARCEL_COMMIT=$$(git rev-parse HEAD) -t $(IMAGE):$(TAG) .

.PHONY: image-push
image-push: image  ## Build and push the production image (TAG=vYYYY.MM.DD)
	docker push $(IMAGE):$(TAG)

.PHONY: help
help:  ## Show this help
	@grep -E '^[a-zA-Z_-]+:.*?## .*$$' $(MAKEFILE_LIST) \
		| awk 'BEGIN {FS = ":.*?## "}; {printf "  \033[36m%-16s\033[0m %s\n", $$1, $$2}'
