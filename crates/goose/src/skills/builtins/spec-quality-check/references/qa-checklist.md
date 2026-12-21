# Specification & Claim QA Checklist

Reference guide for `spec-quality-check`. Apply only the rules applicable to the detected filing jurisdiction (never silently enforce US rules on EP/DE/PCT drafts or vice versa).

## 1. Pass 1 — Antecedent Basis & Terminology Audit

- **Explicit introduction required:** Every `"the X"`, `"said X"`, `"such X"`, or `"each X"` must have a verbatim earlier `"a/an X"` or `"a plurality of Xs"` in the same claim or an ancestor claim.
  - Watch **implicit-antecedent traps** (e.g., introducing `"a valve housing"` then referring to `"the housing"` or `"the valve"` without introducing `"housing"` / `"valve"` separately).
  - Watch **singular/plural drift** (`"a sensor"` -> `"the sensors"`; `"one or more processors"` -> `"the processor"`).
  - Watch **branching dependencies**: if claim 4 depends on `"claim 1 or 2"` and refers to `"the seal"` introduced only in claim 2, claim 4 lacks antecedent basis when depending on claim 1!
- **Claim-to-description glossary check:** Every technical term in the claims should appear verbatim in the description with consistent meaning (crucial for EPO Art. 84/123(2) and US §112(a)/(b)).
- **US §112(f) trigger check (US drafts only):** Flag `"means for <function>"`, `"step for <function>"`, and nonce words (`"module for"`, `"unit for"`, `"mechanism for"`, `"element for"`) unless corresponding structure/algorithm is clearly linked in the specification.

## 2. Pass 2 — Claim Dependency Graph & Formal Limits

- **Structural graph checks (all jurisdictions):**
  - Sequential numbering starting at 1 (no skipped or duplicate numbers).
  - Zero self-references, forward references (claim 3 depending on claim 5), circular loops, or references to nonexistent claims.
  - Proper category alignment: flag a method claim depending directly on an apparatus claim unless properly bridged (e.g., `"A method of operating the apparatus of claim 1..."`).
- **Jurisdiction-specific rules:**

| Rule | EPO / PCT | USPTO |
| :--- | :--- | :--- |
| **Multiple-dependent on multiple-dependent** | Permitted (EPC / PCT, subject to clear chain) | **PROHIBITED** under **35 U.S.C. §112(e)** (immediate Blocker) |
| **Reference numerals in claims** | Expected in parentheses — **Rule 43(7) EPC** (non-limiting) | Typically **omitted** unless attorney requests |
| **Two-part form (`characterized in that`)** | **Rule 43(1) EPC** when appropriate over single CPA | Avoid Jepson form unless intentional (implied prior-art admission risk) |
| **Independent claims per category** | **Rule 43(2) EPC**: max 1 per category unless narrow exception applies | Allowed; excess fees over **3 independent** / **20 total** claims |
| **Excess-claim fee threshold** | **> 15 claims** (EPO Rule 45 EPC) | **> 20 total** or **> 3 independent** (+ multiple-dependent surcharge) |

## 3. Pass 3 — Reference-Numeral Concordance Protocol

Build an internal `Numeral -> Term(s) -> Locations` index across abstract, brief description of drawings, detailed description, claims (if present), and drawings (if provided):

1. **One numeral <-> one term:** Flag any numeral used for two different parts (e.g., `12` = "rotor" in para. [0018] and "stator" in para. [0034]) -> **Blocker**.
2. **One term <-> one numeral:** Flag any part assigned conflicting numerals (e.g., "housing 10" and "housing 14" without distinguishing first/second housings) -> **Substantive `[review]`**.
3. **Drawing cross-check (when drawings PDF/images are provided):**
   - Flag numerals mentioned in the description/claims that do not appear in any drawing (Rule 46(2)(i) EPC / 37 CFR §1.84(p)(4)).
   - Flag numerals visible in drawings that are never explained in the detailed description.
   - Verify figure numbering consistency (`Fig. 1`, `FIG. 2A`) between Brief Description of Drawings, Detailed Description, and drawing sheets.
4. **Abstract numerals (EP/PCT):** Rule 47(4) EPC requires main technical features in the abstract to carry parenthetical numerals matching the designated main figure.

## 4. Pass 4 — Clarity, Support & Formal Structure (Art. 84 / §112(b))

- **Relative / subjective terms:** Flag `"substantially"`, `"approximately"`, `"about"`, `"thin"`, `"thick"`, `"high"`, `"low"`, `"fast"`, `"near"`, `"optimal"`, `"effective"` when used in claims without a quantitative range, measurement method, or objective reference point in the description.
- **Result-to-be-achieved / functional boundaries:** Flag claim limitations that define only a desired outcome without stating technical features achieving it (EPO Guidelines F-IV, 4.10).
- **Trademarks / proprietary names:** Flag brand names or proprietary standards in claims (e.g., `"Teflon"`, `"Bluetooth 5.x"` without technical properties or dated spec version — EPO Guidelines F-IV, 4.8).
- **Units & formatting:** Check SI units (Rule 49(10) EPC — metric equivalents required if imperial units appear); verify Abstract <= **150 words** (Rule 47(3) EPC / 37 CFR §1.72(b)) and free of legal/promotional claims.
- **Claim-vs.-description contradictions:** Flag embodiments described as "outside the scope" or stating a claimed feature is "optional" (triggers EPO Art. 84 description-adaptation objections and US §112(a)/(b) ambiguity).

## 5. Pass 5 — Patent Profanity & Safe Replacements

Scan Background, Summary, and Detailed Description for accidental scope-narrowing language:

| Flagged Phrase ("Patent Profanity") | Litigation / Prosecution Risk | Suggested Safe Replacement |
| :--- | :--- | :--- |
| `essential`, `critical`, `vital`, `crucial` | Courts/examiners read feature as mandatory across all embodiments | `useful`, `advantageous`, `in some embodiments` |
| `must`, `requires`, `necessary`, `mandatory` | Narrows claim scope; blocks broader continuation claims | `may`, `can`, `is configured to` |
| `the present invention is / comprises / solves` | Disavowal of broader claim scope (especially US prosecution/litigation) | `an example embodiment`, `aspects of the disclosure` |
| `solely`, `only`, `always`, `never`, `exclusively` | Unnecessary disclaimer / estoppel | Omit, or qualify with `in one implementation` |
| Disparaging prior art (`fails completely`, `useless`) | Risks admission of prior-art status or backfires if own embodiment shares trait | Neutral technical statement of problem/trade-off |

## 6. Pass 6 — Optional PDF Filing Preflight (`darkline` MCP)

Run **only when the `darkline` MCP server is connected** and a filing-ready PDF is in scope (if absent, silently note skipped):

- **Font embedding:** all fonts embedded/subsetted (no unembedded system fonts that break EPO/USPTO Patent Center ingestion).
- **Page size & margins:** A4 (210 x 297 mm) for EPO/PCT/DPMA or US Letter (8.5 x 11 in) for USPTO; margins compliant with Rule 49(5) EPC / 37 CFR §1.52.
- **Security & restrictions:** zero password encryption, digital-signature locks, or form-field scripts (rejected by electronic filing portals).
- **Drawings & OCR:** crisp black-and-white line art (avoid color/gray shading unless permitted), >= 300 DPI raster legibility, clean selectable text layer for text sections.

## 7. Staging Edits Safely

- **Never overwrite an existing `.docx` file.** Read paragraph IDs + hashes via `read_docx`, then stage attorney-approved fixes strictly via `propose_docx_changes` so every edit renders as a reviewable native Word tracked change.
