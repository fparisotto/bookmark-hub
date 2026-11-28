# AGENTS.md

Rust workspace (`server`, `cli`, `spa`, `shared`). Nix flake provides the toolchain and is what CI uses; `use flake` is wired via `.envrc`/direnv.

## Commands
- `just build` — builds `server`, `cli`, and `spa` (the latter with `--target wasm32-unknown-unknown`; the WASM target must be installed).
- `just clippy` — workspace clippy with `--locked` per package. CI runs `nix develop .# --command just clippy` and treats warnings as errors (`--deny warnings` in flake checks). Fix clippy before pushing.
- `cargo fmt --all` — formatting; `.rustfmt.toml` uses unstable options (`imports_granularity = "Module"`, `group_imports`, `edition = "2024"`), so **nightly rustfmt is required**. The Nix devShell puts nightly `rustfmt` on PATH; outside Nix, install it manually or stable rustfmt will silently skip those rules.
- `just run-server` — runs the API against a local Postgres (`localhost:5432`, user/db `main`/`main`) and Ollama at `localhost:11434`. Hardcoded dev creds; override via env vars (`PG_*`, `HMAC_KEY`, `LLM_*`) if needed.
- `just run-spa` — `trunk serve` on `:8080`; `spa/Trunk.toml` proxies `/api/v1/` and `/static/` to `localhost:3000`, so run the server first.
- `just run-cli -- …` — CLI; `login` is required before other commands.

## Testing
- Integration tests live in `server/tests/integration_db_<area>.rs` and are **feature-gated**: they compile only with `--features integration-tests` and `#![cfg(feature = "integration-tests")]` at the top of each file.
- Run them with `just test-integration` (builds first). **Must use `--test-threads=1`** — already set in the justfile; do not parallelize.
- Tests spin up Postgres via `testcontainers` (see `server/tests/common/`), so **Docker is required** but no manual DB setup. Tests create a unique DB per run.
- `test.hurl` / `bootstrap.hurl` are Hurl smoke tests against a **running** server. `hurl --verbose --test test.hurl`.
- CI: `nix flake check -L .#` (build + clippy + fmt) plus a separate `integration-tests` job running the gated cargo test command.

## MCP server
- Mounted at `POST /mcp`; Streamable HTTP transport, protocol version `2025-11-25`.
- Auth is the same `Bearer <jwt>` used by the REST API (decoded with `AppContext.config.hmac_key`); the resulting `Claim` and `AppContext` are read from request extensions in each tool handler via `auth_ctx`.
- Tools (see `server/src/mcp/server.rs`): `list_bookmarks`, `get_bookmark`, `create_bookmark`, `delete_bookmark`, `list_tags`, `get_bookmarks_by_tag`, `set_tags`, `append_tags`, `search_bookmarks`, `semantic_search`, `read_bookmark`, `list_tasks`.
- `semantic_search` requires an LLM provider; the others work without AI configured.
- The tool functions and their `JsonSchema` params live in `server/src/tools/`; the MCP handlers are thin wrappers. `tools::harness_tools` lists the read-only subset for the chat harness, plus `web_search` (`SEARXNG_URL`) and `web_fetch` (`CRAWL4AI_URL`) when their service URL is set. The web tools (`server/src/tools/web.rs`) are not in MCP. A tool that is not enabled is in no model request and in no system prompt; never register a tool that answers "not enabled".
- `Claim` was made `Clone` so it can be stashed in request extensions by the auth middleware.
- Session management is `LocalSessionManager`: MCP sessions live in memory and a restart drops them.

## Architecture notes
- `server`: Axum API + background daemons. DB layer in `server/src/db/`, handlers in `server/src/endpoints/`. Uses `deadpool-postgres`, `pgvector`, `rig-core` for LLM providers, `headless_chrome`/Browserless for content extraction.
- `spa`: Yew WASM app built with Trunk; output goes to `spa/dist`, which the server serves from the path in `SPA_DIST` at **compile time** (the flake sets it; the devShell uses `spa/dist`). Paths that are not files get `index.html`.
- `shared`: types shared between crates; depend on it via `path = "../shared"`.
- SQL migrations are numbered files in `server/schema/` (currently `1_*` through `12_*`). Add new ones with the next sequential prefix; do not edit applied migrations.
- `chat`: the chat harness (`server/src/chat/`). `harness.rs` is the tool-calling loop, `history.rs` converts between `rig` messages and `chat_message` rows, and `endpoints/chat.rs` is the REST API under `/api/v1/chat`. A turn runs in a spawned task; the client polls `GET /chat/sessions/{id}/messages?after={seq}`. The loop sends each assistant message back exactly as the provider returned it (`chat_message.raw`), because reasoning models refuse a history without their reasoning data.
- AI features (tagging, summarization, embeddings, chat) are **disabled unless `LLM_TEXT_MODEL` is set**. Provider is `ollama` by default; cloud providers need their respective `*_API_KEY`. See README for the full env matrix.
- `mcp`: optional MCP server (`server/src/mcp/`) exposed at `POST /mcp` via the rmcp Streamable HTTP transport (`rmcp` crate). Reuses the REST `Claim` JWT for bearer auth (`mcp::mcp_bearer_auth`) and the same `AppContext` for DB access. Tool handlers live in `server/src/mcp/server.rs` (`#[tool_router]` impl) and call the functions in `server/src/tools/`. Mounted in `main.rs` via `.merge(mcp::router())`.

## Conventions
- Conventional Commit prefixes (`fix:`, `chore:`, `feat:` …) with imperative summaries.
- `snake_case` for modules/functions, `PascalCase` for types and Yew components.
- Keep `README.md` env defaults and `justfile` flags aligned when changing config behavior.
- Do not commit real API keys or DB credentials.

## Container
- `just build-container` builds the Nix Docker image and tags it `bookmark-hub:latest`. `docker-compose.yml` runs Postgres + Browserless Chrome + the server on `:3000`; `docker-compose.host-ollama.yml` uses host networking and `pgvector/pgvector:pg17` for embeddings. `docker-compose.openrouter.yml` uses OpenRouter models and needs `OPENROUTER_API_KEY`.