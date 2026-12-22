# ADR 0002 — The PatBeam Craft Workbench

- **Status:** Accepted (2026-12-19, phased into Milestone 1 and Milestone 2).
- **Supersedes:** ADR 0001, "Technical & UX Decisions", decision 1 (the 50/50 slide-over Document Sheet, "no tab-bar soup", no chat side panel). The other decisions and the four seams of ADR 0001 stay in force.
- **Branch:** `feat/patbeam-workbench` (from `feat/patbeam`, which has Slice 1 `PatentOperation` and Slice 2 `packages/patbeam-mcp`).
- **Base:** the approved v3 mockup and its notes in `flowleap-firm/docs/experiments/patent-craft-workbench/` (`03-workbench-mockup-v3.html`, `03-ui-ux-craft-v2.md`), the field research `01-craft-research.md`, the architecture study `02-architecture.md`, `flowleap-firm/docs/features/f19-jobs-and-triage/specification.md` (section "Changed on 2026-12-19"), and the code of this repository on 2026-12-19.

## Phasing (Locked 2026-12-19)

To keep delivery fast, reviewable, and pure TypeScript on the first usable build, ADR 0002 ships in two milestones:

- **Milestone 1 (Daily-Driver Craft Workbench — 5 pure-TypeScript tickets, zero Rust rebuilds):**
  1. **M1-T1 — Shell, Matters & Zero-Friction Jobs:** Fresh workbench shell under `ui/desktop/src/workbench/`, Matter › Job top-bar selector (opening a folder auto-creates a default Job so the attorney can chat or drop a PDF immediately, and create/rename Jobs anytime), hide upstream developer UI untouched (only 3 tiny upstream hooks in M1: `App.tsx`, `ChatInput.tsx`, `McpAppRenderer.tsx`).
  2. **M1-T2 — 2-Pane Tabs, PDF & DOCX Preview:** Up to **2 side-by-side document panes beside the agent** (3 columns total: Agent + Left Doc + Right Doc), button/keyboard moves (`Open beside`, `Figures`, swap panes, resize divider — no tab drag-and-drop in M1), `pdfjs-dist` PDF pane + `Figures`, `mammoth` DOCX read-only preview + `"Open in Word"` with auto-reload on save, `FilesMenu` (`⌘P`), per-job saved arrangement. **→ Founder feel-test checkpoint #1.**
  3. **M1-T3 — PDF Annotations, Figure-Box Crops & Agent Source Chips:** PDF text selection + figure-box PNG crop (`Comment` / `Ask the agent`), persistent annotations with `Resolve` / `Reopen`, `patbeam://open` source chips + `find_passage` / `read_annotation` in `patbeam-mcp`. Simple exact page+quote matching in M1 (warn if file SHA changed; fuzzy cross-version re-anchoring deferred to M2).
  4. **M1-T4 — Goose Agent Views in Workbench Tabs (UI-only):** Agent-created Goose/MCP Apps open as workbench tabs via `McpAppRenderer`, with `patbeam://open` rows jumping directly to the cited passage in the adjacent pane. Uses Goose's existing apps store as-is (zero Rust edits in M1).
  5. **M1-T5 — Lightweight Embedded Web / PatLeap Tab:** Sandboxed Electron browser pane kind (`WebTab` in `workbench/panes/kinds/` with persistent login partition `persist:patbeam-web`, URL bar, back/forward/reload, and a pinned `"Open PatLeap"` action) so the attorney can keep PatLeap (or Espacenet / EPO Register) live beside their PDFs and chat while the agent makes structured changes through PatLeap MCP. **→ Founder feel-test checkpoint #2.**

- **Milestone 2 (Safety Net & Deep Craft — after M1 feel-test):**
  - Hidden-Git File History (`isomorphic-git`, external `gitdir`, auto-snapshots, compare & non-destructive restore) + fuzzy PDF re-anchoring across versions.
  - Surgical OOXML `.docx` tracked changes (`propose_docx_changes`, inline Accept/Reject, `write_docx` overwrite guard).
  - Deterministic Place-Link parsers (EN/DE/FR claim tree, citations, numerals ↔ figures) & optional 3rd document pane / tab drag-and-drop if missed in real use.
  - Rust `apps.rs` per-matter `AppStore` (`.patbeam/views/` vs global `"Keep"` library).
  - Staged-change gate, EPO filing pair (`selfCheck` + verify mode), optional Darkline MCP/CLI integration, and PatLeap F56 signing hook.

