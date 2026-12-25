# ADR 0005 — Managed CLI Providers (Claude Code, Antigravity CLI, Mistral Vibe CLI)

- **Status:** Proposed (2026-12-25)
- **Repository:** `flowleap-ai/patbeam` (Apache-2.0 fork of `aaif-goose/goose`)
- **Inspiration:** T3 Code's in-app CLI install, browser sign-in, and update lifecycle (`VendorCliInstallation`, `ClaudeAuth`, `ClaudeMaintenance`, `AntigravityInstallation`)

## Context & Goal

Patent attorneys often already pay for a **Claude Pro/Max/Team/Enterprise**, **Google / Antigravity**, or **Mistral** subscription and do not want to manage raw API keys or run terminal commands like `npm install -g @agentclientprotocol/claude-agent-acp` and `claude auth login` by hand.

Today in PatBeam, `AcpReadinessPanel.tsx` only checks whether an ACP binary is already on `PATH` and displays manual terminal instructions when it is missing or unsigned-in.

**Goal:** Let a user pick **Claude Code**, **Antigravity CLI**, or **Mistral Vibe CLI** in PatBeam's onboarding or Settings and complete the entire lifecycle in the UI:

1. **Install** the vendor CLI in one click (no manual terminal commands, no Node/sudo prerequisite).
2. **Sign in / Sign out** through the browser from inside PatBeam, without PatBeam ever reading, storing, or transmitting the provider's tokens.
3. **Check for updates & update** the CLI in one click.
4. **Keep upstream Goose merges small**: all three CLIs speak **ACP over stdio**, so they plug straight into Goose's existing `AcpProvider` while the install/auth/update UX lives in PatBeam-owned Electron modules.

---

## Provider Matrix

| Capability | Claude Code (`claude-acp`) | Antigravity CLI (`antigravity-acp`) | Mistral Vibe CLI (`vibe-acp`) |
|---|---|---|---|
| **Runtime ACP command** | `claude-agent-acp` (bundled in PatBeam with pinned Node) | `agy acp --stdio --disable-telemetry` | `vibe-acp` |
| **Rust provider file** | Existing `crates/goose/src/providers/claude_acp.rs` | New `crates/goose/src/providers/antigravity_acp.rs` | New `crates/goose/src/providers/vibe_acp.rs` |
| **GooseMode mapping** (`Auto` / `SmartApprove` / `Approve`) | `bypassPermissions` / `acceptEdits` / `default` | `auto` / `accept-edits` / default | `auto-approve` / `accept-edits` / `ask` |
| **ACP config options forwarded** | `model` | `model`, `effort` | `model`, `thinking` |
| **Install (macOS / Linux)** | `curl -fsSL https://claude.ai/install.sh \| bash` | `curl -fsSL https://antigravity.google/cli/install.sh \| bash` | `curl -LsSf https://mistral.ai/vibe/install.sh \| bash` |
| **Install (Windows)** | `irm https://claude.ai/install.ps1 \| iex` | `irm https://antigravity.google/cli/install.ps1 \| iex` | `irm https://astral.sh/uv/install.ps1 \| iex` then `uv tool install mistral-vibe` |
| **Default binary paths** | `~/.local/bin/claude` (Win: `%USERPROFILE%\.local\bin\claude.exe`) | `~/.local/bin/agy` (Win: `%LOCALAPPDATA%\agy\bin\agy.exe`) | `~/.local/bin/vibe` & `~/.local/bin/vibe-acp` |
| **Version check** | `claude --version` | `agy --version` | `vibe --version` (or `vibe-acp --version`) |
| **Auth status probe** | `claude auth status --json` (`loggedIn: true`) | `agy login --status` (exit `0` = signed in) | `vibe-acp` `initialize` / auth status check |
| **In-app Login** | `claude auth login --claudeai` (`--console` / `--sso` optional) via `BROWSER` URL capture on Unix; `BROWSER=true` + pasted code on Windows | `agy login` via `BROWSER` URL capture on Unix; `agy login --no-browser` + pasted code on Windows | Native ACP `authenticate` (`browser-auth-delegated`: `start` → open `signInUrl` → `complete`), plus API key fallback |
| **In-app Logout** | `claude auth logout` | `agy logout` | Vibe ACP `sign_out` / clear Vibe credentials |
| **Latest version lookup** | `https://downloads.claude.ai/claude-code-releases/<latest\|stable>` | `https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests/<os>_<arch>` | PyPI Simple JSON `https://pypi.org/simple/mistral-vibe/` (`Accept: application/vnd.pypi.simple.v1+json`) |
| **One-click Update** | `claude update` (native installs under `~/.local/share/claude/`) | `agy update` | `uv tool upgrade mistral-vibe` (or re-run install script for native installs) |

