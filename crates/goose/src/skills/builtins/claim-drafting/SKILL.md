---
name: claim-drafting
description: "Draft patent claim sets from an invention disclosure (IDF) or specification across EPO, USPTO, DE, and PCT standards. Runs technical gap questions, prior-art differentiation, layered independent/dependent architecture, detectability checks, formal validation, and Word output via write_docx or propose_docx_changes."
metadata:
  last_verified: "2026-12-21"
  freshness_window: "180d"
  jurisdictions: "EPO, USPTO, DE, PCT"
---

# Patent Claim Drafting

Multi-pass patent claim drafting from an Invention Disclosure Form (IDF), technical memo, or draft specification, tailored to **EPO**, **USPTO**, **DE (DPMA)**, or **PCT dual-filing** standards.

## Reference Module (Load Before Pass 2)

Load the statutory drafting rules and patent-profanity blacklist before drafting claims:
- `load_skill(name: "claim-drafting/references/ep-us-claim-rules.md")` — EPC Art. 84, Rule 43(1)/(2)/(7), EPO claim-fee limits, CII claims; 35 U.S.C. §112(a)/(b)/(f), 37 CFR 1.75, single-actor framing, §101 hygiene; DE DPMA notes; patent profanity blacklist; PCT dual-filing harmonization.

---

## Pass 1 — Disclosure Intake, Closest-Art Context & Gap Questions (Gate)

1. **Read annotations & source files**: Call `read_annotation` first if prompted from an annotation; read the IDF, specification, drawings, or inventor notes via `read_pdf` / `read_docx`. State exact read coverage for large files.
2. **Lock filing parameters**: Confirm target jurisdiction(s) (EP / DE / US / PCT-dual), claim-count budget (e.g., EPO <= 15 free claims vs. US <= 20 total / 3 independent), and any known closest prior art.
3. **Inspect closest prior art (when available or authorized)**:
   - Read any prior art already in the matter folder (`read_pdf` / `find_passage`).
   - If no prior art is supplied and the attorney authorizes a live search, check EPO OPS / USPTO ODP / OpenAlex tools to retrieve the 3–5 closest references (read claims, abstract, and description where served; note explicitly if only claims/abstract were served).
   - **Confidentiality boundary**: Unfiled disclosures are strictly confidential — generalize distinctive technical details before any public search, or ask the attorney before querying external search services.
4. **Build the Invention Element Inventory** *(mechanism, not marketing benefit)*:
   - **Core operable elements**: minimum components/steps needed for the invention to work.
   - **Candidate differentiating features**: concrete technical mechanisms not in the closest art, paired with their credible **technical effect** (crucial for EPO PSA / Art. 56 and US §101 Step 2A Prong 2).
   - **Fallback / commercial features**: parameter ranges, structural sub-features, alternative embodiments, and observable proxies.
   - **Technical gaps / ambiguities**: missing structural connections, undefined boundaries, or unstated actors.

> **Confirmation Gate**: Present the Element Inventory, proposed claim categories, and a tight list of **3–6 Inventor/Attorney Gap Questions** (blocking technical ambiguities, easiest competitor design-arounds, single-actor commercial point of infringement). Wait for answers before drafting — *unless* the attorney requested an immediate first-pass draft, in which case proceed directly to Pass 2 and tag every assumption `[review]`.

---

## Pass 2 — Claim Architecture & Multi-Category Drafting

Load `claim-drafting/references/ep-us-claim-rules.md`, then design and draft the complete claim set:

1. **Independent claim architecture**:
   - **Broadest defensible scope**: Include only the minimum operable elements + differentiating mechanism(s) required to clear known art and anchor a technical effect.
   - **Single-actor perspective**: Draft every independent claim so a single infringer (device maker, server operator, or client device) performs/supplies all limitations — avoid divided-infringement traps.
   - **Parallel categories**: Draft matching categories where supported (e.g., Apparatus/System, Method, Computer Program / Computer-Readable Medium for CII; Product + Manufacturing Process for hardware/materials), respecting **EPO Rule 43(2)** (max 1 independent claim per category unless an exception applies) or US 3-independent fee thresholds.