## Context

ADR 0001 gave PatBeam one Document Sheet that slides over half of the chat. The founder then approved a different page (v3, 2026-12-19, "Everything like i wanted"):

- **The agent is home.** The chat is the main area. Documents open around it.
- **Many documents, side by side.** Up to three panes, each with tabs. The same PDF can open twice (text and figures).
- **The patent work happens between documents.** A place link on the divider goes from a claim feature to the cited passage, or from a numeral in the text to the numeral in a figure.
- **An annotation is a point for discussion.** Select text or draw a box on a figure, then "Comment" or "Ask the agent".
- **The agent's change is staged.** It shows at its place with Accept and Reject. A staged change blocks the filing pair and signing.
- **Views made by the agent open as tabs.** "Keep" saves a view for other matters.
- **Matter, then Job, then chats.** A matter has jobs (for example "Reply to the Art. 94(3) communication"). A job points to its documents and holds its chats and the arrangement that the person left.

**Rule number one (the founder, 2026-12-19): no fixed workflow.** The page gives moves (open, place, compare, point, ask), never steps. The agent does not arrange the screen and has no list of desk commands. It does not move or close a tab of the person. It adds a tab only when the person asks for something that opens one (a view, a cited passage). This rule replaces the "prepared desk" of `02-architecture.md`, section 6.

The ADR 0001 page has one sheet, no tabs and no side panel. It cannot show this.

## Decision

1. **Keep the Goose agent architecture as it is.** This covers the Rust core, ACP, `PatentOperation`, the prompts, recipes, skills, `packages/patbeam-mcp`, and Goose Apps with `McpAppRenderer` and `AppBridge`. The workbench is a new UI shell and a small TypeScript library. It is not a change to the agent.
2. **Build a new shell in `ui/desktop/src/workbench/` from the v3 mockup.** Reuse the strong parts of the Goose UI inside it. The shell takes the route of the chat (`/` and `pair` in `App.tsx`).
3. **Hide developer chrome; delete only files that PatBeam owns.** An upstream Goose file that the shell no longer shows stays in the tree, unused. Deleting it would make each rebase on upstream conflict (`PATBEAM.md`, "Staying Cleanly Synced with Upstream Goose").
4. **A matter is a folder.** Its jobs and annotations are small JSON files in `.patbeam/` inside that folder. Each person's own state (the arrangement, and which chats belong to which job) stays in the app data on the device.
5. **A hidden Git store keeps the history of each matter's files.** It lives outside the matter folder, and the UI never shows a Git word.
6. **PDFs show in a native pane** (`pdfjs-dist`, already a dependency) with an annotation overlay. They never show in an MCP App sandbox: a view of the agent cannot load the attorney's file.
7. **`.docx` is reviewed, not edited, in PatBeam.** The agent writes native Word tracked changes. PatBeam shows a review pane with Accept and Reject. The attorney types in Word ("Open in Word"). This is the decision of `02-architecture.md`, section 7.
8. **One pure TypeScript library, `packages/patbeam-craft/`,** holds the logic that both the desktop and `patbeam-mcp` need:
   - the OOXML patch, accept and reject,
   - the anchors and quote matching,
   - the claim tree and numeral parsers,
   - the filing-pair builder,
   - the history labels.
9. **Darkline is an optional MCP extension, not part of the Goose core.** It runs as its own program (`darkline mcp --root <matter folder>`), confined to the matter folder, and adds no Rust dependency to this repository. PatBeam works fully without it. See "Darkline" below.

## Keep, reuse, replace, hide, delete

All paths are relative to the repository root and were read on 2026-12-19.

### Keep as is (no change)

| Path | Why |
|---|---|
| `crates/goose/**` (agent loop, ACP server, sessions in `session/session_manager.rs`, `agents/state_machine/ops_patent.rs`, `prompts/patent_doctrine.md`, `prompts/firm_style.md`, skills, recipes) | The agent is not part of this change |
| `crates/goose/src/goose_apps/` (`app.rs`, `resource.rs`, `cache.rs`) | Views made by the agent reuse this as it is |
| `ui/desktop/src/acp/**` | The chat talks to the agent through ACP, as today |
| `ui/desktop/src/components/settings/**` (models, providers, extensions, `patentData`, dictation, prompts) | Settings stay one place, reached from the left bar |
| `packages/patbeam-mcp/src/office-bridge.ts`, `host.ts` | Patent data, unchanged |

### Reuse inside the new shell