---

## Agent Architecture & Patent Doctrine Bridge

Unlike direct model providers (API keys, Ollama, `chatgpt_codex`, `gemini_oauth`), **Claude Code, Antigravity CLI, and Mistral Vibe CLI are full agents themselves** (`RUNS_OWN_TOOL_LOOP = true`, `manages_own_context() = true`).

### What happens in stock Goose when an ACP agent runs
- **Works automatically**: PatBeam Workbench UI (Matter › Job › chats, PDF/DOCX viewer, Basis Check tab, History), permission approval dialogs (`PermissionRouting::ActionRequired`), model/thinking pickers, Goose mode mapping, and **all external `stdio`/`streamable_http` MCP servers** — including **`patbeam-mcp`** (`find_passage`, `check_basis`, `propose_docx_changes`, EPO/USPTO connectors) via `extension_configs_to_mcp_servers`.
- **Bypassed in stock Goose**:
  1. **System prompt & PatBeam rules are dropped**: `AcpProvider::stream` ignores `_system: &str` (`crates/goose/src/acp/provider.rs:548`) and `messages_to_prompt` strips `<turn-context>` (`is_turn_context()`). Without a bridge, ACP CLIs never receive `patent_doctrine.md`, `firm_style.md`, `<matter>/.patbeam/firm_style.md`, or `<matter-context>`.
  2. **Goose built-in Rust extensions are not forwarded**: internal extensions (`apps`/PatBeam Views, `summon`, `code_execution`) are not external MCP servers; the CLI uses its own built-in shell/file/subagent tools instead.
  3. **Tool-free one-shot questions are rejected**: `provider_question.rs` (used by Basis Check → *Suggest passages*) explicitly blocks ACP providers because they run their own agent loop with tools.
  4. **Goose loop features are skipped**: Goose compaction, Context X-Ray, structured-output recipes (`FinalOutputOperation`), and auto session naming are delegated to or skipped for `manages_own_context()` providers.

### PatBeam's Design Decisions for ACP Agents
1. **Inject PatBeam instructions on the first ACP turn (required in PR 1)**:
   - Extend `AcpProvider` (using the same guarded first-turn injection pattern as `handoff_memo`) so every ACP session receives PatBeam's `patent_doctrine.md`, active `firm_style.md` (global + per-matter `.patbeam/firm_style.md`), and `<matter-context>` (matter name + direct-to-office key presence booleans, never secrets) on turn 1, plus updated `<matter-context>` when it changes.
   - This ensures Claude Code, Antigravity, and Vibe behave as PatBeam patent agents (verified `patbeam://open` citations, zero fabrication, kind-code preservation, staged `.docx` edits via `patbeam-mcp`) rather than generic coding CLIs.
2. **Keep patent capabilities in `patbeam-mcp` (universal across both provider classes)**:
   - Core patent tools already live in `patbeam-mcp` (`stdio`), so both Goose-loop providers and ACP CLI agents get the exact same patent tools.
   - If ACP CLI agents need PatBeam Views (`apps`) in a follow-up slice, expose View creation/updates via `patbeam-mcp` (or a local MCP bridge) rather than duplicating Goose's internal Rust extension.
3. **Clear separation for tool-free one-shot features (*Suggest passages*)**:
   - Keep `provider_question` restricted to direct model providers (API keys + `chatgpt_codex` / `gemini_oauth`) in v1 so confidential claims never enter a third-party CLI agent harness with tools or session persistence.
   - Surface a clear hint in the UI when a user on an ACP CLI provider clicks *Suggest passages* (pointing them to connect a direct model provider or `chatgpt_codex` / `gemini_oauth`).
   - Direct subscription-backed model APIs (`chatgpt_codex`, `gemini_oauth`) remain first-class options in PatBeam for users who want 100% of Goose's native agent architecture without API-key billing.

---

## Technical Architecture

### 1. Rust Core (`crates/goose`) — Thin ACP Wiring

1. **Bundle `@agentclientprotocol/claude-agent-acp`** alongside `packages/patbeam-mcp/` using PatBeam's pinned Node.js runtime (`Resources/bin/`), so `claude-acp` works out of the box without global `npm`.
2. **Add `antigravity_acp.rs`** (modeled on `copilot_acp.rs`):
   - Resolves `agy` via `SearchPaths::builder()`.
   - Spawns `agy acp --stdio --disable-telemetry` with PatBeam's MCP servers (`extension_configs_to_mcp_servers`).
   - Maps `GooseMode` and forwards `model` selection.
