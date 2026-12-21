---
name: spec-quality-check
description: "Pre-filing and pre-response specification and claim QA for .docx and PDF applications: antecedent basis, claim dependency integrity, reference-numeral consistency, Art. 84/§112(b) clarity, patent profanity, and optional darkline PDF preflight. Use before filing or submitting claim amendments."
metadata:
  last_verified: "2026-12-21"
  freshness_window: "180d"
  jurisdictions: "EPO, USPTO, DE, PCT"
---

# Specification & Claim Quality Check

Run a structured, multi-pass formal and substantive quality audit on a draft patent specification, claim set, or response (`.docx` or PDF) before filing or office-action submission, and stage any attorney-approved fixes strictly as native Word tracked changes via `propose_docx_changes`.

> **Reference guide:** Load `spec-quality-check/references/qa-checklist.md` via `load_skill` for the full six-pass defect taxonomy, EP/US rule differences, patent-profanity replacement table, and optional `darkline` MCP PDF preflight criteria.

## Step 1: Ingest Documents, Coverage & Jurisdiction Posture

1. **Read the exact source files:**
   - For `.docx` drafts: call `read_docx` to retrieve paragraph IDs, text, and paragraph hashes (required later for safe `propose_docx_changes`).
   - For PDF applications, drawings, or office-ready filings: call `read_pdf`, verify every cited defect passage with `find_passage` to emit clickable `patbeam://open` links, and check any attorney comments with `read_annotation`.
   - For drawing consistency when local drawings are absent from a `.docx`, ask whether a drawings PDF is in the matter folder (or inspect figures via `read_pdf` / `get_patent_image` if checking a published filing).
2. **State exact read coverage upfront:** e.g., `Checked: Claims 1–18, Description pp. 1–24, Abstract; Drawings PDF not provided (numeral-to-figure cross-check skipped)`.
3. **Lock jurisdiction posture (never cross-contaminate):**
   - **EP / DE / PCT:** Rule 43(7) EPC parenthetical reference numerals in claims, Rule 43(1) two-part form (when appropriate), Rule 43(2) single independent claim per category (unless exception applies), multi-dependent claims permitted, SI units (Rule 49(10) EPC), abstract <=150 words with main figure & numerals (Rule 47 EPC).
   - **USPTO:** Reference numerals generally omitted from claims unless requested; Jepson two-part form creates implied prior-art admission risk; **35 U.S.C. §112(e) bars multiple-dependent claims depending on another multiple-dependent claim**; watch §112(f) means-plus-function triggers ("means for", nonce words like "module/unit/mechanism for").

*Done when:* Source paragraphs/pages are read, coverage is declared, and target jurisdiction rules are locked.

## Step 2: Run the Six QA Passes

Load `spec-quality-check/references/qa-checklist.md` and run every pass methodically (over-flag borderline issues inline with `[review]` rather than missing a filing defect):

1. **Pass 1 — Antecedent Basis & Claim Terminology**
   - Verify every definite reference (`the X`, `said X`, `each X`, `such X`) has a clear prior indefinite introduction (`a/an X`, `plurality of Xs`) in the same claim or an unbroken parent chain.
   - Catch singular/plural drift, inconsistent labels for the same element across independent and dependent claims, and claim terms absent from or contradicted by the description.
2. **Pass 2 — Claim Dependency Graph & Category Integrity**
   - Verify sequential numbering (no gaps/duplicates), valid parent references (no forward, self, circular, or out-of-range dependencies), and category alignment (e.g., method claim depending on apparatus claim without proper bridging language).
   - Check jurisdiction-specific limits (US §112(e) multiple-on-multiple bar; EPO Rule 43(2) multiple independent claims per category; excess-claim-fee thresholds: EPO >15, USPTO >20 total / >3 independent).