| Path | Use in the workbench |
|---|---|
| `ui/desktop/src/components/ChatInput.tsx`, `ChatInputCard.tsx` | The composer: dictation, attachments, `@` mentions (`MentionPopover.tsx`), and `appendQuote` (it already puts a selected quote into the input; annotations use it) |
| `ui/desktop/src/components/MessageList.tsx`, `GooseMessage.tsx`, `UserMessage.tsx`, `ToolCallWithResponse.tsx`, `ToolApprovalButtons.tsx`, `ElicitationRequest.tsx`, `MarkdownContent.tsx` | The chat as it is. `onOpenDocument` already opens a file that a message names, and it grows into source chips |
| `ui/desktop/src/components/workspace/extractMentionedFiles.ts` | It finds file names in messages, and learns `patbeam://open` links |
| `ui/desktop/src/components/McpApps/McpAppRenderer.tsx` | It shows a view of the agent in a tab (`displayMode` inline, filling the pane). `handleOpenLink` gets one route: a `patbeam://open?...` link opens a document place in the workbench, and any other link goes to the system browser as today |
| `ui/desktop/src/components/Layout/NavigationPanel.tsx` | It already groups chats by working folder ("projects"). That list becomes the Matters list |
| `ui/desktop/src/utils/workspaceDocuments.ts` and the IPC `list-workspace-documents`, `read-workspace-document` in `main.ts` | They list and read the files of a matter folder (extended with a file URL for large PDFs) |
| `ui/desktop/src/components/workspace/PdfPreview.tsx` | Its page canvas is the start of the PDF pane. It moves into `workbench/pdf/` and gets the overlay |
| `ui/desktop/src/components/ui/**`, `contexts/ThemeContext`, `i18n/` | The primitives, the theme and the copy |

### Replace (PatBeam-owned files, deleted when the replacement lands)

| Path | Replaced by |
|---|---|
| `ui/desktop/src/components/workspace/DocumentSheet.tsx` (Slice 3: one sheet, no tabs) | `workbench/panes/` (panes, tabs, the divider) |
| The "Files (N)" pill and the `w-1/2` split in `components/BaseChat.tsx` | The shell's Files menu (⌘ P) and the layouts Agent / Both / Documents. `BaseChat.tsx` is upstream: the shell stops using it and does not edit it |

### Hide from the UI (upstream files stay, unused)

| Path | In its place |
|---|---|
| `components/GitBranchIndicator.tsx` (rendered in `ChatInput.tsx`, line 1689) and the working-folder picker beside it | The **Matter › Job** selector in the top bar. A prop on `ChatInput` turns the branch and folder row off, which is one small upstream edit. The IPC `get-git-branch-info`, `list-git-branches`, `switch-git-branch`, `list-git-worktree-dirs` stay in `main.ts`, unused |
| `components/context_xray/`, `SessionIndicators.tsx`, `MessageUsageStats.tsx`, the raw tool-call JSON of `ToolCallArguments.tsx` | Under Settings › Advanced, off by default |
| The routes `launcher`, `permission` and the Hub (`Hub.tsx`) | Reached from Settings or ⌘ K, not from the left bar. Changed on 2026-12-22: Skills and the Scheduler have a button in the left bar and open inside the workbench |

## The local storage model

```
<matter folder>/                      any folder the attorney picks: local disk, file server, OneDrive
  …the attorney's files                PatBeam never moves or renames them
  notes.md, outputs/                   made by init_matter_workspace (patbeam-mcp), as today
  .patbeam/
    matter.json                        { id, name, createdAt, patleap?: { workspaceId } }
    jobs/<jobId>.json                  { id, title, state, documents: [relativePath], createdAt, patleap?: { jobId } }
    annotations/<annotationId>.json    { id, document, sha256, anchor, thread[], state, jobId? }
    views/<name>.html                  views the agent made in this matter, not kept

<app data>/                           of the person, on this device (Electron userData)
  jobs/<matterId>/<jobId>.json         { arrangement, chats: [sessionId] }
  history/<matterId>.git               the hidden history (below)
  <agent data dir>/apps/               kept views: the existing Goose store (Paths::in_data_dir("apps"))
  <agent data dir>/sessions/           the chats: the existing Goose sessions.db, working_dir = matter folder
```