3. **Add `vibe_acp.rs`** (modeled on `copilot_acp.rs`):
   - Resolves `vibe-acp` via `SearchPaths::builder()`.
   - Spawns `vibe-acp` with PatBeam's MCP servers.
   - Maps `GooseMode` (`auto-approve` / `accept-edits` / `ask`) and forwards `model` / `thinking`.
4. **Register both providers** in:
   - `crates/goose/src/providers/mod.rs` (`is_acp_provider`)
   - `crates/goose/src/providers/init.rs`
   - `crates/goose/src/providers/inventory/registrations.rs`
5. **Extend `SearchPaths`** (`crates/goose/src/config/search_path.rs`):
   - `~/.local/bin` is already searched on Unix.
   - Add Windows default CLI dirs (`%USERPROFILE%\.local\bin`, `%LOCALAPPDATA%\agy\bin`) and the bundled `claude-agent-acp` directory.

### 2. Electron Main-Process CLI Manager (`ui/desktop/src/main/cliProviders/`)

Keeping install, browser login, and update logic in PatBeam-owned Electron main-process files keeps the Rust fork surface tiny and gives direct access to `shell.openExternal` and Electron lifecycle cleanup.

- **`types.ts`**: shared state types (`CliProviderId = 'claude-acp' | 'antigravity-acp' | 'vibe-acp'`, `CliInstallState`, `CliAuthState`, `CliUpdateState`, `CliProviderStatus`).
- **`manager.ts`**: orchestrates per-provider single-flight operations with cancellation and process-group teardown on app quit:
  - `probe(id)` — locates binary, reads version & install source, checks auth status.
  - `install(id)` / `cancelInstall(id)` — executes the vendor script with `stdin: 'ignore'`, streams phases (`downloading` → `verifying` → `succeeded` / `failed`), verifies `--version`.
  - `startLogin(id, methodId?)` / `submitLoginCode(id, code)` / `cancelLogin(id)` — runs the driver's login flow, validates the captured URL against a strict host allowlist, emits it to the renderer (and opens via `shell.openExternal`), and re-probes on exit.
  - `logout(id)` — signs out via CLI and re-probes.
  - `checkUpdate(id, { force })` / `runUpdate(id)` — 1-hour cached latest-version lookup + one-click updater (falls back to showing the package-manager command for Homebrew/npm/custom paths).
- **Driver modules**:
  - `drivers/claude.ts`: `BROWSER` temp capture helper for `claude auth login`, `claude auth status --json`, `claude auth logout`, `downloads.claude.ai` release check, `claude update`.
  - `drivers/antigravity.ts`: `BROWSER` capture helper for `agy login` (`--no-browser` fallback), `agy login --status`, `agy logout`, Google CLI manifest version check, `agy update`.
  - `drivers/vibe.ts`: `vibe` / `uv` install, short-lived `vibe-acp` JSON-RPC `initialize` + `authenticate("browser-auth-delegated", ...)` handshake (supporting Mistral AI Studio and custom enterprise domains), PyPI Simple JSON version check, `uv tool upgrade mistral-vibe`.
- **IPC bridge (`preload.ts`)**: expose `window.electron.cliProviders.{probe, install, cancelInstall, startLogin, submitLoginCode, cancelLogin, logout, checkUpdate, runUpdate, onStateChange}`.

### 3. Unified Desktop UI (`ui/desktop/src/workbench/cliProviders/`)

- **`ManagedCliSetupPanel.tsx`**: plugged into `ui/desktop/src/components/settings/providers/AcpReadinessPanel.tsx` via a single branch when `isManagedCliProvider(provider.name)` is true:
  1. **Runtime**: shows installed version or "Not installed", **Install** / **Cancel** button, **Check for updates**, and **Update to vX.Y.Z** when newer.
  2. **Account**: shows sign-in status, optional method selector (e.g. Claude Subscription / Console / SSO), **Sign in** button → opens browser with **Copy link** + code-paste input (when required), and **Sign out** button.
  3. **Enable / Continue**: once installed and signed in, runs Goose's `acpRefreshProviderDetails` readiness check and activates the provider + model list.
- **Onboarding & Settings visibility**:
  - Surface `claude-acp`, `antigravity-acp`, and `vibe-acp` in Onboarding (`ProviderSelector`) and Settings (`ProviderGrid`).
  - Show a subtle **"Update available"** badge on configured managed CLI provider cards in Settings (checked on-demand when opening Settings or clicking "Check for updates").