2. **Dependent claim fallback ladder**:
   - Structure dependent claims in descending order of commercial value and increasing specificity — **one distinct fallback feature per claim** so each serves as a clean Art. 123(2) / §112(a) amendment hook during prosecution.
   - Include at least one broad intermediate fallback, one commercially detectable structural/interface fallback, and one narrow embodiment/range fallback.
3. **Jurisdiction-specific formatting**:
   - **EP / DE / PCT**: Reference numerals in parentheses `(14)` matching the drawings (Rule 43(7)); multiple dependencies permitted to stay <= 15 claims; Rule 43(1) two-part form ("characterized in that") only when a single CPA is established and two-part form does not distort the claim (otherwise justify one-part form).
   - **US**: Omit reference numerals unless requested; single dependencies only (avoid 37 CFR 1.16(j) multiple-dependent surcharge and §112(e) bar); concrete structural nouns (avoid unintended §112(f) nonce triggers); §101 technical-improvement hooks for software/AI claims.
   - **Zero patent profanity**: Never use *"essential"*, *"critical"*, *"must"*, *"requires"*, *"solely"*, or *"the invention"* in claims or commentary.

---

## Pass 3 — Prior-Art Differentiation, Detectability & Basis Stress Test

1. **Preliminary art & inventive-step check**:
   - Compare every independent claim against the closest known references: name the exact differentiating feature(s) and check whether a secondary reference or common general knowledge makes the difference obvious (EPO PSA / US *KSR* framed strictly as a **check for the attorney**, never a finding of patentability).
2. **Detectability & design-around audit**:
   - Rate each independent claim's **Evidence-of-Use (EoU) detectability** (`High` — observable via tear-down, datasheet, API/wire capture, or standard; `Medium` — requires bench testing/reverse engineering; `Low [review]` — hidden internal server/firmware state).
   - Note the 1–2 easiest competitor **design-arounds** and verify whether a dependent claim or broadened wording closes them.
3. **Disclosure support map**:
   - Map every drafted claim feature back to the IDF or specification with verbatim citations (`patbeam://open?...` for local PDFs). Flag any claim feature that requires additional description/examples before filing as **`[NEEDS SPEC SUPPORT]`** — never silently invent technical mechanisms.

---

## Pass 4 — Self-Validation Checklist & Word Output

Run every check below before emitting final claims:
- [ ] **Antecedent basis**: Every `"the <X>"` / `"said <X>"` has a clear earlier `"a/an <X>"` in the same claim or its exact dependency chain.
- [ ] **Single-sentence & dependency integrity**: Every claim is one grammatical sentence; no circular, broken, or US multiple-on-multiple dependencies; claim counts fit the target fee budget.
- [ ] **Reference numerals & consistency**: Consistent terminology across all categories; numerals present (EP/DE/PCT) or omitted (US) per jurisdiction.
- [ ] **Clarity & statutory traps**: No unexplained relative terms, no unintended US §112(f) nonce triggers, no result-only clauses without structure (EPO F-IV, 4.10), zero patent profanity.
- [ ] **Basis honesty**: Every limitation maps to the IDF/spec or is explicitly tagged `[NEEDS SPEC SUPPORT]`.

**Document output**:
- Deliver the complete claim set, Basis & Detectability Map, and Preliminary Art Check directly in the reply.
- **Brand-new claim set `.docx`**: create with `write_docx`.
- **Revising an existing `.docx` application or claim set**: read paragraph IDs/hashes with `read_docx`, then stage native Word tracked changes via `propose_docx_changes` (**never** overwrite an existing `.docx`).

---

## What This Skill Does Not Do

- **Does not file patent applications** or provide a formal patentability opinion or legal clearance.
- **Does not invent undisclosed technical embodiments, numerical ranges, or experimental results** — any gap is flagged `[NEEDS SPEC SUPPORT]` for the inventor/attorney.
- **Does not overwrite existing `.docx` files** without staging tracked changes via `propose_docx_changes`.
- **Does not run public prior-art searches on unfiled confidential disclosures** without generalizing sensitive details or obtaining attorney authorization.

---

End substantive drafting memos with:
- **One question I'd ask that isn't in my checklist:** *(surface the sharpest design-around, divided-infringement actor split, or trade-secret vs. patentability detectability tension; omit if none).*
- **Next steps:** *(e.g., export claim set via `write_docx`, stage edits via `propose_docx_changes`, run `spec-quality-check`, or stress-test against live art via `prior-art-search`).*
