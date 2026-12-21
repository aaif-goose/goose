# Invalidity Fallback Ladder, Combination Rules & Search Rounds

Reference guide for `invalidity-analysis`. A patent proprietor under attack routinely retreats to a dependent claim or an amendment drawn from the description; charting claim 1 alone stops where defense counsel begins.

## 1. Building the Fallback Ladder

1. Retrieve the complete claim set with `get_claims` (or `read_pdf` for local granted patents). Number every claim directly from the text. Any claim referencing no other claim is **independent**.
2. Walk every dependent claim by parsing its dependency wording:

| Language | Single Parent | Multiple Parents (list as a rung under each referenced parent) |
| :--- | :--- | :--- |
| **EN** | "according to claim 1", "as claimed in claim 1", "of claim 2" | "according to any one of claims 1 to 3", "of claim 1 or 2" |
| **DE** | "nach Anspruch 1", "gemäß Anspruch 1" | "nach einem der Ansprüche 1 bis 3", "nach Anspruch 1 oder 2" |
| **FR** | "selon la revendication 1" | "selon l'une des revendications 1 à 3", "selon la revendication 1 ou 2" |

3. For each independent claim, list every dependent claim that reaches it (direct and chained) in claim order. Quote only the **added limitation** verbatim (do not restate the parent).
4. **Category-crossing dependents** (e.g., "Use of the device according to claim 1...") are listed as rungs — either chart them or mark `not charted: <reason>`.
5. **Description fallbacks (`d1`, `d2`, optional):** identify high-probability fallback features disclosed in the description/figures that the proprietor could combine into an auxiliary request (EPO) or motion to amend (USPTO). Quote the verbatim original-description anchor as basis and chart it like a dependent rung.

### Ladder Table & Objective Coverage Count

| Rung | Depends On | Added Limitation (Verbatim) | Status | Reference & Pin-Cite |
| :--- | :--- | :--- | :--- | :--- |
| 2 | 1 | "wherein the wire is of titanium" | `covered` | D1 (EP...A1), para. [0038] |
| 3 | 1 or 2 | "a side opening for lateral insertion" | `not covered` | — |
| 4 | 3 | "a resilient tab at the side opening" | `not covered` | — |
| d1 | 1 (desc.) | "[verbatim feature from para. 0052]" | `partly covered` | D2, col. 5, ll. 12–19 `[review]` |

- Allowed statuses: `covered` (quoted passage discloses full added limitation), `partly covered` (quoted passage discloses part), `not covered`, `not charted: <reason>`.
- **Objective Coverage Line (one per independent claim):**
  `Claim 1: 4 of 4 elements disclosed; fallbacks: 1 of 4 covered (1 partly); not covered: claims 3, 4; not charted: claim 5.`
- **Never** invent arbitrary numeric scores ("82% likely invalid" / "fallback strength: 7/10"). Let verbatim pin-cites and statutory reasoning speak.

## 2. Forum-Specific Combination & Non-Prior-Art Rules

Never mix EPO and USPTO legal standards:

### EPO Opposition (Art. 99 / Art. 100 EPC) & UPC / DE Nullity
- **Novelty (Art. 54(2) & 54(3) EPC):** Strict direct-and-unambiguous disclosure from a **single** reference; no combining documents (except explicit cross-reference incorporation). **Art. 54(3) EPC** (earlier-filed, later-published EP / Euro-PCT applications that entered the EP phase under Rule 165 EPC) is **novelty-only** — **NEVER** combine an Art. 54(3) document under Art. 56!
- **Inventive Step (Art. 56 EPC — Problem-Solution Approach):**
  1. Select Closest Prior Art (CPA — same purpose/effect, minimum structural modifications).
  2. Identify verbatim distinguishing feature(s) over CPA.
  3. Determine technical effect credibly achieved by the distinguishing feature(s) across the full claim scope (watch **G 2/21** plausibility / post-published evidence boundaries; non-technical features under **Comvik T 641/00** do not contribute to inventive step).
  4. Formulate objective technical problem without pointers to the solution.
  5. Apply **could-would** test: why *would* (not merely *could*) the skilled person combine CPA with secondary art or CGK to arrive at the claimed solution?