3. **Pass 3 — Reference-Numeral Consistency (Concordance Audit)**
   - Build a strict **one numeral <-> one technical term** concordance across description, brief description of drawings, abstract, claims (if EP/DE/PCT), and drawings (if provided).
   - Flag: (a) same numeral assigned to two different parts, (b) same part given two different numerals, (c) numerals appearing in text without figure support (or vice versa), and (d) mismatched figure numbering (`Fig. 3` vs. `FIG. 3A`).
4. **Pass 4 — Clarity, Definiteness & Formal Structure (Art. 84 EPC / 35 U.S.C. §112(b))**
   - Flag undefined relative terms ("substantially", "about", "thin", "high", "near", "optimal") lacking a specification benchmark or range.
   - Flag result-to-be-achieved functional claiming, circular definitions, unverified trademarks/proprietary product names used as claim limitations, and contradictions between claims and description (e.g., description states feature X is optional while claim 1 requires it, or vice versa — watch EPO Art. 84 description-adaptation issues).
   - Check required sections (title, technical field, background, summary, brief description of drawings, detailed description, claims, abstract <=150 words).
5. **Pass 5 — Patent Profanity & Scope-Narrowing Admissions**
   - Scan description, summary, and background for scope-limiting traps: `"essential"`, `"critical"`, `"must"`, `"necessary"`, `"solely"`, `"only"`, `"vital"`, `"crucial"`, `"always"`, `"never"`, `"the present invention is / requires"`, and unnecessary disparagement of prior art or alternative embodiments.
   - Suggest safe, non-limiting replacements for every hit.
6. **Pass 6 — Optional PDF Filing Preflight (`darkline` MCP)**
   - **If** the `darkline` MCP server is connected and a PDF filing is in scope, run PDF preflight checks (embedded fonts, A4 vs. US Letter page dimensions & margins, zero encryption/password locks, clean black-and-white drawing legibility / DPI, selectable text layer).
   - **If** `darkline` is not connected, silently note `PDF technical preflight skipped (darkline MCP not connected)` without failing the audit.

## Step 3: Present Findings by Severity

Deliver a clear, actionable report directly in your reply:

1. **Audit Summary & Read Coverage:** files checked, jurisdiction posture, defect counts (`Blocker`, `Substantive [review]`, `Minor / Polish`), and skipped checks (e.g., drawings not provided or `darkline` absent).
2. **Defects Table (grouped by severity):**
   - Severity | Pass | Location (`Para ID` or clickable `patbeam://open` link) | Verbatim Excerpt | Issue & Statutory/Rule Basis | Proposed Fix.
3. **Reference-Numeral Concordance Anomalies** (only anomalies + brief verification summary; include full concordance table if requested).
4. **Claim Dependency Tree Summary** (highlighting any broken/illegal dependencies and fee-threshold counts).
5. **Optional Interactive View:** offer `create_app` to display a filterable QA Issue Tracker & Numeral Concordance View with clickable `patbeam://open` links.

## Step 4: Stage Approved Fixes Safely

- **Never overwrite or silently modify an existing `.docx` file.**
- When the attorney approves specific fixes (or explicitly asks you to stage clean-up edits on a `.docx`), call `propose_docx_changes` using the exact paragraph IDs and hashes from `read_docx` so every edit appears as a native Word tracked change in the Review pane.
- Use `write_docx` only if asked to generate a brand-new QA report document.

## What This Skill Does Not Do

- Does **not** overwrite or silently modify existing `.docx` files — edits are staged strictly as tracked changes via `propose_docx_changes` for attorney acceptance/rejection.
- Does **not** perform a full Art. 123(2) EPC / 35 U.S.C. §112(a) added-matter audit against an original priority filing (use `amendment-basis-audit` for verbatim original-basis verification).
- Does **not** conduct prior-art searching or assess substantive patentability under Art. 54/56 or §§102/103.
- Does **not** guarantee formal acceptance by the EPO, USPTO, DPMA, or PCT Receiving Office — final pre-filing review remains with qualified patent counsel and formalities staff.