- **A matter** is a folder with `.patbeam/matter.json`. Opening a folder with no such file asks one question ("Use this folder as a matter?") and writes it. The id is a ULID, so a renamed or moved folder keeps its matter.
- **A job** points to documents by relative path. It never copies a file. One document can be in two jobs. A file in no job is a file of the matter.
- **A job has no date.** As in F19, a job holds no legal date. When PatBeam is connected to PatLeap, the bar shows the date of the PatLeap task that the job points to. Alone, PatBeam shows none.
- **A chat** is a Goose session whose `working_dir` is the matter folder. Which chats belong to a job is the person's own data (`<app data>/jobs/...`), because a chat is private to its person (F19, change 2). A matter folder on a file server therefore never shows one attorney's chats to another.
- **The arrangement** (the F19 word) is of one person and one job: the panes (at most 3), the tabs of each pane and the tab in front, the layout (Agent, Both, Documents), the side of the agent panel, and the chat in front. It holds places, not data. A missing file leaves it with no error. A job with no arrangement opens with the agent chat alone.
- **Writes are safe on a shared folder.** There is one small file per object, written to a temporary file and renamed. A watcher reloads a file that another person changed. The last write of one object wins. Two people do not write the same object at the same moment in normal work, and the history keeps the older bytes of documents in any case.

### Fit with PatLeap (F19) when connected

| PatBeam (local) | PatLeap (`flowleap-firm`) | How they meet |
|---|---|---|
| Matter folder + `matter.json` | Workspace of a matter | `patleap.workspaceId` (ADR 0001, seam 2: attach to a workspace, never to a person) |
| `jobs/<id>.json` | Job (F19) | `patleap.jobId`. `title` and `state` use the F19 state names (`to_do`, `in_progress`, `done`, `cancelled` as a subset) |
| `documents: [relativePath]` | `job_documents` pointers (F19, change 1) | On connect, a file maps to an item by its SHA-256. A pointer never copies |
| Chats in the person's app data | A chat of a job, private to its person (F19, change 2) | Local Goose sessions stay local. Nothing syncs them |
| Arrangement in the person's app data | The arrangement of a job and person (F19, change 3) | The same fields, so a later sync is a copy, not a mapping |
| Annotations | Comments on documents (not built in PatLeap; F19 lists them as F9 with F7) | Same anchor shape as `02-architecture.md`, section 4.1, so a later upload keeps the place |

No sync engine is part of this ADR. It only keeps the shapes the same, so that a later sync is small.

## The hidden-Git file history

**What the attorney sees:** for each document, "History": a list with a date, a plain label ("Saved in Word", "Claude made this file", "You accepted 3 changes", "Filing pair made", "Signed", "Restored the version of 16 Dec") and who did it. Each row has two actions, "Compare with now" and "Restore". The UI never shows a Git word: no commit, branch, diff or repository.

**The engine.**

- **`isomorphic-git` (MIT, pure JavaScript) in the Electron main process.** Attorneys on macOS and Windows often have no `git` binary (`main.ts` calls the system `git` today only for the branch pill), so the engine must not need one.
- **The Git folder is outside the matter folder:** `<app data>/history/<matterId>.git`, with the matter folder as its working tree (`dir` and `gitdir` apart). Three problems go away:
  - OneDrive or a file server does not sync thousands of small Git files.
  - A matter folder that is already a Git repository of the attorney stays untouched.
  - Finder and Explorer show no hidden folder of ours.

  The trade-off: the history stays on the device. A colleague who opens the same shared folder has their own history. This is accepted for v1 (decided on 2026-12-19). Settings and the History list both say "Kept on this computer". A shared or exported history waits until a firm asks for it.
- **What is tracked:** `.docx`, `.pdf`, `.md`, `.txt`, `.html` and images, up to 200 MB each. Ignored: `.patbeam/`, Word lock files (`~$*`), `.DS_Store`, temporary files.
- **Binary files are stored whole, once per distinct content.** Git keeps each version of a `.docx` or `.pdf` as one compressed object, named by its content. A PDF that never changes (D1) is stored once. A claims `.docx` of 2 MB, saved 20 times, costs about 40 MB. Settings shows the size of each matter's history. Pruning is not in v1.

**When it takes a snapshot (and only then):**

| Moment | Label | Who |
|---|---|---|
| A tracked file changes on disk and stays the same for 3 s (and, for a `.docx`, its Word lock file is gone) | "Saved" (or "Saved in Word" when a lock file was seen) | the person |
| A tool of the agent writes or changes a file (after the tool call ends) | "Claude made this file" or "Claude staged 3 changes" | the agent |
| Accept or Reject of a staged change | "You accepted 3 changes" | the person |
| The filing pair is made | "Filing pair made"; the source version gets the mark "Filed" | the person |
| A signed PDF arrives | "Signed" | the person |
| Restore | first "Before restore", then "Restored the version of …" | the person |
| The matter opens for the first time | "First version in PatBeam" | the app |

