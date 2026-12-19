# ADR 0001 — PatBeam v1 Architecture (The Patent Attorney's Open-Source Daily Craft Workspace)

- **Status:** Accepted (2026-12-16, finalized after live Goose Desktop review & grill-me)
- **Repository:** `flowleap-ai/patbeam` (Apache-2.0 fork of `aaif-goose/goose`)
- **Companion product:** PatLeap (`flowleap-firm`, IP management OS & system of record)

## Product Story: Standalone-First, Seamless-Together

**PatBeam** and **PatLeap** are two independent products that each work completely on their own, and snap together cleanly when a firm uses both:

- **PatBeam alone** = the patent attorney's open-source, **zero-login** daily craft workspace. Open local matter folders containing Word docs (`.docx`), PDFs (office actions, prior art, disclosures), figures, and notes; study side-by-side with the AI agent; have the agent generate structured `.docx`/`.pdf`/`.md` deliverables; manage local files cleanly (`Open in Word`, `Export .docx/.pdf`, `Reveal in Finder`).
- **PatLeap alone** = the firm's complete IP management OS (docket, deadlines, official letters, renewals, ethical walls, client records, paralegal workflows, built-in firm agent).
- **PatBeam + PatLeap together** = seamless attorney craft + firm system of record over **four thin, zero-lock-in seams**:
  1. **Zero-friction firm connect (`PatLeap → Get PatBeam`)**: PatBeam itself has NO login and NO FlowLeap OAuth wall. On the firm's PatLeap download page (where the attorney is already signed in), the attorney downloads the standard signed PatBeam binary and clicks **"Connect to \<Firm\>"** (`patbeam://connect?...` / MCP OAuth 2.1). That single click configures PatLeap `/mcp` (per-attorney OAuth token enforcing ethical walls and `"PatBeam for <Attorney>"` audit marks), Firm Model Gateway, firm office connectors (`officeDoor` + `dpmaDoor`), and `firm_style.md`.
  2. **Wall-safe storage rule — Local vs. PatLeap Workspace (NEVER pick a person in PatBeam)**:
     - Everything stays **local on the attorney's device** by default (private drafts, rough notes, standalone use).
     - When connected to PatLeap, PatBeam attaches files **only to a PatLeap Workspace** (either a **Matter Workspace** or a non-matter **Project Workspace**) — never to a named paralegal or co-attorney. PatLeap's own workspace walls automatically control which paralegals/attorneys can see it, preventing accidental wall breaches.
  3. **Interactive PatLeap MCP Apps**: PatLeap's `/mcp` server can return standard MCP App UI resources (`ui://patleap/...`) for Matter Brief cards, Letter pickers, and Proposal confirmations — rendered interactively inside PatBeam with zero PatLeap-specific UI hard-coded in PatBeam.
  4. **Deep links (`patbeam://` ↔ PatLeap workspace URL)**: one-click jump between a PatLeap matter/project and its local PatBeam craft folder.

## Technical & UX Decisions

1. **Calm, Goose-Simple Layout + On-Demand Slide-Over Document Sheet (NOT a stiff 3-column IDE).**
   - **Superseded on 2026-12-19 by [ADR 0002 — The PatBeam Craft Workbench](0002-patbeam-craft-workbench.md):** the agent is home, up to three panes with tabs, Matter › Job › chats. The rest of this ADR stays in force.
   - **At rest**: keep Goose's calm 2-column simplicity (**Ultra-calm Left Sidebar + Generous Study Canvas**). No permanent VS Code file tree, no cramped right-hand chat sidebar, no tab-bar soup.
   - **Left Sidebar**: Matters / Study Threads + just **Playbooks** (Recipes), **Extensions**, and **Settings** (tucking Skills, Apps, Scheduler into Settings / `⌘K`).
   - **Matter Files**: live behind a clean **`Files (N)`** button in the chat header + inline clickable file cards when the agent creates files or you drop PDFs/Word docs.
   - **50/50 Slide-Over Document Sheet**: opens smoothly *only* when you click a PDF, `.docx`, Markdown report, claim chart, or figure — press `Esc` to return to full calm focus.
   - **Pragmatic `.docx` & PDF loop**: crisp inline read-only preview for PDF, `.docx` (auto-reloads when saved in Word), Markdown, and figures + 3 clean local actions: `Attach to Chat`, `Open in Word / Preview`, `Export / Reveal in Finder`.