---

## Privacy & Security Rules

1. **Zero credential custody**: PatBeam never reads, parses, logs, or stores Claude, Google, or Mistral OAuth tokens or cookies. Each CLI owns its own auth store.
2. **Strict sign-in URL allowlists**: captured URLs are rejected unless `https:` with no credentials and matching the provider's allowlist:
   - Claude: `(?:^|\.)(?:claude\.ai|claude\.com|anthropic\.com)$`
   - Antigravity: `(?:^|\.)(?:accounts\.google\.com|google\.com)$`
   - Mistral Vibe: `(?:^|\.)mistral\.ai$` (or a user-entered custom enterprise domain explicitly confirmed by the user)
3. **No silent telemetry or background chatter**:
   - Pass `--disable-telemetry` to `agy acp`.
   - Version checks fetch public static manifests/PyPI metadata only, triggered when the user opens Provider Settings or clicks "Check for updates".
4. **No leaked child output or orphan processes**:
   - Installer/auth stderr/stdout are not dumped verbatim into logs (prevents accidental secret or code leakage).
   - Cancelling a flow or quitting PatBeam terminates the spawned process group cleanly.

---

## Work: Four Pull Requests

1. **PR 1 — Rust ACP providers, Patent Doctrine bridge & `claude-agent-acp` bundle**
   - Add `antigravity_acp.rs`, `vibe_acp.rs`, and registry/inventory wiring.
   - Add first-turn `patent_doctrine.md` + `firm_style.md` + `<matter-context>` injection in `AcpProvider` (guarded like `handoff_memo`) so ACP CLI agents follow PatBeam's patent rules.
   - Extend `SearchPaths` for Windows CLI folders and bundled `claude-agent-acp`.
   - Bundle `@agentclientprotocol/claude-agent-acp` alongside `patbeam-mcp` in the desktop build scripts.
2. **PR 2 — Electron CLI lifecycle service & IPC**
   - Build `ui/desktop/src/main/cliProviders/` (`manager.ts` + `claude.ts`, `antigravity.ts`, `vibe.ts`) and wire IPC in `main.ts` / `preload.ts`.
   - Unit tests for URL allowlists, version/channel parsing, install-source detection, and login/install state transitions.
3. **PR 3 — Managed CLI Setup & Update UI**
   - Build `ManagedCliSetupPanel.tsx` and wire it into `AcpReadinessPanel.tsx`, `ProviderSelector.tsx`, and Settings provider cards.
   - Component tests covering install progress/cancel, browser login + pasted-code fallback, sign-out, and update actions.
4. **PR 4 — Packaging, verification & docs**
   - Smoke-test offline bundled `claude-agent-acp` startup and live install/login/update on macOS (and document Windows/Linux status).
   - Update `PATBEAM.md` with the new fork-surface files.

---

## Verification Plan

Each check names a failure mode it must catch:

1. **URL allowlist rejection**: non-HTTPS or lookalike domain printed by a mock CLI must never call `shell.openExternal`.
2. **Install cancellation**: cancelling an in-flight install kills the process group and resets state cleanly to `idle`/`cancelled`.
3. **Browser capture vs. code-paste**: Unix login captures the URL via the temp `BROWSER` helper without opening a second browser; Windows/fallback mode accepts a pasted code on `stdin` and rejects whitespace/oversized input.
4. **Vibe delegated ACP auth**: mock `vibe-acp` JSON-RPC server validates `initialize` → `authenticate(browser-auth-delegated, start)` → `signInUrl` emitted → `authenticate(complete)` succeeds.
5. **Update detection & non-native safety**: native installs show one-click **Update**; Homebrew/npm/custom-path installs report the update as manual-only rather than running `claude update` / `uv` against the wrong binary.
6. **End-to-end ACP connection & Patent Doctrine injection**: each provider (`claude-acp`, `antigravity-acp`, `vibe-acp`) passes Goose's readiness check, exposes its model list, receives `patbeam-mcp` tools, and receives `patent_doctrine.md` + `firm_style.md` + `<matter-context>` on turn 1 (verified by unit test against a mock ACP agent).
7. **One-shot safety guard**: `provider_question` continues to reject `claude-acp`, `antigravity-acp`, and `vibe-acp` with a clear message instead of invoking a tool-bearing CLI agent on confidential claims.

## Non-Goals

- Wrapping raw Anthropic/Google/Mistral REST APIs with OAuth tokens extracted from CLI config files (violates zero-custody rule).
- Replacing Goose's existing API-key or local-inference providers.
- Auto-updating CLIs silently in the background without user click.
