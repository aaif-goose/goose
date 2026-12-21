# Claim Parsing, Special Claim Forms & Cognate Mapping Rules

> Reference for `claim-chart`. Last verified: `2026-12-21` (`freshness_window: 365d`).

## 1. `[1p][1a][1b]` Claim-Parse Rules

- **Numbering**:
  - `[1p]` — Preamble + transitional phrase of Independent Claim 1.
  - `[1a]`, `[1b]`, `[1c]`, ... — Each discrete structural, functional, or method limitation of Claim 1.
  - `[2a]`, `[2b]` — Dependent Claim 2's added limitations (explicitly note: *"Inherits `[1p]–[1n]`"*).
  - Never renumber or silently omit words, punctuation, reference numerals, units, or qualifiers.
- **Splitting discipline**:
  - Split at semicolons, independent method steps, distinct structural components, and substantive `wherein` / `configured to` / `such that` clauses.
  - Keep a limitation's direct modifier attached to the element it modifies (do not strand a functional `wherein` clause without noting which element it constrains).
  - If a clause can reasonably be parsed as 1 combined element or 2 separate elements, split cleanly and tag `[review]`.

---

## 2. Preamble, Transitions & Special Claim Forms

| Claim Feature | Jurisdictional Rule | Charting Requirement |
| :--- | :--- | :--- |
| **Preamble (`[1p]`)** | **US**: Limiting if it supplies antecedent basis for body terms, recites essential structure/steps, or was relied on in prosecution (*Catalina Marketing*; MPEP 2111.02). **EP**: Apparatus "for [purpose]" normally means merely *"suitable for"* (Guidelines F-IV, 4.13), whereas method/use preambles limit the claimed activity. | Always chart `[1p]` explicitly and tag `LIMITING? [review]` if the dispute turns on the preamble. |
| **Open transition** (`comprising`, `including`, `characterized by`) | Permits additional unrecited elements/steps. | Presence of extra features in target product or prior art does not defeat match. |
| **Partially closed** (`consisting essentially of`) | Excludes unrecited elements that materially affect the basic and novel characteristics of the invention. | Flag `CONSTRUCTION-DEPENDENT [review]` if target contains extra active components/steps. |
| **Closed** (`consisting of`) | Strictly excludes any unrecited element/step. | Extra component in product/reference defeats literal match — check explicitly! |
| **Means-plus-function / §112(f)** *(US only)* | Triggered by `"means for"` / `"step for"` or nonce words (`module for`, `unit for`, `mechanism for`, `element for`, `device for`) without sufficient structure (*Williamson*; MPEP 2181). **Do NOT apply §112(f) to EP/DE claims.** | Mark `CONSTRUCTION-DEPENDENT [review]`; identify specification's corresponding structure/algorithm + equivalents before asserting a match. |
| **Markush group** (`selected from the group consisting of A, B, and C`) | Closed group of alternatives. | **Prior art**: single disclosed species anticipates the Markush limitation. **Infringement**: target must practice at least one listed member. |
| **Jepson / EPO Two-Part Form** (Rule 43(1) EPC) | Pre-characterizing + characterizing portions together define the claimed subject-matter. | Map **both** portions in full. Do not assume pre-characterizing features are binding prior-art admissions across all forums — flag `[review]`. |
| **Product-by-process** | **EP**: Product itself must be novel/inventive irrespective of process (Guidelines F-IV, 4.12). **US**: Patentability ignores process unless it imparts a structural difference (MPEP 2113), while **infringement** requires practicing the recited process (*Abbott Labs*). | State the applicable forum rule and map both product structure and process steps where relevant. |

---

## 3. Structural & Functional Cognate Table (Default → `CONSTRUCTION-DEPENDENT [review]`)

Whenever the mapped reference or target product uses a **cognate** rather than the verbatim claim term, **never** silently mark it `MET / DISCLOSED (Literal)`. Default to **`CONSTRUCTION-DEPENDENT [review]`**, quote both terms, and note the exact technical/construction gap.

| Claim Term | Common Cognates in Art / Products | Typical Construction Issue |
| :--- | :--- | :--- |
| `coupled` / `connected` | `attached`, `bonded`, `fastened`, `integrally formed`, `in communication with` | Direct physical contact vs. indirect/wireless/integral unitary body. |
| `fastener` / `retainer` | `clip`, `screw`, `rivet`, `adhesive`, `weld`, `snap-fit` | Removable mechanical joint vs. permanent bond/weld. |
| `layer` / `coating` | `film`, `sheet`, `substrate`, `plating`, `membrane`, `deposition` | Thickness, continuity, standalone vs. deposited on surface. |
| `housing` / `enclosure` | `casing`, `frame`, `chassis`, `shell`, `body`, `bracket` | Complete enclosure vs. open structural frame. |
| `processor` / `controller` | `CPU`, `MCU`, `ASIC`, `FPGA`, `circuit`, `module`, `server`, `logic` | General-purpose software execution vs. fixed hardware logic / §112(f) risk. |
| `memory` / `database` | `storage`, `register`, `cache`, `buffer`, `table`, `file system`, `RAM` | Volatile vs. non-volatile; structured queryable DB vs. flat buffer. |
| `network` / `bus` | `link`, `channel`, `interface`, `wire`, `API`, `socket`, `fabric` | Multi-node packet network vs. point-to-point internal bus. |
| `configured to` / `adapted to` | `capable of`, `suitable for`, `programmed to`, `operable to` | Actual programmed/structural configuration vs. mere latent capability. |
| `substantially` / `about` | `approximately`, `near`, `roughly`, exact numeric value without tolerance | Spec-defined tolerance vs. indefiniteness / numerical boundary. |
| `adjacent` / `proximate` | `contacting`, `next to`, `near`, `opposing`, `spaced apart` | Whether intervening structures are allowed or contact is required. |
| `plurality` / `set` | `two or more`, `array`, `pair`, `multiple`, `series` | Whether `set` includes 0/1 or requires >= 2; ordered vs. unordered. |
| `real-time` / `dynamically` | `automatically`, `periodically`, `on-the-fly`, `low-latency`, `live` | Hard bounded latency vs. periodic batch or event-driven update. |

---

## 4. Mapping Status Taxonomy

Use these exact labels across Markdown charts and interactive PatBeam Views:

| Status | When to Use |
| :--- | :--- |
| **`MET / DISCLOSED (Literal)`** | The verbatim limitation (or explicit specification definition) is expressly shown in the single reference/product in the claimed arrangement. |
| **`IMPLICIT / INHERENT [review]`** | Not stated verbatim, but necessarily/inevitably present from the disclosed structure/operation; requires factual or technical proof (MPEP 2112 / EPO Guidelines G-VI). |
| **`CONSTRUCTION-DEPENDENT [review]`** | Target uses a cognate, ambiguous relative term, functional phrasing, or §112(f) structure whose match depends on claim construction. |
| **`COMBINATION ONLY (D1+D2)`** | Missing from primary reference D1; supplied only by secondary reference D2 (valid **only** for Art. 56 PSA / §103 obviousness — **never** Art. 54 / §102 novelty). |
| **`MISSING / GAP`** | Neither expressly nor inherently present in the cited evidence (or missing claimed interrelationship/arrangement). |
| **`UNVERIFIED (Evidence Missing)`** | Source document, non-public implementation detail, or full-text description was not available/read in this session. Never guess to fill the cell. |