Each snapshot is one commit with the label as its first line and two trailers: `PatBeam-Kind:` (`saved`, `agent`, `accepted`, `rejected`, `filing-pair`, `signed`, `restore`, `first`) and `PatBeam-Files:`. The labels come from `patbeam-craft` (one function, tested) and never from free text of the agent.

**Restore never loses history.** Restore takes a snapshot of the file as it is now, then writes the old bytes as a new version. History only grows. There is no reset, no checkout of an old state of the whole folder, and no branch.

**Compare:** a PDF compares by text, page by page, with the changed words marked in both panes. For a `.docx`, paragraphs are matched, then words are compared, and the result shows in the review pane. Darkline `diff` (`02-architecture.md`, section 2) is used for PDFs when the `darkline` command exists on the machine. Otherwise PatBeam uses its own text compare.

## Document panes and the craft layer

### Panes and tabs

- **Layouts:** Agent, Both, Documents. The agent panel can change sides, or hide (⌘ \\).
- **Up to three panes**, each with a tab strip. A file opens as a tab in the active pane. "Open beside" uses the next pane. A tab can be dragged to another pane.
- **"Figures"** opens the same PDF again in the next pane, at its drawings.
- **At 610 px and 474 px** only one pane shows. The others are one tab away (the worst cases of the mockup).
- **Pane kinds:** PDF, DOCX review, Markdown, image, and view (an MCP App).

### PDF pane

- **Drawing:** `pdfjs-dist` on a canvas, from `PdfPreview.tsx`. A large file is read by a file URL from the main process, not as one base64 string.
- **One text source for the whole app:** the text of a page comes from pdf.js text content in the renderer. Selection, anchors, search and place links all use it. `02-architecture.md` warns that two extractors give anchors that do not match.
- **Anchor:** `{ document, sha256, page, quads, quote, prefix, suffix }` in PDF points with the origin at the top-left of the page. A figure box is one quad.
  - The anchor points to one exact version (the SHA-256).
  - After a file changes, PatBeam finds the quote again (exact, then near, on the same page area).
  - If it cannot find the quote, the annotation shows "not found in this version" with a link to the old version in History. It never moves silently.