2. **Local Zero-Login Patent Data (`packages/patbeam-mcp/`).**
   - Bundled local `stdio` MCP server (`@patbeam/mcp`) inside this repo at `packages/patbeam-mcp/`, **enabled by default** in Desktop & CLI, with **zero FlowLeap login**.
   - Wraps MIT `@flowleap/connectors` (`officeTools()`, `ocrTool()`, optional `dpmaTools()`) — direct-to-office EPO OPS, USPTO ODP, OpenAlex NPL, Semantic Scholar/arXiv, Mistral OCR, `examiner_baseline`, `get_patent_image` (rendered as MCP `image` PNG blocks), `office-action-citations`, `evidence-anchor`.
   - Adds local attorney-craft document tools: read `.docx` / `.pdf` from the local matter folder, generate clean `.docx` deliverables (headings, claim numbering, comparison tables), and scaffold matter folders (`notes.md` + `outputs/`).
   - Serves deterministic interactive **MCP Apps UI** (Patent Reader, Claims/Figures Viewer, Element-by-Element Claim Chart Matrix).
   - `flowleap-ai/flowleap-connectors` will be made public & published to npm for clean external open-source builds.

3. **Curated In-App Patent Extensions Catalog (Replacing `goose-docs.ai`).**
   - Ship a bundled patent-focused extensions catalog inside PatBeam (optionally refreshable from a public JSON registry so third-party IP MCPs like IPRally MCP, DeepIP MCP, PubMed/Chem, Microsoft 365, Google Drive, DPMA, PATSTAT can be added without an app release).
   - Keep **"Add Custom Extension"** (paste any MCP URL/stdio command) + **`patbeam://extension?...`** 1-click install links from any webpage.

4. **Modular Prompt, `firm_style.md` & Cache-Safe Live Key State.**
   - `crates/goose/src/prompts/system.md` (~170 words) stays ultra-thin for minimal-conflict upstream Goose merges.
   - `crates/goose/src/prompts/firm_style.md` (**Firm & Practice Rules**) — top-level editable prompt for jurisdiction defaults (EPO/USPTO/DPMA), language (EN/DE/FR), drafting style, citation format, and disclaimer text so firms customize house style without overriding core safety rules or blocking upgrades.
   - `crates/goose/src/prompts/patent_doctrine.md` (~1,120 words) — core anti-hallucination, kind-code, jurisdiction-gate, and claim-analysis rules, editable/inspectable in Settings → Prompts.
   - Goose engine plumbing prompts (`compaction*`, `apps_*`, `permission_judge`, `tiny_model_system`) tucked under an **"Advanced"** disclosure in Settings → Prompts.
   - `PatentOperation` (`crates/goose/src/agents/state_machine/ops_patent.rs`) contributes `patent_doctrine.md` + non-empty `firm_style.md` via `prompt_parts()` (cache-stable) and live direct-to-office key **presence booleans only** via `moim_parts()` into per-turn `<turn-context>`.

5. **Keep Goose's Code Mode (`code_execution`) & Provider Freedom.**
   - Code Mode stays enabled for cheap sandboxed batching/filtering of multi-office patent searches while preserving walls and approvals.
   - Curate onboarding around 4 clear attorney model paths: **Cloud API Key** (Anthropic/OpenAI/Gemini/Mistral EU/Azure/Bedrock EU), **Existing Subscription** (`ChatGPT Codex`, `Claude Code ACP`, `Gemini`), **100% Local Offline** (`llama.cpp`/Ollama/LM Studio/oMLX), and **Firm Model Gateway** (`flowleap-os` / custom OpenAI-compatible).
   - Follow LLM setup with a soft, skippable **"Patent Office Keys"** step (direct links to free EPO OPS & USPTO ODP keys, saved in OS keyring).

6. **Lean Multi-Model Eval Gate (`evals/patbeam/`).**
   - Deterministic recorded-fixture CI evals + live-office pre-release gate measuring zero-fabrication grounding, kind-code preservation, missing-key honesty, claim-chart rigor, Code Mode compatibility, and tokens/task across 2+ model families.

## Execution Slices (Build Order)

1. **Slice 1 *(Done)*** — Modular `PatentOperation` (`ops_patent.rs`), `patent_doctrine.md`, cache-safe MOIM key state, ultra-thin `system.md`, zero-login default extensions.
2. **Slice 2 *(In Progress)*** — `packages/patbeam-mcp` (zero-login stdio MCP server wrapping `@flowleap/connectors` + local `.docx`/`.pdf` reading & `.docx` generation + matter scaffolding), wired as PatBeam's default bundled extension + `firm_style.md` wired in `PatentOperation`.
3. **Slice 3** — **Desktop Craft UI**: calm sidebar (Matters/Threads + Playbooks, Extensions, Settings), chat header `Files (N)` + 50/50 slide-over Document Sheet (PDF, `.docx` with live Word reload, Markdown, figures), curated in-app Patent Extensions Catalog, and clean Settings → Prompts UI (`firm_style.md` + Advanced disclosure).
4. **Slice 4** — Interactive **MCP Apps UI** (Patent Reader, Figures Viewer, Claim-Chart Matrix) + soft skippable onboarding ("Patent Office Keys" + curated 4-path model picker) + 5 core Patent Playbooks (Goose Recipes) + `patbeam://connect` one-click PatLeap firm onboarding.
5. **Slice 5** — `evals/patbeam/` CI fixture suite + multi-model live gate (direct tools + Code Mode).