- **Claim Construction (G 1/24, June 2025):** Claims are the starting point and basis; description and drawings **shall always be consulted** to interpret claim terms, even absent facial ambiguity.
- **Non-Prior-Art Grounds:**
  - **Art. 100(c) / 123(2) & 76(1):** Gold standard — directly and unambiguously derivable from application/parent as filed. Flag unallowable intermediate generalizations (extracting one feature from an embodiment while omitting inextricably linked features).
  - **Art. 100(b) / 83:** Skilled person cannot carry out the invention across the whole claimed scope without undue burden.
  - **Art. 84 Clarity (G 3/14):** **NOT** an opposition ground against granted claims as they stand; only attackable to the extent clarity defects are *introduced by post-grant amendments*.

### USPTO IPR / PGR / District Court
- **Forum Ground Limits:**
  - **IPR (35 U.S.C. §311(b)):** Strictly **§§102 and 103** based **only on patents and printed publications**.
  - **PGR (§321, <= 9 months from grant) & District Court:** §§101, 102, 103, 112(a)/(b), and public-use / on-sale art.
- **Claim Construction:** ***Phillips*** standard applies in IPR, PGR, and District Court (37 CFR §42.100(b)); **BRI** applies only to ex parte reexamination and pending prosecution.
- **Prior-Art Cutoffs & §325(d):**
  - AIA **35 U.S.C. §102(a)(2)** (effective filing date < critical date; check §102(b)(2) exceptions) vs. **pre-AIA §102(e)** (when all claims have effective filing dates before **2013-03-16**).
  - Flag every reference as **`of record`** vs. **`NEW`** (from `examiner_baseline`) to surface **35 U.S.C. §325(d) / *Advanced Bionics*** discretionary-denial exposure in IPR.
- **Obviousness (35 U.S.C. §103 — *Graham* / *KSR*):** Establish every element across the primary + secondary references, articulate an explicit *KSR* rationale (combining known elements by known methods for predictable results, obvious to try, design incentive/market pressure) + **reasonable expectation of success**, and flag teaching-away or secondary-considerations vulnerabilities with `[review]`.

## 3. Iterative Search Rounds & Round Report Protocol

Keep open-point IDs **stable** across rounds so counsel can steer surgical follow-up searches:

| ID Pattern | Meaning |
| :--- | :--- |
| `rung-<n>`, `rung-d<n>` | Dependent claim `<n>` or description fallback `d<n>` is `not covered` or `partly covered` |
| `element-<c>.<e>` | Independent claim `<c>`, element `<e>` is missing or weak in current art |
| `scope-<doc>` | Cited document outside currently retrieved full-text/office scope |
| `date-<doc>` | Reference published after critical date (verify Art. 54(3) / §102(a)(2) earlier filing or priority attack) |
| `search-<n>` | Failed, rate-limited, or missing-key search track |

### Round Report Template (End of Round 0, 1, ...)

```markdown
**Coverage Summary:** Claim 1: <k>/<m> elements disclosed; fallbacks: <x>/<y> covered (<p> partly); open rungs: <list>.

1. [rung-3] No cited reference discloses "<added limitation>". Recommended: search "<new discriminating terms>" in EPO OPS, USPTO ODP, and OpenAlex NPL.
2. [date-<DOC>] <DOC> published <YYYY-MM-DD> (after critical date). Recommended: verify earlier effective filing date (Art. 54(3) / §102(a)(2)) or test Claim 1 priority validity.
3. [search-1] USPTO ODP skipped (missing API key). Recommended: configure key in PatBeam Settings -> Extensions -> PatBeam Patent Data and re-run.

Reply with IDs to run (e.g., `rung-3`), `all`, a custom steer, or `stop`.
```

**Search Round Execution Rules:**
- Wait for counsel's reply before running Round 1+. (If counsel replies with bare numbers like "1 and 2", ask "open-point numbers or claim numbers?" before running.)
- Echo the chosen IDs before searching, generate **fresh discriminating terms** specifically for the added limitation (do not recycle independent-claim terms), keep the critical date on every query, update the chart + ladder + Search Rounds log, and emit an updated Round Report. `"Not covered"` after a targeted round is an honest, complete result.
