# ADR 0002 — Workbench tickets

- **For:** [ADR 0002 — The PatBeam Craft Workbench](0002-patbeam-craft-workbench.md)
- **Branch:** each ticket is one branch from `feat/patbeam-workbench` and one PR back into it (built in a fresh coding session, reviewed before opening the PR).
- **Date:** 2026-12-19.

## Locked Milestone Cut (2026-12-19)

Build **Milestone 1** first (5 pure-TypeScript tickets, zero Rust rebuilds, only 3 tiny upstream hooks: `App.tsx`, `ChatInput.tsx`, `McpAppRenderer.tsx`), pausing for a **founder feel-test** after **M1-T2** and after **M1-T5**:

| Milestone 1 Ticket | Maps to Below | Locked M1 Adjustments |
|---|---|---|
| **M1-T1** | Ticket 1 (Shell, matters & jobs) | Zero-friction default Job: opening a matter folder auto-creates a default Job so the attorney can chat or drop a PDF immediately, and create/rename Jobs anytime from `Matter › Job`. Keep upstream Goose UI files untouched/unmounted. |
| **M1-T2** | Ticket 2 (Panes, tabs, PDF & DOCX) | Up to **2 side-by-side document panes beside the agent** (3 columns total), moved via buttons/shortcuts (`Open beside`, `Figures`, swap panes, resize divider — no tab drag-and-drop in M1). DOCX is `mammoth` read-only preview + `"Open in Word"` with auto-reload on save. **→ Pause for Founder Feel-Test #1.** |
| **M1-T3** | Ticket 4 (Annotations, chips & Ask agent) | Full interactive PDF loop (text selection + figure-box PNG crop, `Comment` / `Ask the agent`, `Resolve`/`Reopen`, `patbeam://open` source chips, `find_passage` & `read_annotation`). Simple exact page+quote match in M1 (warn if file SHA changed; defer fuzzy cross-version re-anchoring to M2). |
| **M1-T4** | Ticket 7 — UI only (Agent views in tabs) | Pure TypeScript: agent-created Goose Apps open in `ViewTab` (`McpAppRenderer`) and `patbeam://open` links jump to the cited passage in the adjacent pane. Defer Rust `apps.rs` per-matter `AppStore` + `"Keep"` button to M2. |
| **M1-T5** | New (Embedded Web / PatLeap tab) | Lightweight sandboxed Electron browser pane kind (`WebTab` in `workbench/panes/kinds/` with persistent login partition `persist:patbeam-web`, URL bar, back/forward/reload, and `"Open PatLeap"` button) so PatLeap (or Espacenet / EPO Register) runs side-by-side with PDFs and chat while the agent makes changes via PatLeap MCP. **→ Pause for Founder Feel-Test #2.** |

