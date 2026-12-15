# ADR 0001 — PatBeam v1 Architecture (The Patent Attorney's Open-Source Daily Craft Workspace)

- **Status:** Accepted (2026-12-15, revised with Daily Craft Workspace & Standalone-First / Seamless-Together contract)
- **Repository:** `flowleap-ai/patbeam` (Apache-2.0 fork of `aaif-goose/goose`)
- **Companion product:** PatLeap (`flowleap-firm`, IP management OS & system of record)

## Product Story: Standalone-First, Seamless-Together

**PatBeam** and **PatLeap** are two independent products that each work completely on their own, and snap together cleanly when a firm uses both:

- **PatBeam alone** = the patent attorney's open-source, **zero-login** daily craft workspace. Open local matter folders containing Word docs (`.docx`), PDFs (office actions, prior art, disclosures), figures, and notes; study side-by-side with the AI agent; have the agent generate structured `.docx`/`.pdf`/`.md` deliverables; export a clean handoff bundle for paralegals or clients.
- **PatLeap alone** = the firm's complete IP management OS (docket, deadlines, official letters, renewals, ethical walls, client records, paralegal workflows, built-in firm agent).
- **PatBeam + PatLeap together** = seamless attorney craft + firm system of record over **four thin, zero-lock-in seams**:
  1. **Standard OAuth 2.1 MCP connection (`https://<firm>/mcp`)**: PatBeam itself still has no login; identity and ethical walls live at the firm's PatLeap `/mcp` door (`personOfBearer`). Every query and action runs as that exact attorney with `"PatBeam for <Attorney>"` audit marks and Proposals.
  2. **Deep links (`patbeam://` ↔ PatLeap matter URL)**: clicking "Open in PatBeam" on a PatLeap matter opens its local craft folder with live matter context; PatBeam's optional top PatLeap strip shows docket ref, next statutory deadline, and links back to PatLeap.
  3. **Wall-enforced handoff**: "Share to Paralegal" exports a clean local `.docx`/`.pdf` bundle standalone, and when PatLeap MCP is connected also offers "Send to PatLeap Matter" (uploading through PatLeap's `doorFiles` / Proposal path under the attorney's token so paralegals keep control of the formal record, and co-attorneys on the same side of the wall can pull the same files into their own PatBeam).
  4. **Office-key reuse**: standalone PatBeam uses the user's own free EPO OPS / USPTO ODP keys via local `patbeam-mcp`; when connected to PatLeap, the firm's configured office connectors (`officeDoor` + `dpmaDoor`) are automatically available without double-entering firm credentials.

## Technical Decisions

1. **Zero FlowLeap login in the default app.**
   - PatBeam requires no FlowLeap account, no subscription, and no FlowLeap backend.
   - Users bring any LLM provider Goose supports (Anthropic, OpenAI, Google, OpenRouter, Ollama / local models) and optional free office developer keys (EPO OPS, USPTO ODP) stored exclusively in the OS keyring via Goose secrets.
   - Hosted FlowLeap Data (PATSTAT) and PatLeap Firm MCP are NOT shipped in the default bundled list; they are opt-in MCP connections.

2. **3-Pane Craft Workspace UI (built directly on Goose's `AppLayout.tsx`).**
   - **Left Rail**: Matters (one local folder = one matter, optionally linked to a PatLeap matter ID) + matter files (`.pdf`, `.docx`, `.md`, figures) + study threads + compact bottom links (Workflows, PatLeap MCP, Settings).
   - **Center Document Canvas**: tabbed inline viewer for PDFs, `.docx` (clean inline read-only preview + one-click **"Open in Word"** for final Track Changes), Markdown reports, figures, and interactive MCP App claim charts + **"Attach to Agent"** and **"Share to Paralegal"** actions + optional compact PatLeap docket/deadline strip.
   - **Right Agent Study Pane**: Goose's `BaseChat.tsx` intact (streaming, tool approvals, MCP Apps, live voice, model switcher, Context X-Ray) with attached document chips and clickable agent-created file cards.

3. **Local zero-login patent data via `packages/patbeam-mcp/`.**
   - A bundled local `stdio` MCP server (`@patbeam/mcp`) lives inside this repo at `packages/patbeam-mcp/`, enabled by default in Desktop & CLI.
   - Wraps MIT `@flowleap/connectors` (to be made public & published on npm) for direct-to-office EPO OPS, USPTO ODP, OpenAlex NPL, Semantic Scholar/arXiv, Mistral OCR, `examiner_baseline`, `get_patent_image` (PDFium → PNG), `office-action-citations`, and `evidence-anchor`, plus local `.docx`/`.pdf` reading & generation and workspace templates.
   - Serves interactive **MCP Apps UI** (Patent Reader, Claims/Figures Viewer, Element-by-Element Claim Chart Matrix).

4. **Keep Goose's Code Mode (`code_execution`) enabled & first-class.**
   - Sandboxed JS execution lets the agent batch/filter patent queries across offices via `tools.call(...)` before hitting the LLM context window — cutting token cost while keeping PatLeap ethical walls, OS-keyring secrets, and tool approvals 100% enforced.

5. **Soft, skippable first-run key onboarding.**
   - Right after LLM provider setup, Desktop onboarding presents a skippable "Patent Office Keys" step with direct links to free EPO OPS and USPTO ODP keys, saved straight to Goose's OS keyring.
   - Skipping works immediately on minute 1 using keyless tools (OpenAlex NPL, arXiv/Semantic Scholar, official patent-law pages, local files).

6. **Modular prompt & cache-safe live key state (`PatentOperation` — completed in Slice 1).**
   - `crates/goose/src/prompts/system.md` stays ~170 words for minimal-conflict upstream Goose merges.
   - `crates/goose/src/prompts/patent_doctrine.md` (~1,120 words, user-editable) is contributed by `PatentOperation::prompt_parts()` (cache-stable, visible in Context X-Ray).
   - Live direct-to-office key **presence booleans only** (never values) are contributed by `PatentOperation::moim_parts()` into per-turn `<turn-context>`, keeping prompt caching intact.

7. **Lean multi-model eval gate (`evals/patbeam/`).**
   - Recorded fixtures for deterministic CI + live-office pre-release gate measuring zero-fabrication grounding, publication kind-code preservation, missing-key honesty, claim-chart rigor, Code Mode compatibility, and tokens/task across 2+ BYOK model families.

## Execution Slices

1. **Slice 1 *(Done)*** — Modular `PatentOperation` (`ops_patent.rs`), `patent_doctrine.md`, cache-safe MOIM key state, ultra-thin `system.md`, zero-login default extensions.
2. **Slice 2** — `packages/patbeam-mcp` over `@flowleap/connectors` + local `.docx`/`.pdf` reading/generation + matter folder templates, wired as default zero-login bundled extension; publish MIT `@flowleap/connectors`.
3. **Slice 3** — **Desktop Craft Workspace UI** (3-pane `AppLayout`: Matter/File rail + inline PDF/`.docx`/Markdown Document Canvas + "Open in Word" / "Share to Paralegal" + optional PatLeap MCP strip & `patbeam://` deep link).
4. **Slice 4** — MCP Apps UI (Patent Reader, Figures Viewer, Claim-Chart Matrix) + Desktop onboarding ("Patent Office Keys" step) + 5 core Goose Recipes.
5. **Slice 5** — `evals/patbeam/` CI fixture suite + multi-model live gate (both direct tool calling and Code Mode).
