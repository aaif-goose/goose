---
name: claim-chart
description: "Build structured element-by-element patent claim charts for prior-art, invalidity, or infringement mapping. Confirms the [1p][1a][1b] claim parse before mapping, flags structural cognates as construction-dependent, charts every dependent claim in full, emits verified patbeam://open links, and builds optional interactive Views."
metadata:
  last_verified: "2026-12-21"
  freshness_window: "365d"
  jurisdictions: "EPO, USPTO, DE, PCT"
---

# Patent Claim Chart

Structured element-by-element mapping of patent claims against prior-art references (novelty, inventive step / obviousness, invalidity) or target products/standards (infringement / EoU screening).

> **Two Iron Rules of Claim Charting**:
> 1. **Confirm the `[1p][1a][1b]` claim parse before mapping** — boundary choices drive the entire chart.
> 2. **Execute, don't gesture** — chart **every** requested independent AND dependent claim in full. Never write *"Claims 4–9 mirror Claims 1–3"*, *"see above"*, or *"similarly disclosed"*.

## Reference Module (Load Before Pass 1)

Load the claim-parsing, cognate, and status-taxonomy rules before decomposing claims:
- `load_skill(name: "claim-chart/references/claim-parse-and-cognates.md")` — `[1p][1a][1b]` numbering rules, preamble limiting triggers, open/closed transitions, §112(f) triggers, Markush/Jepson/product-by-process rules, cognate mapping table (defaulting to `CONSTRUCTION-DEPENDENT [review]`), and status definitions.

---

## Pass 1 — Mode Lock & Mandatory `[1p][1a][1b]` Claim-Parse Confirmation Gate

1. **Read annotations first**: If invoked from `[annotation <id> in <doc>, p. <page>]`, call `read_annotation` first.
2. **Lock mode, jurisdiction & construction standard**:
   - **Mode**: Prior-Art / Validity (claim vs. D1/D2...) **OR** Product / Infringement Screening (claim vs. product docs/standard/spec).
   - **Jurisdiction & claim-construction lens**:
     - EPO examination/opposition: ordinary skilled meaning consulting description & drawings (**G 1/24**);
     - USPTO prosecution: Broadest Reasonable Interpretation (**MPEP 2111**) + **§112(f)**;
     - US litigation/infringement: *Phillips* ordinary and customary meaning (note if no Markman order exists);
     - DE infringement/nullity: PatG §14 / Art. 69 EPC technical-functional reading.
3. **Retrieve verbatim claim text**:
   - Read claims from local matter files (`read_pdf`, `read_docx`) or EPO OPS / USPTO ODP tools. Preserve exact publication number and **kind code** (`A1` vs. `B1` — never conflate published application claims with granted claims!).
   - Load `claim-chart/references/claim-parse-and-cognates.md`.
4. **Produce the `[1p][1a][1b]` Claim Parse**:
   - Decompose every requested independent and dependent claim into numbered elements (`[1p]` preamble, `[1a]`, `[1b]`, ..., `[2a]` inheriting `[1p]–[1n]`), quoting **verbatim**.
   - Flag inline with `[review]`: (a) potentially limiting preambles, (b) closed/partially-closed transitions (`consisting of`, `consisting essentially of`), (c) US §112(f) means-plus-function / nonce triggers, (d) Markush / Jepson / product-by-process forms, and (e) key claim terms likely to be disputed.

> **Mandatory Confirmation Gate (STOP BEFORE MAPPING)**: Present the numbered `[1p][1a][1b]` claim parse and ask the attorney to confirm or adjust limitation splits and target claim scope before proceeding to Pass 2.
> *(Exception: If the attorney already supplied a pre-numbered parse or explicitly instructed "parse and chart in one go", display the parse clearly at the top of the reply, flag any ambiguous splits with `[review]`, and proceed directly to Pass 2.)*

---

## Pass 2 — Element-by-Element Mapping (Every Limitation, Every Dependent Claim)

1. **Inspect target evidence honestly**:
   - Read local prior-art PDFs, product manuals, standards, or datasheets via `read_pdf` / `read_docx`; fetch external patents/NPL via EPO OPS, USPTO ODP, or OpenAlex tools.
   - State exact read coverage (`Read: D1 pages 1–18 of 18; D2 claims & abstract only — description not served`).
   - For prior-art charts, verify and state each reference's publication/effective filing date against the patent's critical date before calling it "prior art".