**Milestone 2 (after M1 Feel-Test #2):** Ticket 3 (Hidden-Git file history + fuzzy PDF re-anchoring), Ticket 5 (Surgical OOXML `.docx` tracked changes + inline Accept/Reject), Ticket 6 (Deterministic claim/numeral/citation place-links), Ticket 7b (Rust `apps.rs` per-matter `AppStore` + `"Keep"`), and Ticket 8 (Staged-change gate, EPO filing pair, optional Darkline MCP/CLI, PatLeap F56 signing hook).

---

## Rules for every ticket

- **Rule number one: no fixed workflow.** No ticket adds a step, a wizard, a prepared screen, or an act of the agent that moves or closes a tab of the person.
- **Upstream Goose files:** edit only the four that ADR 0002 names (`ChatInput.tsx` prop, `McpAppRenderer.tsx` `handleOpenLink`, `apps.rs` `AppStore`, `App.tsx` route). Add each edit to the fork surface list in `PATBEAM.md` in the same PR.
- **No Git word in the UI.** No commit, branch, diff, repository, staging or merge in any visible text.
- **Copy:** plain and short, in the words of ADR 0002 (matter, job, chat, document, annotation, staged change, place link, view, arrangement).
- **Checks before the PR:** `cd ui/desktop && pnpm run typecheck && pnpm test`, the touched package's tests, and `cargo test -p goose` only when a Rust file changed.

### High-value tests only

Each ticket lists its tests. A test proves something an attorney relies on, or an invariant that keeps their work safe.

- **Allowed:** behavior through the public function or the real UI (Vitest on `patbeam-craft` functions with real `.docx`/`.pdf` fixtures; Playwright e2e in `ui/desktop/tests/e2e/` on a temporary matter folder), round trips, and invariants over many generated inputs.
- **Forbidden:** snapshot tests of components, assertions on CSS classes or DOM structure, tests that mock the module under test, tests of private helpers, tests that only repeat the implementation, and tests that pass with the feature removed.
- **Each invariant test names a calibration:** a wrong implementation it must reject (for example "an engine that rewrites the whole `document.xml` must fail the byte-identity test").

Fixtures: put real public files under `packages/patbeam-craft/fixtures/`. Use an EP A1 and its drawings, one claims `.docx` with numbering and a table, and one scanned page. Take public EP files from `flowleap-seed-firm`; no client data.

---

## Ticket 1 — The shell, matters and jobs

**Goal.** The attorney opens a matter folder and sees its jobs, starts a chat in a job, and comes back to the same job later. The agent is home; no documents yet.

**Scope.**
- **New:** `ui/desktop/src/workbench/WorkbenchShell.tsx` (top bar, left bar, agent panel, empty document area, layouts Agent / Both / Documents, agent panel side, ⌘ \\), `workbench/top-bar/MatterJobSelector.tsx` (matter, then job menu: jobs with date and counts, "New job", rename in place).
- **New:** `ui/desktop/src/matter/` in the main process: `matterStore.ts` (`.patbeam/matter.json`, `.patbeam/jobs/*.json`, atomic write by rename, a watcher), `personStore.ts` (`<app data>/jobs/<matterId>/<jobId>.json`: chats and arrangement). IPC in `main.ts` plus `preload.ts` (new channels only).
- **New:** `packages/patbeam-craft/` (package skeleton, Vitest) with `matter/schema.ts`: the zod schemas of matter, job and arrangement, with the F19 state names.
- **Reuse:** `ChatInput.tsx`, `MessageList.tsx` and the ACP session code. A new chat gets `working_dir` = matter folder, and its id goes into the person's job file.
- **Reuse:** `NavigationPanel.tsx` project grouping as the Matters list.
- **Upstream edits:** `App.tsx` (the `/` and `pair` routes render the shell) and a `ChatInput` prop that hides `GitBranchIndicator` and the folder picker.
- **Remove:** nothing yet.

**Invariants / do not.**
- Never write outside `.patbeam/` in a matter folder, and never rename or move an attorney's file.
- A job holds no date.
- The chats of a job live only in the person's app data, never in the matter folder.
- No first-run wizard. Opening a folder with no `matter.json` asks one question.

**Acceptance.**
- Open a folder, then "Use this folder as a matter", then "New job", then a chat. Quit and reopen: the same matter, job and chat show.
- Two jobs each keep their own chat in front.
- The branch pill and the folder picker do not show anywhere in the shell.
- At 474 px and 610 px nothing scrolls sideways.

**Tests.**
1. e2e: a matter with two jobs. Each job comes back with its own chat after a restart of the app.
2. Invariant: after any sequence of creates, renames and state changes (generated), the matter folder holds only the attorney's original files plus `.patbeam/**`. Calibration: a store that writes `jobs.json` at the folder root must fail.
3. Shared folder: two stores on one folder (two app-data dirs). Each sees the other's new job after the watcher fires. Neither sees the other's chats.

---

## Ticket 2 — Panes, tabs and the PDF and DOCX panes

**Goal.** The attorney opens the documents of a job side by side, in tabs, and finds the same arrangement when coming back. A message of the agent that names a file opens it.

**Scope.**
- **New:** `workbench/panes/` (up to 3 panes, tab strip, open, open beside, drag a tab to a pane, close, the divider), `workbench/files/FilesMenu.tsx` (⌘ P; "This job" and "Matter"; "Add to this job" and "Remove from this job" write pointers only).
- **New:** `workbench/pdf/PdfPane.tsx` from `components/workspace/PdfPreview.tsx`, read by a file URL from the main process (new IPC `open-matter-file-url`), with page navigation and zoom. "Figures" opens the same PDF again beside it, at the first drawing page.
- **New:** `workbench/docx/DocxPane.tsx`, a read-only preview for now (reuse `read-workspace-document` with `mammoth`). The review pane comes in ticket 5.
- **Reuse:** the Markdown and image views of `DocumentSheet.tsx` move into `workbench/panes/kinds/`.
- **New:** the arrangement is saved through `personStore.ts` on each change (debounced) and restored per job.
- **Reuse:** `GooseMessage.tsx` `onOpenDocument` now opens in the active pane.
- **Remove:** `components/workspace/DocumentSheet.tsx`, its import and state in `BaseChat.tsx`'s replacement path (the shell no longer renders `BaseChat`; `BaseChat.tsx` itself is not edited), and the "Files (N)" pill.

**Invariants / do not.**
- The panes never show a document of another matter.
- A missing or moved file leaves the arrangement with no error dialog.
- A fourth pane is never made: "Open beside" with three panes uses the pane on the other side.
- No PDF in an MCP App sandbox.

**Acceptance.**
- Open the communication, D1 and the claims. Put D1 beside the communication and D1's figures beside D1. Switch job and come back: the same panes, tabs and tab in front.
- A 300-page PDF shows its first page without waiting for the whole file.

**Tests.**
1. e2e: build a three-pane arrangement, restart the app, and get the same arrangement in the same job, while another job is unchanged.
2. e2e: delete one open file on disk, then reopen the job. The other tabs come back, and the missing one is gone with no error.
3. Invariant over generated sequences of open, open beside, move and close: never more than 3 panes, never an empty pane, and exactly one tab in front per pane. Calibration: a reducer that keeps an empty pane after its last tab closes must fail.

---

## Ticket 3 — Hidden file history

**Goal.** Every saved state of every document is kept. The attorney can compare and restore any version without losing one. No Git word shows.

**Scope.**
- **New:** `ui/desktop/src/history/` in the main process: `historyEngine.ts` on `isomorphic-git` (new dependency), with `gitdir` at `<app data>/history/<matterId>.git` and the matter folder as its working tree. Plus `watcher.ts` (3 s stable, Word lock files), the IPC `history-list`, `history-read-version`, `history-restore`.
- **New:** `packages/patbeam-craft/history/labels.ts` (the label and trailers for each kind of snapshot) and `history/ignore.ts` (tracked extensions, the 200 MB limit, the ignored names).
- **New:** `workbench/history/HistoryList.tsx` (date, label, who; "Compare with now"; "Restore") and a text compare for PDF and Markdown (the DOCX compare comes with ticket 5). This in-app PDF compare is the default and stays the fallback. Ticket 8 adds Darkline `diff` when the command exists. Do not call Darkline in this ticket.
- **Snapshot moments in this ticket:** saved on disk, first open, restore (with "Before restore"). The later tickets add theirs: agent writes in ticket 5, accept and reject in ticket 5, filing pair and signed in ticket 8.

**Invariants / do not.**
- Never write a `.git` folder or any other file into the matter folder.
- Never call a system `git` binary.
- Restore only adds versions: no reset, no checkout of the whole folder, no branch, no history rewrite.
- A file of 200 MB or more is listed as "not kept" and never blocks a save.

**Acceptance.**
- Save the claims in Word three times. History shows three "Saved in Word" rows. Restore the first one: the file has the first content, and History shows five rows (three saves, "Before restore", "Restored …").
- The matter folder contains no new file or folder.
- Settings and the History list say "Kept on this computer". Settings shows the size of the matter's history.

**Tests.**
1. Round trip with a real `.docx` and `.pdf`: for any generated sequence of saves and restores, each version that was ever saved can be read back byte-identical, and restore never shortens the list. Calibration: an engine that restores by `checkout` of an old commit (moving HEAD back) must fail.
2. The matter folder after 50 snapshots has exactly the same list of files as before the first snapshot.
3. A `.docx` save while Word holds `~$Claims.docx` makes one snapshot after the lock goes, not one per write.

---

## Ticket 4 — Annotations, source chips and "Ask the agent"

**Goal.** The attorney selects text or draws a box on a figure and comments or asks the agent. The agent's answer cites places that open with one click.

**Scope.**
- **New:** `packages/patbeam-craft/anchors/`: the anchor shape (`02-architecture.md`, section 4.1) and quote matching (exact, then near in the same page area) over a page text plus its item boxes.
- **New:** `workbench/pdf/Overlay.tsx` (selection from pdf.js text content, a drawn box, the marks, the "not found in this version" state) and `workbench/annotations/` (the one menu "Comment" / "Ask the agent", the thread, resolve and reopen, the list "Resolved"; files in `.patbeam/annotations/`).
- **"Ask the agent" fills `ChatInput` through `appendQuote`:** the quote, the line `[annotation <id> in <file>, p. <n>]`, and for a box a PNG crop as an image block. Make the smallest change that lets `appendQuote` carry an image, and only if `ChatInput` needs it.
- **New tools in `packages/patbeam-mcp/src/craft-tools.ts`:**
  - `find_passage(file, quote, page?)` returns a `patbeam://open?...` link. It uses pdf.js text, the same source as the renderer.
  - `read_annotation(id)` returns the annotation, its thread and the text around it.
- **Extend:** `components/workspace/extractMentionedFiles.ts` and the chip rendering in `GooseMessage.tsx` turn `patbeam://open` links into source chips that open at the place.

- **Scanned pages:** a box annotation works with no text. Text selection on a scan waits for OCR words: Darkline `ocr` comes with ticket 8. The `ocr` tool of `patbeam-mcp` (Mistral OCR) runs only after a question, because it sends the page out of the machine.

**Invariants / do not.**
- The PDF file is never changed by an annotation.
- An anchor never moves to a different passage silently: if the quote is not found in the current version, it says so.
- An annotation of the agent shows that it is the agent's.
- Resolve never deletes an annotation. A resolved annotation stays at its place as a quiet mark and in "Resolved", with its whole thread.

**Acceptance.**
- Select a sentence in D1, choose "Ask the agent", and ask a question. The answer cites `[0042]` as a chip. The chip opens D1 at that passage, beside the claims.
- A box on Fig. 3 sends the crop.
- Close and reopen the app: the annotations are at the same places.
- Resolve an annotation: it shows as a quiet mark and in "Resolved". "Reopen" brings it back with its thread.

**Tests.**
1. Anchor round trip on the fixture EP A1, for generated selections over many pages: make an anchor, then find it in the same file. It must return the same page and quads. Calibration: matching by quote alone with no page or context must fail on the fixture's repeated phrases.
2. Changed file: an anchor whose quote was deleted in the new version reports "not found". An anchor whose paragraph moved down the page is found at its new place.
3. e2e: select, ask the agent (with a recorded agent fixture, as `tests/e2e/basic-mcp.ts` does), then click the source chip. The right document opens at the right page.
4. For any generated sequence of comments, replies, resolves and reopens, the set of annotation ids never gets smaller, and each thread keeps every message in order. Calibration: a store that deletes the file on resolve must fail.

---

## Ticket 5 — Staged changes in `.docx`

**Goal.** The agent proposes changes to a Word file as native tracked changes. The attorney accepts or rejects each one at its place in PatBeam, or in Word. The agent can never overwrite a document.

**Scope.**
- **New:** `packages/patbeam-craft/ooxml/`:
  - read paragraphs with `w14:paraId`, text hash and runs,
  - `proposeChanges(docx, changes[], author)` writes `<w:ins>`, `<w:del>` and comments only inside the touched paragraphs,
  - `accept(docx, ids)`, `reject(docx, ids)`, `pendingByAuthor(docx, author)`,
  - `redlineModel(docx)` for the pane.
- **New:** `workbench/docx/ReviewPane.tsx` replaces the read-only preview of ticket 2: insertions, deletions and comments at their place, each change with Accept and Reject and its author. "Open in Word" with reload on save.
- **New tool:** `propose_docx_changes(file, changes[])` in `patbeam-mcp`, with `{ paraId, baseTextHash, operations }`. It refuses a change whose base text changed.
- **Change:** `write_docx` refuses an existing path, with a message that names `propose_docx_changes`.
- **History snapshots:** "Claude staged N changes", "You accepted N changes", "You rejected N changes". Plus the DOCX compare in History (paragraphs matched by `paraId`, then words).

**Invariants / do not.**
- Outside the touched paragraphs, every part of the `.docx` zip and every other paragraph stays byte-identical.
- The agent has no tool that accepts or rejects.
- No file is ever replaced by a newly generated one.
- A paragraph with fields, content controls or a section break is refused, with the reason, not patched.

**Acceptance.**
- The agent stages a change to claim 1. It shows with Accept and Reject.
- The same file opened in Word shows the change as a tracked change by the agent, with no repair message. Test this by hand on Windows and macOS, and record the result in the PR.
- Accept in PatBeam: Word shows the accepted text.

**Tests.**
1. Byte identity: for generated change sets on the fixture claims `.docx`, unzip before and after. Each zip entry other than `word/document.xml` (and `comments.xml` when a comment was added) is byte-identical, and so is each untouched paragraph. Calibration: an engine that parses and re-serializes the whole XML must fail.
2. Accept and reject laws: accept-all after propose gives the proposed text, and reject-all after propose gives the original document text exactly. Calibration: a reject that leaves an empty run or a stray `<w:del>` must fail.
3. Overwrite guard: `write_docx` on an existing path fails, and the file and its history are unchanged.
4. A stale change (base text edited in Word in between) is refused and reported, never applied to the wrong text.

---

## Ticket 6 — Place links: claims, citations, numerals, figures

**Goal.** With two documents side by side, one click on the divider goes from a claim feature to the cited passage, or from a numeral in the text to the numeral in a figure, and back.

**Scope.**
- **New:** `packages/patbeam-craft/claims/` (split claims; EN, DE and FR references; a graph with several parents; "not parsed" instead of a guess) and `numerals/` ("term + numeral" in the description; consistency flags: one numeral with two terms, one term with two numerals; numerals in the text of drawing pages).
- **New:** `packages/patbeam-craft/citations/` (parse `D1, [0042]`, `col. 4, l. 18–25`, `Fig. 3`, `p. 5, l. 12–15` into a target place).
- **New:** `workbench/panes/PlaceLink.tsx` (the two arrows on the divider; "No linked place here" when nothing matches) and the resolver over the claim tree, citations, numerals and annotations with two anchors.

**Invariants / do not.**
- No link is guessed: a numeral that exists only as pixels has no link.
- A link between our application and D1 exists only where a person or the agent mapped it.
- No change to any file.

**Acceptance.**
- Claims beside the communication: the arrow from feature 1c goes to the passage of D1 that the examiner cited.
- The application beside its own figures: the arrow from "pad (14)" lights numeral 14 in Fig. 2, and back.

**Tests.**
1. Claim parser on the claims of the fixture files and of 20 seed-firm documents: each dependency matches a hand-checked list. Unknown phrasing gives "not parsed", never a wrong parent. Calibration: a parser that treats "claims 1 to 3" as only claim 1 must fail.
2. Citation parser: each form in the list above resolves to the right page or paragraph of the fixture D1.
3. e2e: the two arrows go to the right places in both directions on the fixture pair.

---

## Ticket 7 — Views made by the agent as tabs, and "Keep"

**Goal.** The attorney asks for a view (for example "claim 1 against D1, feature by feature"). It opens as a tab, a row in it opens the passage beside it, and "Keep" saves it for other matters.

**Scope.**
- **Upstream edit:** `crates/goose/src/agents/platform_extensions/apps.rs` gets an `AppStore` with two folders: `<matter folder>/.patbeam/views/` when the session's `working_dir` is a matter, else the global folder. Its tools (`list_apps`, `create_app`, `iterate_app`, `delete_app`) keep their names and inputs. `list_apps` lists both folders with their place.
- **Upstream edit:** `ui/desktop/src/components/McpApps/McpAppRenderer.tsx` `handleOpenLink` routes `patbeam://open?...` into the panes. Any other link goes to `openExternal` as today.
- **New:** `workbench/panes/kinds/ViewTab.tsx` hosts `McpAppRenderer` filling the pane, with "Keep" (copy into the global folder) and "Kept" state. A view that the agent creates in the current chat opens as a new tab in the active pane. No existing tab moves or closes.

**Invariants / do not.**
- A view keeps the sandbox, the CSP and the bridge of `McpAppRenderer`. No file access, no network, no direct read of matter files.
- A view of one matter never shows in the list of another matter unless it was kept.

**Acceptance.**
- Ask for the claim chart. It opens as a tab.
- A row opens D1 at `[0042]` in the pane beside it.
- "Keep", then open another matter: the view is in its list.
- In a third matter, a view that was not kept is absent.

**Tests.**
1. Rust: a session whose `working_dir` is a matter stores a new app in that matter's `.patbeam/views/`. A session outside any matter stores it in the global folder. `list_apps` shows each in the right place. Calibration: the current behavior (always global) must fail the first case.
2. e2e: a `patbeam://open` link from inside the view opens the passage in the workbench, and an `https://` link goes to the system browser, never into a pane.

---

## Ticket 8 — The staged-change gate, the filing pair, Darkline and the signing hook

**Goal.** The attorney makes the EPO filing pair from the job's claims in one act, with a guarantee that the clean and the marked-up copy agree. Nothing can be filed or signed while a change of the agent is still staged.

**Scope.**
- **New:** `packages/patbeam-craft/filing/`:
  - `gate(files)` uses `pendingByAuthor` for the agent,
  - `buildPair(baseline, working)` gives clean = all changes of the person accepted, and marked-up = the change from the baseline to clean as explicit underline and strike-through,
  - `selfCheck` means accepting all marks of the marked-up copy gives clean, character for character,
  - `verifyPdf(pdfText, docxText)` compares a PDF with its source text.
- **New:** `workbench/filing/MakeFilingPair.tsx` (the baseline picker defaults to the version marked "Filed" in History; the result is two `.docx` files; then "Save both as PDF in Word" and drop the PDFs to verify) and the History snapshot "Filing pair made" with the mark "Filed" on the source version.
- **New:** Darkline as an optional MCP extension (ADR 0002, "Darkline"):
  - one entry in `ui/desktop/src/components/extensions/patentExtensionsCatalog.ts`: category `documents`, an `install-template` for a `stdio` extension (command `darkline`, arguments `mcp`). If the command is absent, the entry links to Darkline's own installer. PatBeam downloads no binary.
  - confirm how Goose confines the extension to the session's matter folder: through MCP roots, or the process's working folder. If neither, start it for each matter with `--root <matter folder>`. Write the finding into ADR 0002 in the same PR.
- **New:** `workbench/tools/darkline.ts` in the main process. It finds the `darkline` command and its version, and runs `--json` commands for three jobs:
  - the formal checks of the filing pair PDFs (`info`, `fonts`: fonts embedded, A4, no encryption),
  - the PDF compare of History (`diff`),
  - OCR words for selection on scanned pages (`ocr`).

  It falls back to the in-app checks of tickets 3, 4 and 8 when the command is absent, or when its schema names differ from the ones it was tested with (`reader.<name>/1`).
- **New:** `workbench/signing/SignButton.tsx`. It is shown only when PatBeam is connected to a PatLeap whose MCP door offers the signing command (F56). It then makes a Signature request there as a proposal. It is never shown alone, and offers no visual signature.

**Invariants / do not.**
- "Make filing pair" and "Sign" are off while any file of the act holds a staged change of the agent. The gate reads the file bytes, not UI state.
- The pair is never written if `selfCheck` fails.
- Nothing is sent out of the machine without the person's act.
- No certificate signing in PatBeam.
- **Darkline:**
  - It is never required: each feature works without it.
  - It never gets `--allow-any-path`.
  - Its `highlight` is never used for workbench annotations.
  - Its text never feeds selection, anchors or place links.
  - No Rust crate of Darkline enters this workspace.

**Acceptance.**
- With one staged change open, "Make filing pair" is off and links to the change. Accept it, and the button turns on.
- The pair is made. Word opens both files with no repair message.
- Two PDFs saved from Word verify. A PDF with one word changed fails and names the paragraph.
- **Darkline:**
  - With `darkline` installed, the catalog entry adds the extension in one click.
  - The agent can OCR a scanned page of D1, and the PDF checks report fonts, page size and encryption.
  - With `darkline` removed, the same flows work with the in-app fallbacks, and nothing shows an error.
  - Record in the PR how many approval questions one real reply session asked through Darkline tool groups (ADR 0002 says each group call asks).

**Tests.**
1. Pair law, over generated amendment sets on the fixture claims: accepting all marks of the marked-up copy gives the clean copy, character for character. The marked-up copy shows every inserted and deleted word against the baseline. Calibration: a builder that drops a deletion of fewer than 6 characters must fail.
2. Gate: for any `.docx` with at least one pending change by the agent author, `gate` refuses. With zero, it passes, regardless of the person's own tracked changes. Calibration: a gate that checks only the UI's staged-change list must fail when the change was staged by the MCP tool with the pane closed.
3. Verify: the fixture PDFs pass. A PDF with one changed, added or missing word fails and names the paragraph.
4. Darkline confinement, with the real `darkline` binary in CI when available (skipped with a clear reason when not):
   - The extension started for matter A refuses to read a file of matter B.
   - A write call with no `output` and no `in_place` is refused.
   - A call with `output` set to an existing file is refused.
   - Calibration: an extension started with `--allow-any-path`, or with no root, must fail the first check.
5. Fallback: with `darkline` absent from `PATH`, the PDF compare of History and the filing-pair checks give the same verdict on the fixtures as with it.

---

## After the eight tickets

- Not in these tickets: the USPTO mode (37 CFR 1.121 markup), auxiliary requests that inherit from the main request, the Rule 71(3) text compare, the verbatim basis check of Art. 123(2) (`01-craft-research.md`, section 4), a sync with PatLeap, Word automation for the PDFs (later, decided on 2026-12-19), a shared or exported history (later, decided on 2026-12-19), the bundled `darkline` binary (later, decided on 2026-12-19), and a mobile app (an open point of ADR 0002). Each one needs its own decision.
- One founder check after ticket 2 and one after ticket 5: a feel test of the real page against the v3 mockup.

---

## Feel-Test #2 UI Polish Backlog (2026-12-20)

Tracked from live macOS feel-test on `feat/patbeam-m2-feel-fixes` (deferred for a dedicated UI polish pass):

- [ ] **History `"Kept on this computer"` pill overflow** (`ui/desktop/src/workbench/history/HistoryPanel.tsx:125-133`): text wraps onto two lines and spills outside the fixed `h-[22px]` pill next to the matter disk-size label. Fix: add `flex-wrap` to the metadata row and `whitespace-nowrap shrink-0` (or `min-h-[22px] py-0.5`) to the pill.
- [ ] **Top-bar matter title / macOS traffic-light clearance** (`ui/desktop/src/workbench/WorkbenchShell.tsx:1888`, `MatterJobSelector.tsx`): `pl-[78px]` sits too close to the macOS green full-screen button and long matter titles can collide or crowd the controls. Fix: increase macOS non-fullscreen left clearance and enforce `min-w-0 truncate` on the matter/job breadcrumb.
- [ ] **PDF toolbar `"Annotations"` button clipped in narrow panes** (`ui/desktop/src/workbench/pdf/PdfToolbar.tsx`, `WorkbenchShell.tsx`): when two panes + Agent + a right drawer are open together, the PDF toolbar overflows right and `"Annotations"` gets clipped behind the drawer. Fix: make secondary toolbar buttons compact (`@container` icon-only below breakpoint, matching `Figures`/`Box` responsiveness) and ensure `min-w-0` / overflow handling so `"Annotations"` stays reachable at all pane widths.
- [ ] **Resizable Agent panel & right drawer** (`ui/desktop/src/workbench/WorkbenchShell.tsx`): left Agent panel and right-side drawers (History / Annotations / Filing pair) currently use fixed widths; add drag-resize handles with sensible min/max bounds persisted in the per-person arrangement.