- **Resolve (decided for v1 on 2026-12-19):** a resolved annotation is never deleted. It stays at its place as a quiet mark, and its thread moves to the list "Resolved" of the document. "Reopen" brings it back with its thread. The file in `.patbeam/annotations/` keeps `state: "resolved"`, who resolved it, and when. Thus the discussion of a matter stays complete.
- **Scanned pages:** a box annotation works with no text. Text selection on a scan needs OCR words: Darkline `ocr --json` when it is installed, else the `ocr` tool of `patbeam-mcp` (Mistral OCR, with the user's own key and only after a question, because it leaves the machine).

### DOCX review pane

- **The library:** `patbeam-craft` reads `word/document.xml` and patches only the paragraphs it changes. Every other byte stays the same (`02-architecture.md`, section 7.2).
- **Paragraph anchor:** `w14:paraId`, plus a text hash and the quote.
- **The pane shows** paragraphs, runs, lists, plain tables, insertions, deletions and comments. Each staged change has Accept and Reject at its place. It is a review pane, not a page layout.
- **"Open in Word":** the app reloads the pane when Word saves, and the history takes a "Saved in Word" snapshot.
- **A staged change** is a Word tracked change whose author is the agent ("PatBeam agent", or "Claude" when the model name is known). Accept unwraps it; Reject removes it. Both are acts of the person, with a snapshot. The agent has no tool that accepts a change.
- **The agent never overwrites a `.docx`.** Today `write_docx` in `packages/patbeam-mcp/src/craft-tools.ts` writes any path and overwrites an existing file. It changes so that it refuses an existing file. Changes to an existing document go only through the new tool `propose_docx_changes`, which writes tracked changes. The history keeps the bytes from before in any case.

### Place links (between two panes)

- Two arrows on the divider go from the place in front in one pane to the matching place in the other.
- **Claim feature ↔ cited passage:** the claim tree comes from `patbeam-craft` (EN, DE and FR reference patterns, `02-architecture.md`, section 8.1). The cited passage is an anchor or a paragraph number (`[0042]`, `col. 4, l. 18–25`).
- **Numeral ↔ figure:** the parser finds "term + numeral" in the description and the numerals in the text of the drawing pages. A numeral that only exists as pixels (a scanned drawing) has no link, and the arrow says "No linked place here". The app never guesses.
- **Claims ↔ application as filed:** the same words in the two documents, with the rules of the basis check (no articles, no reference signs, no claims from after the filing). The arrow names the words when only a part of the text is there. With no selection, the place in front of a Word file is the paragraph on the screen.
- **Our own application ↔ D1:** links only through features and numerals that the person or the agent mapped (an annotation with two anchors). There is no automatic matching of parts between two different documents.

### Staged-change gate, filing pair, signing

- **The gate:** "Make filing pair" and "Sign" are off while a document in the act has a staged change of the agent. The button says why and links to the first change. The check is one function of `patbeam-craft` on the file bytes, not a UI flag.
- **The filing pair (EPO):**
  - The baseline is the version marked "Filed" in History, or a version the person picks.
  - Clean = the working `.docx` with every tracked change of the person accepted (the gate guarantees no change of the agent is left).
  - Marked-up = the change from the baseline to clean, written as explicit underline and strike-through in a derived `.docx`.
  - The builder checks that accepting all marks of the marked-up copy gives the clean text, character for character (the *T 0353/18* rule of `01-craft-research.md`). If not, nothing is made.
  - The PDFs: v1 asks the person to save both files as PDF in Word, then checks the two PDFs against the two texts (`02-architecture.md`, section 7.4, verify mode).
  - Word automation (PatBeam tells Word to save the two PDFs) is not in v1 (decided on 2026-12-19). It needs the macOS Automation consent and Windows COM, and it breaks across Word versions. Verify mode does not depend on Word: it checks what the person files.
  - The four files get the pointers of the job and one history snapshot.
- **Signing:** PatBeam does not sign with a certificate. Darkline does not do this either: its owner deferred PAdES signing on 2026-11-30. Signing belongs to PatLeap F56, which is specified and not built.
  - When PatBeam is connected to a PatLeap that has F56, "Sign" makes a Signature request through the PatLeap MCP door: a proposal that a person confirms in PatLeap. The sealed PDF comes back as a new file with a "Signed" snapshot.
  - Alone, the button is not shown. PatBeam offers no visual "signature" that looks like a real one.
## Darkline (optional, an MCP extension)

Darkline (`anomalyco/darkline`, Apache-2.0 or MIT) is a local PDF reader, editor, CLI and MCP server, written in Rust. The facts below were checked in its source at commit `e25e23d` (2026-12-19, release 1.1.1).

### Why it is not compiled into the Goose core

- **Its crates are not published.** `reader-core` does not exist on crates.io (checked 2026-12-19). A dependency would point to its Git repository, which gets a commit almost every day.
- **It builds differently.** Darkline uses Rust edition 2024 and toolchain 1.99.1. This repository uses edition 2021 and toolchain 1.99.0. Darkline also has its own Git dependencies and copied-in code. Each Darkline update could break the PatBeam build, and the fork surface of `PATBEAM.md` would grow.
- **Its viewer cannot go into the Electron app.** Darkline's UI (Rune) draws the whole app on its own canvas and has no API for a host page. The PDF pane stays on `pdfjs-dist` in any case.

### How PatBeam uses it

- **For the agent: an MCP extension.** The command is `darkline mcp --root <matter folder>`, a `stdio` extension of Goose. Its tools come from its CLI parser, and each result taken from a document starts with an "untrusted content" notice. `--root` keeps every read and write inside the matter folder.
  - **The confinement must follow the matter.** A Goose extension has fixed arguments, but the matter folder changes with each session. Without `--root`, Darkline confines itself to the MCP roots that the client sends, else to its working folder. Ticket 8 confirms which of the two Goose gives for the session's `working_dir`. If it gives neither, the workbench starts the extension for each matter with `--root <matter folder>`. Never `--allow-any-path`.
  - **Ticket 8 verification (2026-12-20):** Goose (`crates/oi-kit-agent/src/mcp/`) confines `stdio` MCP extensions to the session's matter folder via **both** process `cwd = <matterFolder>` (`stdio.rs:112-119`) and MCP `roots` (`list_roots` returning `file://<working_dir>` in `client.rs:347-373, 474-482`), and automatically restarts `stdio` extensions when `working_dir` changes (`mod.rs:158-173`). Therefore registering `darkline mcp` without `--allow-any-path` is automatically confined per matter.
  - The objection of `02-architecture.md`, section 3.3 (a second door past the walls and the log) is for the server of the firm app. It does not apply here: the matter folder is the attorney's own folder on the attorney's own machine.
- **For the app: the CLI.** The main process calls the `darkline` command with `--json` for three jobs:
  - OCR words of scanned pages (`ocr`), for text selection on scans,
  - the PDF compare of History (`diff`),
  - the formal checks of the filing pair PDFs: fonts embedded, A4, no encryption (`info`, `fonts`).

  `workbench/tools/darkline.ts` finds the command, reads its version, and keeps the schema names (`reader.<name>/1`) it was tested with.
- **Writes are safe by Darkline's own rule.** Its write tools never change an input file unless the call sets `in_place`. Without it, they write a new file, and they refuse a name that already exists (`apps/cli/src/mcp.rs`). This matches the rule of this ADR: the agent never overwrites a file.
- **The person approves each write.** In Smart Approve mode, Goose runs a tool marked read-only without asking and asks before any other tool (`crates/goose/src/permission/permission_inspector.rs`). Darkline marks `find` read-only. It marks each tool group (`pages`, `annotations`, `forms`, `content`, `redact`, `document`, `export`) as writing (`crates/mcp/src/pdf.rs`), so Goose asks before each call to a group, also when the call only reads (for example `annotations` with `op: list`). Ticket 8 counts these questions in real use. If there are too many, the fix is a Goose permission for each tool, not a change to Darkline. The tool call shows its arguments, so an `in_place: true` call is visible before the person says yes. The hidden history keeps the bytes from before every change in any case.

### What it gives, and what it must not do

| Darkline does | Darkline does not |
|---|---|
| OCR words with boxes for scanned pages | Make highlights or notes for the workbench: its `highlight` writes annotations into the PDF. Annotations stay in `.patbeam/annotations/` |
| PDF compare (words, moved blocks, a pixel compare for drawings) | Give the text that selection, anchors and place links use. That is the pdf.js text of the pane, so the app has one text source |
| Verified redaction, as a new file | Sign. Its owner deferred certificate signing (PAdES) on 2026-11-30 |
| Form filling of office forms, as a new file | Replace the PDF pane |
| The formal checks of the filing pair PDFs | Run when it is not installed: each use falls back as described above |

### How it gets onto the machine

- **v1:** the curated patent catalog of ADR 0001, decision 3 (`ui/desktop/src/components/extensions/patentExtensionsCatalog.ts`), gets one entry in the category `documents`: "Darkline — PDF tools: OCR, compare, redaction, forms", with an `install-template` for a `stdio` extension (command `darkline`, arguments `mcp`). If `darkline` is on the machine, one click adds the extension. If not, the entry links to Darkline's own signed, checksum-verified installer. PatBeam downloads no binary by itself.
- **Later, if attorneys use it:** bundle the `darkline` binary in the PatBeam installer. The OCR models (about 31 MB) download on first use, from Darkline's own release host, with their SHA-256 checked. In v1, Darkline is installed on demand from the catalog only (decided on 2026-12-19). Bundling waits for real use and needs the founder's word.

## Agent integration

- **Source chips.** A message of the agent that cites a passage contains a link `patbeam://open?doc=<relativePath>&sha=<sha256>&page=7&quote=<text>` (or `&para=<paraId>`, or `&anchor=<annotationId>`).
  - `extractMentionedFiles.ts` turns each link into a chip.
  - A click opens the document in the active pane (or beside it, with ⌥ click) and finds the quote on that page. The chip shows "not found" if the file changed and the quote is gone.
  - New tool of `patbeam-mcp`: `find_passage(file, quote, page?)`. It returns the link from the same pdf.js text that the renderer uses, so the agent cites places it really read.
- **`@agent` on an annotation.** "Ask the agent" on a selection or a box puts structured context into `ChatInput` through the existing `appendQuote` path:
  - a short readable block (`> quote` — `D1, p. 4`),
  - the line `[annotation a_01J… in D1 WO 2016-041573 A1.pdf, p. 4]`,
  - and, for a box, a PNG crop of the region as an image block. `acp/prompt.ts` already sends image blocks.

  The agent reads the full annotation with the new tool `read_annotation(id)`, which also gives the text around it. Plain text works with every provider. A later step can move this to an ACP `resource_link` block when the Goose ACP server accepts it (to be checked; `messageToAcpPromptContent` sends only text and images today). The answer goes to the chat and into the thread of the annotation.
- **Views made by the agent.** `create_app` (`crates/goose/src/agents/platform_extensions/apps.rs`) makes a single-file view with a `ui://apps/<name>` resource.
  - The workbench opens the result as a new tab, rendered by `McpAppRenderer`. This is the one case in which the agent adds a tab, and only because the person asked for the view.
  - A row of the view links back with `AppBridge` `openLink` to a `patbeam://open?...` link, which `handleOpenLink` routes into the panes.
  - The view stays in its sandbox, with no network and no file access.
- **"Keep".** Today `apps.rs` saves every view in one global folder (`Paths::in_data_dir("apps")`), so every view is already kept everywhere. The workbench needs two places:
  - a view of this matter: `<matter folder>/.patbeam/views/`, the default for a view made in a matter session,
  - and the kept library: the existing global folder, which "Keep" copies the view into.

  This is one small change in an upstream file: `apps.rs` gets an `AppStore` with two folders, picked by the session's `working_dir`. Its four tools stay the same. The change goes into the fork surface list of `PATBEAM.md`.
- **What the agent cannot do:** move or close a tab, change the layout, accept a change, make the filing pair, or sign. It can stage changes, write new files (never over an existing one), add annotations of its own (marked as the agent's), make views, and cite places.

## Consequences

- PatBeam gets one new folder of UI (`ui/desktop/src/workbench/`) and one new package (`packages/patbeam-craft/`).
- Upstream edits are four, and each goes into `PATBEAM.md`:
  - a prop on `ChatInput` that hides the branch and folder row,
  - one route in `handleOpenLink` of `McpAppRenderer`,
  - the `AppStore` in `apps.rs`,
  - the route swap in `App.tsx`.
- `patbeam-mcp` gets `propose_docx_changes`, `find_passage` and `read_annotation`, and `write_docx` refuses to overwrite an existing file.
- New dependency: `isomorphic-git` (MIT). Already present: `pdfjs-dist`, `mammoth`, `docx`. `mammoth` stays only for plain previews of files with no tracked changes.
- No new Rust dependency. Darkline is an optional extension and an optional command, never a crate of this workspace. The extension catalog gets one entry.
- Decided for v1 on 2026-12-19. The founder said "do the recommendations" for the four open points:
  1. **Shared matter folders: the history is per device.** The history store stays outside the matter folder. Settings and the History list say "Kept on this computer". A shared or exported history comes later, if a firm asks for it.
  2. **A resolved annotation stays as a quiet mark.** It is never deleted. It shows at its place and in the list "Resolved", and "Reopen" brings it back (`03-ui-ux-craft-v2.md` recommended this).
  3. **Word automation for the PDFs of the filing pair: later, not in v1.** v1 uses verify mode: the person saves the two PDFs in Word, and PatBeam checks them. Word automation stays in "After the eight tickets" of the tickets file.
  4. **Darkline: install on demand from the catalog in v1.** PatBeam downloads no binary by itself. Bundling the binary in the installer waits for real use.
- Open point for the founder (2026-12-19):
  1. **A mobile app.** Goose gives no mobile base today. goose Mobile (Android) is archived (`documentation/docs/experimental/goose-mobile.md`). Goose Desktop removed the tunnel that the goose-ios client used (`documentation/docs/experimental/remote-access/mobile-access.md`), and this fork has no tunnel code. If PatBeam gets a phone app, the recommended shape is the one of the Goose blog of 2026-01-20 (`documentation/blog/2026-01-20-goose-mobile-apps/index.md`): the phone is only a client of the agent on the attorney's computer. It speaks ACP over a secure connection, and the matter files never leave the computer. Jobs for the phone: check a long agent run, answer a question of the agent, read a document, accept or reject a staged change. Drafting stays on the desktop. Not in v1. It needs its own ADR: the secure connection (a firm VPN, or a relay), pairing a phone, and the walls of the matter on a lost phone.

## Superseded

| Date | Decision | Replaced by |
|---|---|---|
| 2026-12-16 | ADR 0001, decision 1: one 50/50 slide-over Document Sheet, no tab bars, no chat side panel | This ADR (2026-12-19): the agent is home, up to three panes with tabs, Matter › Job › chats |
| 2026-12-19 | `02-architecture.md`, section 6: a "prepared desk" and desk commands of the agent | Rule number one: no fixed workflow; the agent offers links and adds a tab only when asked |