2. **Chart every single limitation in full**:
   - Process every element of every independent claim AND every dependent claim (explicitly noting inherited parent elements and mapping each added dependent limitation in its own row).
   - **Quote verbatim** from the evidence source. For local matter PDFs, verify every quoted passage with `find_passage` and attach its clickable `patbeam://open?...` link. Never guess page numbers or fabricate quotes.
3. **Assign an exact Status per limitation** (from `references/claim-parse-and-cognates.md`):
   - `MET / DISCLOSED (Literal)`
   - `IMPLICIT / INHERENT [review]`
   - `CONSTRUCTION-DEPENDENT [review]`
   - `COMBINATION ONLY (D1+D2)` *(inventive step / obviousness charts ONLY — never novelty!)*
   - `MISSING / GAP`
   - `UNVERIFIED (Evidence Missing)`
4. **Enforce the Cognate Rule**:
   - Whenever the reference or product uses a **cognate term** instead of the verbatim claim term (e.g., *clip* vs. *fastener*, *coating* vs. *layer*, *controller* vs. *processor*, *adjacent* vs. *contacting*, *bus* vs. *network*), **default to `CONSTRUCTION-DEPENDENT [review]`**, state the exact textual delta, and explain what claim-construction finding is needed to bridge it.
5. **Run a separate Arrangement / Combination Check**:
   - Confirm whether all mapped elements appear **arranged as claimed in a single embodiment** (required for novelty / literal infringement), or only across separate embodiments/references (requiring a PSA could-would or *KSR* motivation analysis — strictly separate novelty from inventive step/obviousness!).

---

## Pass 3 — Synthesis, Interactive View & Word Delivery

1. **Deliver complete analysis in the reply**:
   - **Executive Rollup Table**: Per-claim status summary (`Claim | Type | Literal / Implicit / Construction-Dep / Gap counts | Overall Posture`).
   - **Full Element-by-Element Claim Chart**: `ID | Verbatim Claim Element | Evidence Quote & Citation (patbeam://open) | Status & Technical Reasoning`.
   - **Gaps & Construction-Dependent Ledger**: Consolidated table of every `MISSING / GAP` and `CONSTRUCTION-DEPENDENT [review]` limitation for rapid attorney review.
   - **Arrangement & Combination Note**: Single-embodiment verification (and motivation/PSA pointer check if multi-reference).
   - **Brief Disclaimer**: Analytical mapping for qualified patent counsel review; not a legal infringement or validity opinion.
2. **Interactive Claim Chart View (Recommended for multi-claim or multi-reference charts)**:
   - Offer (or build when requested) a matter-scoped interactive View via `create_app` / `iterate_app` featuring filterable status pills (`All`, `Met`, `Construction-Dependent`, `Gap`) and clickable `patbeam://open?...` links on every local evidence citation so the attorney can click any cell to jump straight to that passage beside the View.
3. **Word Export (when requested)**:
   - Use `write_docx` for a brand-new claim chart document, or `read_docx` + `propose_docx_changes` to stage tracked changes into an existing chart `.docx`.

---

## Self-Validation Checklist

- [ ] `[1p][1a][1b]` claim parse was confirmed (or explicitly shown with `[review]` boundary flags).
- [ ] Every independent AND every dependent claim requested is charted in full (zero "mirrors claims X–Y" shortcuts).
- [ ] All structural/functional cognates are defaulted to `CONSTRUCTION-DEPENDENT [review]`, not quietly marked literal.
- [ ] Arrangement / single-embodiment integrity is checked separately from per-element presence; novelty is kept strictly separate from inventive step/obviousness.
- [ ] Every local PDF quote was verified via `find_passage` with a clickable `patbeam://open?...` link; publication kind codes (`A1` vs `B1`) are preserved.
- [ ] Prior-art dates were verified against the critical date before calling any reference "prior art".

## What This Skill Does Not Do

- **Does not render formal legal opinions** on patent infringement, validity, or enforceability.
- **Does not skip dependent claims** or collapse claim sets with shorthand like "see above" or "similarly disclosed".
- **Does not fabricate missing product telemetry, tear-down evidence, or undisclosed prior-art details** — missing proof is explicitly marked `UNVERIFIED (Evidence Missing)`.
- **Does not silently equate cognate terms** to literal matches without flagging `CONSTRUCTION-DEPENDENT [review]`.

---

End substantive claim charts with:
- **One question I'd ask that isn't in my checklist:** *(surface the single decisive claim-construction dispute, hidden divided-infringement split, or arrangement weakness; omit if none).*
- **Next steps:** *(e.g., build an interactive Claim Chart View, export to `.docx`, add a secondary reference D2, or run `invalidity-analysis` / `office-action-response`).*
